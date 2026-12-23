//! Fast in-process cross-folder search and replace engine powered by `ripgrep`
//! (`ignore` + `grep-regex` + `grep-searcher`) and `nucleo-matcher` file ranking.

use crate::workspace::WorkspaceFolder;
use rustcode_editor::TextEncoding;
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
#[cfg(any(windows, target_os = "macos", test))]
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(any(windows, unix))]
use std::sync::Condvar;
use std::sync::Mutex;
#[cfg(any(windows, target_os = "macos", test))]
use std::sync::{Arc, OnceLock};
#[cfg(any(windows, target_os = "macos", test))]
use std::time::{SystemTime, UNIX_EPOCH};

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
    /// `files.autoGuessEncoding`: files that aren't UTF-8 are read as the editor reads them,
    /// guessing their encoding when set and as Windows-1252 otherwise.
    pub auto_guess_encoding: bool,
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
            auto_guess_encoding: false,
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
    /// Files left unchanged because the replacement can't be stored in their encoding,
    /// with the reason.
    pub skipped_files: Vec<(PathBuf, String)>,
}

/// Read a text file for search or Replace in Files the way the editor opens it: BOMs,
/// UTF-16, then UTF-8, then (`files.autoGuessEncoding`) a guessed encoding or Windows-1252.
/// `Ok(None)` for binary files.
pub fn read_text_file_like_editor(
    path: &Path,
    auto_guess_encoding: bool,
) -> Result<Option<(String, TextEncoding)>, String> {
    let bytes = fs::read(path).map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    Ok(TextEncoding::decode_with_options(&bytes, None, auto_guess_encoding).ok())
}

/// `text` in `encoding`, or `None` when some character can't be stored in it (the bytes
/// wouldn't read back as the same text).
pub fn encode_text_exactly(text: &str, encoding: TextEncoding) -> Option<Vec<u8>> {
    let bytes = encoding.encode(text);
    match TextEncoding::decode_with_options(&bytes, Some(encoding), false) {
        Ok((back, _)) if back == text => Some(bytes),
        _ => None,
    }
}

fn unencodable_message(path: &Path, encoding: TextEncoding) -> String {
    format!(
        "'{}' was not changed: the replacement has characters that can't be stored in {}.",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        encoding.label()
    )
}

/// Write replaced `text` back in the file's own `encoding`, or explain why it can't be.
fn write_in_encoding(path: &Path, text: &str, encoding: TextEncoding) -> Result<(), String> {
    let bytes =
        encode_text_exactly(text, encoding).ok_or_else(|| unencodable_message(path, encoding))?;
    fs::write(path, bytes).map_err(|e| format!("Failed to write '{}': {e}", path.display()))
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
    let Some((content, encoding)) = read_text_file_like_editor(path, query.auto_guess_encoding)?
    else {
        return Ok(None);
    };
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
    write_in_encoding(path, &updated_content, encoding)?;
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
    let Some((content, encoding)) = read_text_file_like_editor(path, query.auto_guess_encoding)?
    else {
        return Ok(None);
    };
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
    write_in_encoding(path, &updated_content, encoding)?;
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
            let Ok(Some((content, encoding))) =
                read_text_file_like_editor(&path, query.auto_guess_encoding)
            else {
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
                // Never corrupt a file: skip it when the new text can't be stored in its encoding.
                let Some(bytes) = encode_text_exactly(&updated_content, encoding) else {
                    let reason = unencodable_message(&path, encoding);
                    result.skipped_files.push((path, reason));
                    continue;
                };
                fs::write(&path, bytes)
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

/// Worker count for the directory-sharded fast walker. When a directory content cache is already
/// warm for the target root, matching physical/logical CPU count avoids kernel vnode/minifilter
/// oversubscription; cold scans keep `search_worker_threads()` to overlap blocking open/read I/O.
#[cfg(any(windows, target_os = "macos"))]
fn dir_search_worker_threads(is_warm: bool) -> usize {
    if is_warm {
        std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .clamp(2, 12)
    } else {
        search_worker_threads()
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
    /// `files.autoGuessEncoding` for files that aren't UTF-8.
    auto_guess_encoding: bool,
    /// The query has only ASCII characters, so the raw-byte prefilter is also valid for
    /// files in ASCII-compatible legacy encodings.
    ascii_query: bool,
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
    /// Files that aren't UTF-8 are searched as the editor decodes them.
    fn search_large_file(
        &mut self,
        ctx: &FastSearchContext<'_>,
        file: &fs::File,
        remaining: usize,
        out: &mut Vec<TextSearchMatch>,
    ) -> Result<bool, ()> {
        // A query with non-ASCII characters can't match the raw bytes of a file in a legacy
        // encoding, so read the file whole and search the text the editor shows.
        if !ctx.ascii_query
            && file
                .metadata()
                .is_ok_and(|m| m.len() <= MAX_WHOLE_READ_FOR_DECODING)
        {
            let mut handle = file;
            handle.seek(SeekFrom::Start(0)).map_err(|_| ())?;
            let mut data = Vec::new();
            handle.read_to_end(&mut data).map_err(|_| ())?;
            return search_complete_slice_inner(
                &mut self.fast_searcher,
                &mut self.bom_searcher,
                ctx,
                &data,
                remaining,
                out,
            );
        }
        let multiline = ctx.multiline;
        let before = out.len();
        let streamed = self
            .bom_searcher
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
            .map(|()| false);
        if streamed.is_ok() {
            return Ok(false);
        }
        // Not UTF-8: read it whole and search the text the editor shows.
        out.truncate(before);
        let mut handle = file;
        handle.seek(SeekFrom::Start(0)).map_err(|_| ())?;
        let mut data = Vec::new();
        handle.read_to_end(&mut data).map_err(|_| ())?;
        if has_text_bom(&data) {
            return Err(());
        }
        search_decoded_slice(
            &mut self.fast_searcher,
            &mut self.bom_searcher,
            ctx,
            &data,
            remaining,
            out,
        )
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
        let may_match = ctx.prefilter.may_match(data);
        if !may_match && (ctx.ascii_query || data.is_ascii()) {
            return Ok(true);
        }
        if std::str::from_utf8(data).is_err() {
            // Not UTF-8 (such as a Windows-1252 file): search the text the editor shows.
            return search_decoded_slice(fast_searcher, bom_searcher, ctx, data, remaining, out);
        }
        if !may_match {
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

/// Largest file read whole to decode it for a non-ASCII query; bigger files are streamed and
/// searched as UTF-8 only.
const MAX_WHOLE_READ_FOR_DECODING: u64 = 64 * 1024 * 1024;

/// Decode a file that isn't UTF-8 as the editor does and search the decoded text.
/// `Err(())` for binary data.
fn search_decoded_slice(
    fast_searcher: &mut grep_searcher::Searcher,
    bom_searcher: &mut grep_searcher::Searcher,
    ctx: &FastSearchContext<'_>,
    data: &[u8],
    remaining: usize,
    out: &mut Vec<TextSearchMatch>,
) -> Result<bool, ()> {
    let (text, _) =
        TextEncoding::decode_with_options(data, None, ctx.auto_guess_encoding).map_err(|_| ())?;
    // `text` is UTF-8 now, so this doesn't come back here.
    search_complete_slice_inner(
        fast_searcher,
        bom_searcher,
        ctx,
        text.as_bytes(),
        remaining,
        out,
    )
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

/// Hard upper bound across all cached per-directory file-content slabs (64 MiB).
#[cfg(any(windows, target_os = "macos", test))]
const CONTENT_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// 100-nanosecond ticks between 1601-01-01 (Windows `FILETIME` epoch) and 1970-01-01 (Unix epoch).
/// `369 years = 134,774 days = 11,644,473,600 s`.
#[cfg(any(windows, test))]
const UNIX_TO_WIN_EPOCH_100NS: u64 = 116_444_736_000_000_000;

/// Racy-git safety margin for Windows NTFS/ReFS (`50 ms`, > 3 coarse 15.6 ms system timer ticks).
#[cfg(any(windows, test))]
const WINDOWS_RACY_MARGIN_100NS: u64 = 50 * 10_000;

/// Additional margin applied when both Windows `LastWriteTime` and `ChangeTime` fall on exact
/// whole seconds (`2 s` total), guarding coarse-granularity network/legacy filesystems.
#[cfg(any(windows, test))]
const WINDOWS_COARSE_RACY_EXTRA_100NS: u64 = 1_950 * 10_000;

/// Racy-git safety margin for macOS APFS (`10 ms`).
#[cfg(any(target_os = "macos", test))]
const MACOS_RACY_MARGIN_NS: i128 = 10_000_000;

/// Additional margin applied when both macOS `mtime` and `ctime` have zero sub-second nanoseconds
/// (`2 s` total), guarding 1-second HFS+ and 2-second FAT/exFAT volumes.
#[cfg(any(target_os = "macos", test))]
const MACOS_COARSE_RACY_EXTRA_NS: i128 = 1_990_000_000;

/// Live filesystem metadata stamp validated on every directory walk before trusting cached bytes.
/// Query results are NEVER cached; every search re-walks directories on disk and runs the full
/// prefilter / `grep-searcher` matcher over validated file bytes.
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileStatStamp {
    #[cfg(any(windows, test))]
    Windows {
        file_size: u64,
        last_write_100ns: u64,
        change_100ns: u64,
        creation_100ns: u64,
        file_id: [u8; 16],
        attrs: u32,
    },
    #[cfg(any(target_os = "macos", test))]
    MacOs {
        file_size: u64,
        obj_id: u64,
        file_id: u64,
        mod_sec: i64,
        mod_nsec: i64,
        chg_sec: i64,
        chg_nsec: i64,
    },
}

#[cfg(any(windows, test))]
#[inline]
fn system_time_to_windows_100ns(now: SystemTime) -> Option<u64> {
    let dur = now.duration_since(UNIX_EPOCH).ok()?;
    let secs_100ns = dur.as_secs().checked_mul(10_000_000)?;
    let subsec_100ns = u64::from(dur.subsec_nanos() / 100);
    UNIX_TO_WIN_EPOCH_100NS
        .checked_add(secs_100ns)?
        .checked_add(subsec_100ns)
}

/// Returns the exclusive upper bound on `FILETIME` values safe to trust/store during this scan.
/// Returns `0` (fail closed: nothing considered settled) if the wall clock is pre-1970 or overflows.
#[cfg(any(windows, test))]
#[inline]
fn windows_settled_cutoff(now: SystemTime) -> u64 {
    system_time_to_windows_100ns(now)
        .and_then(|t| t.checked_sub(WINDOWS_RACY_MARGIN_100NS))
        .unwrap_or(0)
}

/// Enforces racy-git safety at BOTH store-time and read-time on Windows: requires non-zero
/// `LastWriteTime`, non-zero unforgeable `ChangeTime`, and a non-zero 128-bit `FileId` (so
/// FAT32/virtual filesystems without `ChangeTime` or persistent IDs fail closed), and rejects
/// timestamps within the safety margin of `now` or future-dated. Exact whole-second stamps
/// (`LastWriteTime` and `ChangeTime` both divisible by `10_000_000`) use a 2-second margin.
#[cfg(any(windows, test))]
#[inline]
fn is_windows_stamp_settled(
    last_write_100ns: u64,
    change_100ns: u64,
    creation_100ns: u64,
    file_id: [u8; 16],
    cutoff_100ns: u64,
) -> bool {
    if last_write_100ns == 0 || change_100ns == 0 || file_id == [0u8; 16] {
        return false;
    }
    let effective_cutoff =
        if last_write_100ns.is_multiple_of(10_000_000) && change_100ns.is_multiple_of(10_000_000) {
            cutoff_100ns.saturating_sub(WINDOWS_COARSE_RACY_EXTRA_100NS)
        } else {
            cutoff_100ns
        };
    last_write_100ns < effective_cutoff
        && change_100ns < effective_cutoff
        && creation_100ns < effective_cutoff
}

#[cfg(any(target_os = "macos", test))]
#[inline]
fn system_time_to_unix_ns(now: SystemTime) -> Option<i128> {
    let dur = now.duration_since(UNIX_EPOCH).ok()?;
    i128::from(dur.as_secs())
        .checked_mul(1_000_000_000)?
        .checked_add(i128::from(dur.subsec_nanos()))
}

/// Returns the exclusive upper bound (Unix nanoseconds) on `mtime`/`ctime` safe to trust/store
/// on macOS, or `None` (fail closed) if the wall clock is pre-1970.
#[cfg(any(target_os = "macos", test))]
#[inline]
fn macos_settled_cutoff(now: SystemTime) -> Option<i128> {
    system_time_to_unix_ns(now)?.checked_sub(MACOS_RACY_MARGIN_NS)
}

#[cfg(any(target_os = "macos", test))]
#[inline]
fn timespec_to_unix_ns(sec: i64, nsec: i64) -> Option<i128> {
    if !(0..1_000_000_000).contains(&nsec) {
        return None;
    }
    i128::from(sec)
        .checked_mul(1_000_000_000)?
        .checked_add(i128::from(nsec))
}

/// Enforces racy-git safety at BOTH store-time and read-time on macOS: rejects unset cutoff,
/// invalid `tv_nsec`, timestamps inside the safety margin, and future-dated `mtime`/`ctime`.
/// When both `mod_nsec` and `chg_nsec` are `0` (characteristic of 1-second HFS+ / 2-second FAT),
/// requires a 2-second margin instead of 10 ms.
#[cfg(any(target_os = "macos", test))]
#[inline]
fn is_macos_stamp_settled(
    mod_sec: i64,
    mod_nsec: i64,
    chg_sec: i64,
    chg_nsec: i64,
    cutoff_ns: Option<i128>,
) -> bool {
    let Some(cutoff) = cutoff_ns else {
        return false;
    };
    let effective_cutoff = if mod_nsec == 0 && chg_nsec == 0 {
        let Some(c) = cutoff.checked_sub(MACOS_COARSE_RACY_EXTRA_NS) else {
            return false;
        };
        c
    } else {
        cutoff
    };
    let (Some(mod_ns), Some(chg_ns)) = (
        timespec_to_unix_ns(mod_sec, mod_nsec),
        timespec_to_unix_ns(chg_sec, chg_nsec),
    ) else {
        return false;
    };
    mod_ns < effective_cutoff && chg_ns < effective_cutoff
}

#[cfg(any(windows, target_os = "macos", test))]
#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(any(windows, target_os = "macos", test))]
const EMPTY_BUCKET: u32 = u32::MAX;

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Clone, Copy)]
struct CachedFileMeta {
    name_hash: u64,
    name_off: u32,
    name_len: u32,
    data_off: u32,
    data_len: u32,
    is_binary: bool,
    stamp: FileStatStamp,
}

/// Immutable per-directory contiguous slab storing raw bytes for settled small files (`< 64 KiB`).
/// Binary (NUL-containing, non-BOM) files store `is_binary = true` with zero payload bytes.
#[cfg(any(windows, target_os = "macos", test))]
struct CachedDirSlab {
    names: Vec<u8>,
    data: Vec<u8>,
    entries: Vec<CachedFileMeta>,
    buckets: Vec<u32>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl CachedDirSlab {
    #[inline]
    fn name_slice(&self, meta: &CachedFileMeta) -> &[u8] {
        let start = meta.name_off as usize;
        let end = start + meta.name_len as usize;
        &self.names[start..end]
    }

    #[inline]
    fn data_slice(&self, meta: &CachedFileMeta) -> &[u8] {
        let start = meta.data_off as usize;
        let end = start + meta.data_len as usize;
        &self.data[start..end]
    }

    #[inline]
    fn lookup(&self, name: &[u8], stamp: FileStatStamp) -> Option<(u32, &CachedFileMeta)> {
        if self.buckets.is_empty() {
            return None;
        }
        let hash = fnv1a_64(name);
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        loop {
            let idx = self.buckets[slot];
            if idx == EMPTY_BUCKET {
                return None;
            }
            let meta = &self.entries[idx as usize];
            if meta.name_hash == hash && self.name_slice(meta) == name {
                return (meta.stamp == stamp).then_some((idx, meta));
            }
            slot = (slot + 1) & mask;
        }
    }

    #[cfg(test)]
    fn find_by_name(&self, name: &[u8]) -> Option<&CachedFileMeta> {
        if self.buckets.is_empty() {
            return None;
        }
        let hash = fnv1a_64(name);
        let mask = self.buckets.len() - 1;
        let mut slot = (hash as usize) & mask;
        loop {
            let idx = self.buckets[slot];
            if idx == EMPTY_BUCKET {
                return None;
            }
            let meta = &self.entries[idx as usize];
            if meta.name_hash == hash && self.name_slice(meta) == name {
                return Some(meta);
            }
            slot = (slot + 1) & mask;
        }
    }

    fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.names.capacity())
            .saturating_add(self.data.capacity())
            .saturating_add(
                self.entries
                    .capacity()
                    .saturating_mul(std::mem::size_of::<CachedFileMeta>()),
            )
            .saturating_add(
                self.buckets
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
    }
}

#[cfg(any(windows, target_os = "macos", test))]
struct CachedDirSlabBuilder {
    names: Vec<u8>,
    data: Vec<u8>,
    entries: Vec<CachedFileMeta>,
    max_bytes: usize,
    overflowed: bool,
}

#[cfg(any(windows, target_os = "macos", test))]
impl CachedDirSlabBuilder {
    fn new(max_bytes: usize, est_entries: usize) -> Self {
        let cap_entries = est_entries.min(max_bytes / std::mem::size_of::<CachedFileMeta>().max(1));
        Self {
            names: Vec::new(),
            data: Vec::new(),
            entries: Vec::with_capacity(cap_entries),
            max_bytes,
            overflowed: false,
        }
    }

    fn estimated_final_bytes(
        names_len: usize,
        data_len: usize,
        entry_count: usize,
    ) -> Option<usize> {
        let bucket_count = if entry_count == 0 {
            0
        } else {
            entry_count.checked_mul(2)?.checked_next_power_of_two()?
        };
        std::mem::size_of::<CachedDirSlab>()
            .checked_add(names_len)?
            .checked_add(data_len)?
            .checked_add(entry_count.checked_mul(std::mem::size_of::<CachedFileMeta>())?)?
            .checked_add(bucket_count.checked_mul(std::mem::size_of::<u32>())?)
    }

    fn push_raw(
        &mut self,
        name_hash: u64,
        name: &[u8],
        stamp: FileStatStamp,
        is_binary: bool,
        data: &[u8],
    ) {
        if self.overflowed {
            return;
        }
        let stored_data: &[u8] = if is_binary { &[] } else { data };
        let (Some(new_names_len), Some(new_data_len), Some(new_entries_len)) = (
            self.names.len().checked_add(name.len()),
            self.data.len().checked_add(stored_data.len()),
            self.entries.len().checked_add(1),
        ) else {
            self.overflowed = true;
            return;
        };
        if new_names_len > u32::MAX as usize
            || new_data_len > u32::MAX as usize
            || new_entries_len >= EMPTY_BUCKET as usize
        {
            self.overflowed = true;
            return;
        }
        let Some(final_bytes) =
            Self::estimated_final_bytes(new_names_len, new_data_len, new_entries_len)
        else {
            self.overflowed = true;
            return;
        };
        if final_bytes > self.max_bytes {
            self.overflowed = true;
            // Release accumulated buffers early when a single huge directory exceeds cache cap.
            self.names = Vec::new();
            self.data = Vec::new();
            self.entries = Vec::new();
            return;
        }

        let name_off = self.names.len() as u32;
        let name_len = name.len() as u32;
        let data_off = self.data.len() as u32;
        let data_len = stored_data.len() as u32;
        self.names.extend_from_slice(name);
        self.data.extend_from_slice(stored_data);
        self.entries.push(CachedFileMeta {
            name_hash,
            name_off,
            name_len,
            data_off,
            data_len,
            is_binary,
            stamp,
        });
    }

    fn build(mut self) -> Option<CachedDirSlab> {
        if self.overflowed || self.entries.is_empty() {
            return None;
        }
        let bucket_count = self
            .entries
            .len()
            .checked_mul(2)?
            .checked_next_power_of_two()?;
        let mut buckets = vec![EMPTY_BUCKET; bucket_count];
        let mask = bucket_count - 1;
        let mut has_dups = false;

        for (idx, meta) in self.entries.iter().enumerate() {
            let name =
                &self.names[meta.name_off as usize..(meta.name_off + meta.name_len) as usize];
            let mut slot = (meta.name_hash as usize) & mask;
            loop {
                let existing_idx = buckets[slot];
                if existing_idx == EMPTY_BUCKET {
                    buckets[slot] = idx as u32;
                    break;
                }
                let prev = &self.entries[existing_idx as usize];
                let prev_name =
                    &self.names[prev.name_off as usize..(prev.name_off + prev.name_len) as usize];
                if prev.name_hash == meta.name_hash && prev_name == name {
                    // Keep the latest entry if the OS returned a duplicate name mid-rename.
                    buckets[slot] = idx as u32;
                    has_dups = true;
                    break;
                }
                slot = (slot + 1) & mask;
            }
        }

        if has_dups {
            let mut keep = vec![false; self.entries.len()];
            for &b in &buckets {
                if b != EMPTY_BUCKET {
                    keep[b as usize] = true;
                }
            }
            let mut compact = Self::new(self.max_bytes, self.entries.len());
            for (idx, meta) in self.entries.iter().enumerate() {
                if keep[idx] {
                    let name = &self.names
                        [meta.name_off as usize..(meta.name_off + meta.name_len) as usize];
                    let data = &self.data
                        [meta.data_off as usize..(meta.data_off + meta.data_len) as usize];
                    compact.push_raw(meta.name_hash, name, meta.stamp, meta.is_binary, data);
                }
            }
            return compact.build();
        }

        self.names.shrink_to_fit();
        self.data.shrink_to_fit();
        self.entries.shrink_to_fit();
        Some(CachedDirSlab {
            names: self.names,
            data: self.data,
            entries: self.entries,
            buckets,
        })
    }
}

/// Reused per-worker hit tracker deduplicating entry indices during a single directory scan.
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Default)]
struct DirSeenTracker {
    hits: Vec<u32>,
    bits: Vec<u64>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl DirSeenTracker {
    fn reset(&mut self, existing_len: usize) {
        self.hits.clear();
        let words = existing_len.div_ceil(64);
        self.bits.clear();
        self.bits.resize(words, 0);
    }

    #[inline]
    fn mark_hit(&mut self, idx: u32) -> bool {
        let i = idx as usize;
        let word = i >> 6;
        let mask = 1u64 << (i & 63);
        if (self.bits[word] & mask) != 0 {
            return false;
        }
        self.bits[word] |= mask;
        self.hits.push(idx);
        true
    }
}

/// Reconciles live directory entries against an optional prior `CachedDirSlab`.
/// On a 100% cache hit, performs zero allocations, zero byte copies, and zero cache mutex writes.
#[cfg(any(windows, target_os = "macos", test))]
struct DirSlabReconciler {
    builder: Option<CachedDirSlabBuilder>,
    max_slab_bytes: usize,
}

#[cfg(any(windows, target_os = "macos", test))]
impl DirSlabReconciler {
    fn new(
        max_slab_bytes: usize,
        existing: Option<&CachedDirSlab>,
        seen: &mut DirSeenTracker,
    ) -> Self {
        seen.reset(existing.map_or(0, |s| s.entries.len()));
        Self {
            builder: None,
            max_slab_bytes,
        }
    }

    fn ensure_builder(
        &mut self,
        existing: Option<&CachedDirSlab>,
        seen: &DirSeenTracker,
    ) -> &mut CachedDirSlabBuilder {
        let max_bytes = self.max_slab_bytes;
        self.builder.get_or_insert_with(|| {
            let est = existing.map_or(seen.hits.len().saturating_add(16), |s| {
                s.entries.len().max(seen.hits.len()).saturating_add(4)
            });
            let mut b = CachedDirSlabBuilder::new(max_bytes, est);
            if let Some(slab) = existing {
                for &idx in &seen.hits {
                    let meta = &slab.entries[idx as usize];
                    b.push_raw(
                        meta.name_hash,
                        slab.name_slice(meta),
                        meta.stamp,
                        meta.is_binary,
                        slab.data_slice(meta),
                    );
                }
            }
            b
        })
    }

    #[inline]
    fn record_hit(
        &mut self,
        idx: u32,
        existing: Option<&CachedDirSlab>,
        seen: &mut DirSeenTracker,
    ) {
        if !seen.mark_hit(idx) {
            return;
        }
        if let (Some(builder), Some(slab)) = (self.builder.as_mut(), existing) {
            let meta = &slab.entries[idx as usize];
            builder.push_raw(
                meta.name_hash,
                slab.name_slice(meta),
                meta.stamp,
                meta.is_binary,
                slab.data_slice(meta),
            );
        }
    }

    fn record_fresh(
        &mut self,
        name: &[u8],
        stamp: FileStatStamp,
        bytes: &[u8],
        existing: Option<&CachedDirSlab>,
        seen: &DirSeenTracker,
    ) {
        // Matches `grep-searcher` `BinaryDetection::quit(b'\x00')` on complete `< 64 KiB` files:
        // UTF-16 BOM files contain legitimate NUL bytes and MUST preserve raw content.
        let is_binary = !has_text_bom(bytes) && memchr::memchr(0, bytes).is_some();
        let builder = self.ensure_builder(existing, seen);
        builder.push_raw(fnv1a_64(name), name, stamp, is_binary, bytes);
    }

    fn finish(
        self,
        dir_key: &[u8],
        cache: &DirContentCache,
        existing: Option<&CachedDirSlab>,
        seen: &mut DirSeenTracker,
        completed: bool,
    ) {
        if !completed {
            seen.hits.clear();
            return;
        }
        if let Some(builder) = self.builder {
            if let Some(slab) = builder.build() {
                cache.insert(dir_key, Arc::new(slab));
            } else if existing.is_some() {
                cache.remove(dir_key);
            }
        } else if let Some(prev) = existing {
            if seen.hits.len() < prev.entries.len() {
                if seen.hits.is_empty() {
                    cache.remove(dir_key);
                } else {
                    let mut b = CachedDirSlabBuilder::new(self.max_slab_bytes, seen.hits.len());
                    for &idx in &seen.hits {
                        let meta = &prev.entries[idx as usize];
                        b.push_raw(
                            meta.name_hash,
                            prev.name_slice(meta),
                            meta.stamp,
                            meta.is_binary,
                            prev.data_slice(meta),
                        );
                    }
                    if let Some(slab) = b.build() {
                        cache.insert(dir_key, Arc::new(slab));
                    } else {
                        cache.remove(dir_key);
                    }
                }
            }
        }
        seen.hits.clear();
    }
}

#[cfg(any(windows, target_os = "macos", test))]
struct CacheSlot {
    slab: Arc<CachedDirSlab>,
    bytes: usize,
    tick: u64,
}

#[cfg(any(windows, target_os = "macos", test))]
struct DirContentCacheInner {
    entries: HashMap<Arc<[u8]>, CacheSlot>,
    lru: BTreeMap<u64, Arc<[u8]>>,
    total_bytes: usize,
    clock: u64,
}

#[cfg(any(windows, target_os = "macos", test))]
impl DirContentCacheInner {
    #[inline]
    fn next_tick(&mut self) -> u64 {
        let tick = self.clock;
        self.clock = self.clock.wrapping_add(1);
        tick
    }
}

/// Process-wide, memory-bounded LRU cache of per-directory stat-validated small-file bytes.
#[cfg(any(windows, target_os = "macos", test))]
struct DirContentCache {
    max_bytes: usize,
    inner: parking_lot::Mutex<DirContentCacheInner>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl DirContentCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            inner: parking_lot::Mutex::new(DirContentCacheInner {
                entries: HashMap::new(),
                lru: BTreeMap::new(),
                total_bytes: 0,
                clock: 0,
            }),
        }
    }

    #[inline]
    fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    fn slot_approx_bytes(key_len: usize, slab: &CachedDirSlab) -> usize {
        key_len
            .saturating_add(slab.approx_bytes())
            .saturating_add(std::mem::size_of::<CacheSlot>())
            .saturating_add(std::mem::size_of::<Arc<[u8]>>() * 2)
    }

    fn has_any_with_prefix(&self, prefix: &[u8]) -> bool {
        let inner = self.inner.lock();
        inner.entries.keys().any(|k| k.starts_with(prefix))
    }

    fn get(&self, dir_key: &[u8]) -> Option<Arc<CachedDirSlab>> {
        let mut inner = self.inner.lock();
        let (old_tick, slab) = {
            let slot = inner.entries.get(dir_key)?;
            (slot.tick, Arc::clone(&slot.slab))
        };
        let new_tick = inner.next_tick();
        if let Some(key_arc) = inner.lru.remove(&old_tick) {
            inner.lru.insert(new_tick, key_arc);
            if let Some(slot) = inner.entries.get_mut(dir_key) {
                slot.tick = new_tick;
            }
        }
        Some(slab)
    }

    fn insert(&self, dir_key: &[u8], slab: Arc<CachedDirSlab>) {
        let entry_bytes = Self::slot_approx_bytes(dir_key.len(), &slab);
        let mut inner = self.inner.lock();
        if let Some(old) = inner.entries.remove(dir_key) {
            inner.lru.remove(&old.tick);
            inner.total_bytes = inner.total_bytes.saturating_sub(old.bytes);
        }
        if entry_bytes > self.max_bytes {
            return;
        }
        while inner.total_bytes.saturating_add(entry_bytes) > self.max_bytes {
            let Some((_, victim_key)) = inner.lru.pop_first() else {
                break;
            };
            if let Some(victim) = inner.entries.remove(victim_key.as_ref()) {
                inner.total_bytes = inner.total_bytes.saturating_sub(victim.bytes);
            }
        }
        let key: Arc<[u8]> = Arc::from(dir_key);
        let tick = inner.next_tick();
        inner.lru.insert(tick, Arc::clone(&key));
        inner.entries.insert(
            key,
            CacheSlot {
                slab,
                bytes: entry_bytes,
                tick,
            },
        );
        inner.total_bytes = inner.total_bytes.saturating_add(entry_bytes);
    }

    fn remove(&self, dir_key: &[u8]) {
        let mut inner = self.inner.lock();
        if let Some(old) = inner.entries.remove(dir_key) {
            inner.lru.remove(&old.tick);
            inner.total_bytes = inner.total_bytes.saturating_sub(old.bytes);
        }
    }

    fn clear(&self) {
        let mut inner = self.inner.lock();
        inner.entries.clear();
        inner.lru.clear();
        inner.total_bytes = 0;
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.inner.lock().total_bytes
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn global_dir_content_cache() -> &'static DirContentCache {
    static CACHE: OnceLock<DirContentCache> = OnceLock::new();
    CACHE.get_or_init(|| DirContentCache::new(CONTENT_CACHE_MAX_BYTES))
}

/// Clear the process-wide stat-validated per-directory search content cache (for workspace
/// teardown, tests, or cold-cache benchmarking). No-op on platforms without the cache.
pub fn clear_content_cache() {
    #[cfg(any(windows, target_os = "macos", test))]
    global_dir_content_cache().clear();
}

#[cfg(any(windows, test))]
const WIN_FILE_ID_EXTD_HEADER_LEN: usize = 88;

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
struct WinBulkDirEntry<'a> {
    next_offset: Option<usize>,
    name_le: &'a [u8],
    creation_time: i64,
    last_write_time: i64,
    change_time: i64,
    end_of_file: i64,
    attrs: u32,
    reparse_tag: u32,
    file_id: [u8; 16],
}

/// Safe parser for a single `FILE_ID_EXTD_DIR_INFO` record returned by
/// `GetFileInformationByHandleEx(..., FileIdExtdDirectory[Restart]Info, ...)`.
/// Fails closed (`None`) on truncated records, odd UTF-16 byte lengths, or overlapping
/// `NextEntryOffset` jumps.
#[cfg(any(windows, test))]
fn parse_win_file_id_extd_dir_entry(buf: &[u8], entry_off: usize) -> Option<WinBulkDirEntry<'_>> {
    let header_end = entry_off.checked_add(WIN_FILE_ID_EXTD_HEADER_LEN)?;
    if header_end > buf.len() {
        return None;
    }
    let next_rel = u32::from_le_bytes(buf[entry_off..entry_off + 4].try_into().ok()?) as usize;
    let creation_time = i64::from_le_bytes(buf[entry_off + 8..entry_off + 16].try_into().ok()?);
    let last_write_time = i64::from_le_bytes(buf[entry_off + 24..entry_off + 32].try_into().ok()?);
    let change_time = i64::from_le_bytes(buf[entry_off + 32..entry_off + 40].try_into().ok()?);
    let end_of_file = i64::from_le_bytes(buf[entry_off + 40..entry_off + 48].try_into().ok()?);
    let attrs = u32::from_le_bytes(buf[entry_off + 56..entry_off + 60].try_into().ok()?);
    let file_name_len =
        u32::from_le_bytes(buf[entry_off + 60..entry_off + 64].try_into().ok()?) as usize;
    let reparse_tag = u32::from_le_bytes(buf[entry_off + 68..entry_off + 72].try_into().ok()?);
    let file_id: [u8; 16] = buf[entry_off + 72..entry_off + 88].try_into().ok()?;

    if !file_name_len.is_multiple_of(2) {
        return None;
    }
    let name_end = header_end.checked_add(file_name_len)?;
    if name_end > buf.len() {
        return None;
    }
    let min_record_len = WIN_FILE_ID_EXTD_HEADER_LEN.checked_add(file_name_len)?;
    let next_offset = if next_rel == 0 {
        None
    } else {
        if next_rel < min_record_len {
            return None;
        }
        let next = entry_off.checked_add(next_rel)?;
        if next > buf.len() {
            return None;
        }
        Some(next)
    };

    Some(WinBulkDirEntry {
        next_offset,
        name_le: &buf[header_end..name_end],
        creation_time,
        last_write_time,
        change_time,
        end_of_file,
        attrs,
        reparse_tag,
        file_id,
    })
}

#[cfg(windows)]
#[inline]
fn is_dot_utf16le(name_le: &[u8]) -> bool {
    name_le.is_empty() || name_le == [b'.', 0] || name_le == [b'.', 0, b'.', 0]
}

#[cfg(windows)]
#[inline]
fn starts_with_dot_utf16le(name_le: &[u8]) -> bool {
    name_le.len() >= 2 && name_le[0] == b'.' && name_le[1] == 0
}

#[cfg(windows)]
#[inline]
fn decode_wide_le(name_le: &[u8], out: &mut Vec<u16>) {
    let (chunks, _) = name_le.as_chunks::<2>();
    out.clear();
    out.reserve(chunks.len());
    for &pair in chunks {
        out.push(u16::from_le_bytes(pair));
    }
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

#[cfg(windows)]
#[inline]
fn encode_wide_le(units: &[u16], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(units.len().saturating_mul(2));
    for &unit in units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
}

/// Directory-sharded parallel search for Windows using `GetFileInformationByHandleEx`
/// (`FileIdExtdDirectory[Restart]Info`) to fetch `(name, attrs, ReparsePointTag, EndOfFile,
/// CreationTime, LastWriteTime, ChangeTime, FileId)` in bulk 64 KiB slabs, validating the
/// process-wide small-file content cache with unforgeable `ChangeTime` + 128-bit `FileId`
/// (with racy-git safety) so same-tick atomic renames and `SetFileTime` preserves cannot serve
/// stale bytes. Falls back cleanly (uncached, fail-closed) to `FindFirstFileExW` on legacy or
/// virtual filesystems that do not implement `FileIdExtdDirectoryInfo`.
#[cfg(windows)]
fn walk_and_search_folder_fast(
    ctx: &FastSearchContext<'_>,
    walk_exclude_overrides: Option<&Override>,
    collected: &Mutex<Vec<FileSearchResult>>,
) {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo, FindClose,
        FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        GetFileInformationByHandleEx, ReadFile, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_SEQUENTIAL_SCAN, FILE_ID_EXTD_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_DATA,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH,
        OPEN_EXISTING, SYNCHRONIZE, WIN32_FIND_DATAW,
    };

    const _: () = assert!(WIN_FILE_ATTRIBUTE_REPARSE_POINT == FILE_ATTRIBUTE_REPARSE_POINT);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, NextEntryOffset) == 0);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, CreationTime) == 8);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, LastWriteTime) == 24);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, ChangeTime) == 32);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, EndOfFile) == 40);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileAttributes) == 56);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileNameLength) == 60);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, ReparsePointTag) == 68);
    const _: () = assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileId) == 72);
    const _: () =
        assert!(std::mem::offset_of!(FILE_ID_EXTD_DIR_INFO, FileName) == WIN_FILE_ID_EXTD_HEADER_LEN);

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

    struct WinWorkerState {
        scratch: FileSearchScratch,
        local_results: Vec<FileSearchResult>,
        local_subdirs: Vec<WinDirWork>,
        io_path: Vec<u16>,
        dir_key_buf: Vec<u8>,
        name_u16_buf: Vec<u16>,
        dir_buf: Vec<u64>,
        seen: DirSeenTracker,
        find_data: WIN32_FIND_DATAW,
    }

    /// Reads and searches a regular file at `worker.io_path[..dir_prefix_len] + name`.
    /// Returns `(outcome, Some(total))` when a complete `< 64 KiB` read matched `file_size`
    /// and `outcome.is_ok()`, pointing at `worker.scratch.read_buf[..total]`.
    fn open_and_search_win_file(
        dir_prefix_len: usize,
        name: &[u16],
        file_size: u64,
        remaining: usize,
        ctx: &FastSearchContext<'_>,
        worker: &mut WinWorkerState,
        file_matches: &mut Vec<TextSearchMatch>,
    ) -> (Result<bool, ()>, Option<usize>) {
        worker.io_path.truncate(dir_prefix_len);
        worker.io_path.extend_from_slice(name);
        worker.io_path.push(0);

        if file_size < SMALL_FILE_BUF_LEN as u64 {
            // SAFETY: `worker.io_path` is NUL-terminated UTF-16.
            let handle = unsafe {
                CreateFileW(
                    worker.io_path.as_ptr(),
                    FILE_READ_DATA | SYNCHRONIZE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | FILE_FLAG_SEQUENTIAL_SCAN,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return (Err(()), None);
            }
            let file_guard = WinFileHandle(handle);
            let expected = file_size as usize;
            let mut total = 0usize;
            let mut read_ok = true;
            while total < SMALL_FILE_BUF_LEN {
                let mut read_n: u32 = 0;
                let cap = (SMALL_FILE_BUF_LEN - total) as u32;
                // SAFETY: `read_buf[total..]` has `cap` writable bytes.
                let ok = unsafe {
                    ReadFile(
                        file_guard.0,
                        worker.scratch.read_buf.as_mut_ptr().add(total),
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
                (Err(()), None)
            } else if total == SMALL_FILE_BUF_LEN {
                // File grew concurrently past 64 KiB; stream it.
                let verbatim = PathBuf::from(OsString::from_wide(
                    &worker.io_path[..worker.io_path.len() - 1],
                ));
                let res = fs::File::open(&verbatim).map_err(|_| ()).and_then(|f| {
                    worker
                        .scratch
                        .search_large_file(ctx, &f, remaining, file_matches)
                });
                (res, None)
            } else {
                let slice_outcome = search_complete_slice_inner(
                    &mut worker.scratch.fast_searcher,
                    &mut worker.scratch.bom_searcher,
                    ctx,
                    &worker.scratch.read_buf[..total],
                    remaining,
                    file_matches,
                );
                let cached_len = (slice_outcome.is_ok() && total as u64 == file_size)
                    .then_some(total);
                (slice_outcome, cached_len)
            }
        } else {
            let verbatim = PathBuf::from(OsString::from_wide(
                &worker.io_path[..worker.io_path.len() - 1],
            ));
            let res = fs::File::open(&verbatim).map_err(|_| ()).and_then(|f| {
                worker
                    .scratch
                    .search_large_file(ctx, &f, remaining, file_matches)
            });
            (res, None)
        }
    }

    #[inline]
    fn win_entry_settled_stamp(
        entry: &WinBulkDirEntry<'_>,
        file_size: u64,
        win_cutoff: u64,
    ) -> Option<FileStatStamp> {
        if file_size == 0 || file_size >= SMALL_FILE_BUF_LEN as u64 {
            return None;
        }
        let last_write_100ns = u64::try_from(entry.last_write_time).ok()?;
        let change_100ns = u64::try_from(entry.change_time).ok()?;
        let creation_100ns = u64::try_from(entry.creation_time).ok()?;
        is_windows_stamp_settled(
            last_write_100ns,
            change_100ns,
            creation_100ns,
            entry.file_id,
            win_cutoff,
        )
        .then_some(FileStatStamp::Windows {
            file_size,
            last_write_100ns,
            change_100ns,
            creation_100ns,
            file_id: entry.file_id,
            attrs: entry.attrs,
        })
    }

    /// Scans `dir` using `GetFileInformationByHandleEx(FileIdExtdDirectory[Restart]Info)`.
    /// Returns `Err(())` only if no entries were consumed before an unsupported/error status,
    /// allowing the caller to fall back cleanly to uncached `FindFirstFileExW`.
    #[allow(clippy::too_many_arguments)]
    fn scan_win_dir_extd(
        dir_handle: HANDLE,
        dir: &WinDirWork,
        dir_prefix_len: usize,
        can_cache: bool,
        win_cutoff: u64,
        cache: &DirContentCache,
        queue: &DirQueue<WinDirWork>,
        ctx: &FastSearchContext<'_>,
        walk_exclude_overrides: Option<&Override>,
        worker: &mut WinWorkerState,
    ) -> Result<(), ()> {
        let is_root_dir = dir.rel_path.as_os_str().is_empty();
        let min_match_bytes = ctx.prefilter.min_match_bytes() as u64;
        let has_filters = ctx.has_path_filters();
        let has_dirty = !ctx.dirty_disk_paths.is_empty();
        let existing = if can_cache {
            cache.get(&worker.dir_key_buf)
        } else {
            None
        };
        let mut reconciler =
            DirSlabReconciler::new(cache.max_bytes(), existing.as_deref(), &mut worker.seen);
        let mut saw_any_entry = false;
        let mut had_parse_error = false;
        let mut reached_eof = false;
        let mut first_call = true;
        let buf_bytes_len = std::mem::size_of_val(worker.dir_buf.as_slice());

        loop {
            if ctx.should_stop() {
                break;
            }
            let info_class = if first_call {
                first_call = false;
                FileIdExtdDirectoryRestartInfo
            } else {
                FileIdExtdDirectoryInfo
            };
            // SAFETY: `dir_handle` is a valid directory handle; `dir_buf` is 8-byte aligned.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    dir_handle,
                    info_class,
                    worker.dir_buf.as_mut_ptr().cast(),
                    buf_bytes_len as u32,
                )
            };
            if ok == 0 {
                // SAFETY: Immediately retrieves last Win32 error for the failed call above.
                let err = unsafe { GetLastError() };
                if err == ERROR_NO_MORE_FILES {
                    reached_eof = true;
                    break;
                }
                if !saw_any_entry {
                    worker.seen.hits.clear();
                    return Err(());
                }
                break;
            }

            let mut offset = 0usize;
            loop {
                if ctx.should_stop() {
                    break;
                }
                // Parse header metadata from `dir_buf` in a tight scope so `worker` can be
                // mutably borrowed below for cache-miss I/O without aliasing `dir_buf`.
                let (
                    next_offset,
                    name_range,
                    attrs,
                    is_hidden,
                    is_symlink_reparse,
                    file_size,
                    win_stamp,
                ) = {
                    // SAFETY: `dir_buf` contains initialized `u64` words spanning `buf_bytes_len`.
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            worker.dir_buf.as_ptr().cast::<u8>(),
                            buf_bytes_len,
                        )
                    };
                    let Some(entry) = parse_win_file_id_extd_dir_entry(bytes, offset) else {
                        if !saw_any_entry {
                            worker.seen.hits.clear();
                            return Err(());
                        }
                        had_parse_error = true;
                        break;
                    };
                    saw_any_entry = true;
                    if is_dot_utf16le(entry.name_le) {
                        match entry.next_offset {
                            Some(next) => {
                                offset = next;
                                continue;
                            }
                            None => break,
                        }
                    }
                    let attrs = entry.attrs;
                    let is_hidden =
                        (attrs & FILE_ATTRIBUTE_HIDDEN) != 0 || starts_with_dot_utf16le(entry.name_le);
                    let is_symlink_reparse =
                        is_windows_symlink_or_mount_reparse(attrs, entry.reparse_tag);
                    let file_size = u64::try_from(entry.end_of_file).unwrap_or(0);
                    let win_stamp = if can_cache
                        && !is_symlink_reparse
                        && (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0
                    {
                        win_entry_settled_stamp(&entry, file_size, win_cutoff)
                    } else {
                        None
                    };
                    let name_start = offset + WIN_FILE_ID_EXTD_HEADER_LEN;
                    let name_end = name_start + entry.name_le.len();
                    (
                        entry.next_offset,
                        name_start..name_end,
                        attrs,
                        is_hidden,
                        is_symlink_reparse,
                        file_size,
                        win_stamp,
                    )
                };

                if !is_symlink_reparse {
                    if !ctx.include_hidden && is_hidden {
                        // Preserve already-cached unchanged hidden files so alternating
                        // `include_hidden` does not evict and rebuild the entire directory slab.
                        if (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0 {
                            if let (Some(stamp), Some(prev)) = (win_stamp, existing.as_deref()) {
                                // SAFETY: `name_range` was bounds-checked against `buf_bytes_len`.
                                let name_le = unsafe {
                                    &std::slice::from_raw_parts(
                                        worker.dir_buf.as_ptr().cast::<u8>(),
                                        buf_bytes_len,
                                    )[name_range]
                                };
                                if let Some((idx, _)) = prev.lookup(name_le, stamp) {
                                    reconciler.record_hit(idx, Some(prev), &mut worker.seen);
                                }
                            }
                        }
                    } else if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                        // SAFETY: `name_range` was bounds-checked against `buf_bytes_len`.
                        let name_le = unsafe {
                            &std::slice::from_raw_parts(
                                worker.dir_buf.as_ptr().cast::<u8>(),
                                buf_bytes_len,
                            )[name_range]
                        };
                        decode_wide_le(name_le, &mut worker.name_u16_buf);
                        let sub_name = OsString::from_wide(&worker.name_u16_buf);
                        let sub_rel = dir.rel_path.join(sub_name);
                        if !is_dir_excluded_by_override(&sub_rel, walk_exclude_overrides) {
                            let mut sub_io = Vec::with_capacity(
                                dir_prefix_len + worker.name_u16_buf.len() + 1,
                            );
                            sub_io.extend_from_slice(&dir.io_prefix);
                            sub_io.extend_from_slice(&worker.name_u16_buf);
                            sub_io.push(b'\\' as u16);
                            worker.local_subdirs.push(WinDirWork {
                                io_prefix: sub_io,
                                rel_path: sub_rel,
                            });
                            if is_root_dir && worker.local_subdirs.len() >= 16 {
                                queue.push_batch(&mut worker.local_subdirs, ctx);
                            }
                        }
                    } else if file_size > 0 {
                        if is_root_dir && !worker.local_subdirs.is_empty() {
                            queue.push_batch(&mut worker.local_subdirs, ctx);
                        }
                        let cached_hit = if let (Some(stamp), Some(prev)) =
                            (win_stamp, existing.as_deref())
                        {
                            // SAFETY: `name_range` was bounds-checked against `buf_bytes_len`.
                            let name_le = unsafe {
                                &std::slice::from_raw_parts(
                                    worker.dir_buf.as_ptr().cast::<u8>(),
                                    buf_bytes_len,
                                )[name_range.clone()]
                            };
                            prev.lookup(name_le, stamp).map(|(idx, meta)| {
                                reconciler.record_hit(idx, Some(prev), &mut worker.seen);
                                (meta.is_binary, idx)
                            })
                        } else {
                            None
                        };

                        let need_search = file_size >= min_match_bytes
                            && !matches!(cached_hit, Some((true, _)));

                        if need_search {
                            let mut name_decoded = false;
                            let mut cached_rel: Option<PathBuf> = None;
                            let mut cached_full: Option<PathBuf> = None;
                            let mut skip = false;

                            if has_filters || has_dirty {
                                // SAFETY: `name_range` was bounds-checked against `buf_bytes_len`.
                                let name_le = unsafe {
                                    &std::slice::from_raw_parts(
                                        worker.dir_buf.as_ptr().cast::<u8>(),
                                        buf_bytes_len,
                                    )[name_range.clone()]
                                };
                                decode_wide_le(name_le, &mut worker.name_u16_buf);
                                name_decoded = true;
                                let rel = dir
                                    .rel_path
                                    .join(OsString::from_wide(&worker.name_u16_buf));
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

                            if !skip {
                                let remaining = ctx.remaining_budget();
                                if remaining == 0 {
                                    reconciler.finish(
                                        &worker.dir_key_buf,
                                        cache,
                                        existing.as_deref(),
                                        &mut worker.seen,
                                        false,
                                    );
                                    return Ok(());
                                }
                                let mut file_matches = Vec::new();
                                let outcome = if let (Some((_, idx)), Some(prev)) =
                                    (cached_hit, existing.as_deref())
                                {
                                    let data = prev.data_slice(&prev.entries[idx as usize]);
                                    search_complete_slice_inner(
                                        &mut worker.scratch.fast_searcher,
                                        &mut worker.scratch.bom_searcher,
                                        ctx,
                                        data,
                                        remaining,
                                        &mut file_matches,
                                    )
                                } else {
                                    if !name_decoded {
                                        // SAFETY: `name_range` was bounds-checked against `buf_bytes_len`.
                                        let name_le = unsafe {
                                            &std::slice::from_raw_parts(
                                                worker.dir_buf.as_ptr().cast::<u8>(),
                                                buf_bytes_len,
                                            )[name_range.clone()]
                                        };
                                        decode_wide_le(name_le, &mut worker.name_u16_buf);
                                        name_decoded = true;
                                    }
                                    let name_tmp = std::mem::take(&mut worker.name_u16_buf);
                                    let (res, cached_len) = open_and_search_win_file(
                                        dir_prefix_len,
                                        &name_tmp,
                                        file_size,
                                        remaining,
                                        ctx,
                                        worker,
                                        &mut file_matches,
                                    );
                                    worker.name_u16_buf = name_tmp;
                                    if let (Some(stamp), Some(total)) = (win_stamp, cached_len) {
                                        // SAFETY: `name_range` was bounds-checked against `buf_bytes_len`.
                                        let name_le = unsafe {
                                            &std::slice::from_raw_parts(
                                                worker.dir_buf.as_ptr().cast::<u8>(),
                                                buf_bytes_len,
                                            )[name_range.clone()]
                                        };
                                        reconciler.record_fresh(
                                            name_le,
                                            stamp,
                                            &worker.scratch.read_buf[..total],
                                            existing.as_deref(),
                                            &worker.seen,
                                        );
                                    }
                                    res
                                };

                                if let Ok(ctx_done) = outcome {
                                    if !file_matches.is_empty() {
                                        let rel = cached_rel.unwrap_or_else(|| {
                                            if !name_decoded {
                                                // SAFETY: `name_range` was bounds-checked.
                                                let name_le = unsafe {
                                                    &std::slice::from_raw_parts(
                                                        worker.dir_buf.as_ptr().cast::<u8>(),
                                                        buf_bytes_len,
                                                    )[name_range.clone()]
                                                };
                                                decode_wide_le(name_le, &mut worker.name_u16_buf);
                                            }
                                            dir.rel_path
                                                .join(OsString::from_wide(&worker.name_u16_buf))
                                        });
                                        let full =
                                            cached_full.unwrap_or_else(|| ctx.folder.path.join(&rel));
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
                        }
                    }
                }

                match next_offset {
                    Some(next) => offset = next,
                    None => break,
                }
            }
        }

        if can_cache {
            reconciler.finish(
                &worker.dir_key_buf,
                cache,
                existing.as_deref(),
                &mut worker.seen,
                reached_eof && !had_parse_error && !ctx.should_stop(),
            );
        } else {
            worker.seen.hits.clear();
        }
        Ok(())
    }

    /// Uncached, fail-closed `FindFirstFileExW` fallback for filesystems lacking
    /// `FileIdExtdDirectoryInfo` (`ChangeTime` + `FileId`).
    fn scan_win_dir_find_fallback(
        dir: &WinDirWork,
        dir_prefix_len: usize,
        queue: &DirQueue<WinDirWork>,
        ctx: &FastSearchContext<'_>,
        walk_exclude_overrides: Option<&Override>,
        worker: &mut WinWorkerState,
    ) {
        worker.io_path.truncate(dir_prefix_len);
        worker.io_path.push(b'*' as u16);
        worker.io_path.push(0);

        // SAFETY: `worker.io_path` is NUL-terminated UTF-16 and `find_data` is writable.
        let raw_find = unsafe {
            FindFirstFileExW(
                worker.io_path.as_ptr(),
                FindExInfoBasic,
                (&mut worker.find_data as *mut WIN32_FIND_DATAW).cast(),
                FindExSearchNameMatch,
                std::ptr::null(),
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        if raw_find == INVALID_HANDLE_VALUE {
            return;
        }
        let _find_guard = WinFindHandle(raw_find);
        let is_root_dir = dir.rel_path.as_os_str().is_empty();
        let min_match_bytes = ctx.prefilter.min_match_bytes() as u64;
        let has_filters = ctx.has_path_filters();
        let has_dirty = !ctx.dirty_disk_paths.is_empty();

        loop {
            if ctx.should_stop() {
                break;
            }
            let name_len = worker
                .find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(worker.find_data.cFileName.len());
            worker.name_u16_buf.clear();
            worker
                .name_u16_buf
                .extend_from_slice(&worker.find_data.cFileName[..name_len]);
            let is_dot = name_len == 0
                || (name_len == 1 && worker.name_u16_buf[0] == b'.' as u16)
                || (name_len == 2
                    && worker.name_u16_buf[0] == b'.' as u16
                    && worker.name_u16_buf[1] == b'.' as u16);

            if !is_dot {
                let attrs = worker.find_data.dwFileAttributes;
                let is_hidden = (attrs & FILE_ATTRIBUTE_HIDDEN) != 0
                    || worker.name_u16_buf[0] == b'.' as u16;
                let is_symlink_reparse =
                    is_windows_symlink_or_mount_reparse(attrs, worker.find_data.dwReserved0);

                if (ctx.include_hidden || !is_hidden) && !is_symlink_reparse {
                    if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                        let sub_name = OsString::from_wide(&worker.name_u16_buf);
                        let sub_rel = dir.rel_path.join(sub_name);
                        if !is_dir_excluded_by_override(&sub_rel, walk_exclude_overrides) {
                            let mut sub_io = Vec::with_capacity(dir_prefix_len + name_len + 1);
                            sub_io.extend_from_slice(&dir.io_prefix);
                            sub_io.extend_from_slice(&worker.name_u16_buf);
                            sub_io.push(b'\\' as u16);
                            worker.local_subdirs.push(WinDirWork {
                                io_prefix: sub_io,
                                rel_path: sub_rel,
                            });
                            if is_root_dir && worker.local_subdirs.len() >= 16 {
                                queue.push_batch(&mut worker.local_subdirs, ctx);
                            }
                        }
                    } else {
                        if is_root_dir && !worker.local_subdirs.is_empty() {
                            queue.push_batch(&mut worker.local_subdirs, ctx);
                        }
                        let file_size = (u64::from(worker.find_data.nFileSizeHigh) << 32)
                            | u64::from(worker.find_data.nFileSizeLow);
                        if file_size > 0 && file_size >= min_match_bytes {
                            let mut cached_rel: Option<PathBuf> = None;
                            let mut cached_full: Option<PathBuf> = None;
                            let mut skip = false;

                            if has_filters || has_dirty {
                                let rel =
                                    dir.rel_path.join(OsString::from_wide(&worker.name_u16_buf));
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

                            if !skip {
                                let remaining = ctx.remaining_budget();
                                if remaining == 0 {
                                    break;
                                }
                                let mut file_matches = Vec::new();
                                let name_tmp = std::mem::take(&mut worker.name_u16_buf);
                                let (outcome, _) = open_and_search_win_file(
                                    dir_prefix_len,
                                    &name_tmp,
                                    file_size,
                                    remaining,
                                    ctx,
                                    worker,
                                    &mut file_matches,
                                );
                                worker.name_u16_buf = name_tmp;
                                if let Ok(ctx_done) = outcome {
                                    if !file_matches.is_empty() {
                                        let rel = cached_rel.unwrap_or_else(|| {
                                            dir.rel_path
                                                .join(OsString::from_wide(&worker.name_u16_buf))
                                        });
                                        let full = cached_full
                                            .unwrap_or_else(|| ctx.folder.path.join(&rel));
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
                        }
                    }
                }
            }

            // SAFETY: `_find_guard.0` is valid and `find_data` is writable.
            if unsafe { FindNextFileW(_find_guard.0, &mut worker.find_data) } == 0 {
                break;
            }
        }
    }

    let (io_root, can_cache_root) = match fs::canonicalize(&ctx.folder.path) {
        Ok(canon) => (canon, true),
        Err(_) => (ctx.folder.path.clone(), false),
    };
    let mut root_prefix: Vec<u16> = io_root.as_os_str().encode_wide().collect();
    if root_prefix.last() != Some(&(b'\\' as u16)) {
        root_prefix.push(b'\\' as u16);
    }

    let cache = global_dir_content_cache();
    let is_warm = if can_cache_root {
        let mut root_key_bytes = Vec::new();
        encode_wide_le(&root_prefix, &mut root_key_bytes);
        cache.has_any_with_prefix(&root_key_bytes)
    } else {
        false
    };
    let win_cutoff = windows_settled_cutoff(SystemTime::now());

    let queue = DirQueue::new(WinDirWork {
        io_prefix: root_prefix,
        rel_path: PathBuf::new(),
    });
    let num_threads = dir_search_worker_threads(is_warm);

    std::thread::scope(|scope| {
        for _ in 0..num_threads {
            let queue_ref = &queue;
            scope.spawn(move || {
                let mut worker = WinWorkerState {
                    scratch: FileSearchScratch::new(ctx.multiline),
                    local_results: Vec::new(),
                    local_subdirs: Vec::new(),
                    io_path: Vec::with_capacity(512),
                    dir_key_buf: Vec::with_capacity(512),
                    name_u16_buf: Vec::with_capacity(128),
                    // 64 KiB (8-byte aligned) holds ~550 `FILE_ID_EXTD_DIR_INFO` entries per call.
                    dir_buf: vec![0u64; 8 * 1024],
                    seen: DirSeenTracker::default(),
                    find_data: WIN32_FIND_DATAW::default(),
                };

                while let Some((dir, _guard)) = queue_ref.pop(ctx) {
                    if can_cache_root {
                        encode_wide_le(&dir.io_prefix, &mut worker.dir_key_buf);
                    }
                    worker.io_path.clear();
                    worker.io_path.extend_from_slice(&dir.io_prefix);
                    let dir_prefix_len = worker.io_path.len();
                    worker.io_path.push(0);

                    // SAFETY: `worker.io_path` is NUL-terminated UTF-16 directory path.
                    let raw_dir = unsafe {
                        CreateFileW(
                            worker.io_path.as_ptr(),
                            FILE_LIST_DIRECTORY | SYNCHRONIZE,
                            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                            std::ptr::null(),
                            OPEN_EXISTING,
                            FILE_FLAG_BACKUP_SEMANTICS,
                            std::ptr::null_mut(),
                        )
                    };
                    if raw_dir == INVALID_HANDLE_VALUE {
                        if can_cache_root {
                            cache.remove(&worker.dir_key_buf);
                        }
                        continue;
                    }
                    let dir_guard = WinFileHandle(raw_dir);

                    if scan_win_dir_extd(
                        dir_guard.0,
                        &dir,
                        dir_prefix_len,
                        can_cache_root,
                        win_cutoff,
                        cache,
                        queue_ref,
                        ctx,
                        walk_exclude_overrides,
                        &mut worker,
                    )
                    .is_err()
                    {
                        drop(dir_guard);
                        if can_cache_root {
                            cache.remove(&worker.dir_key_buf);
                        }
                        scan_win_dir_find_fallback(
                            &dir,
                            dir_prefix_len,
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

#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_CMN_NAME: u32 = 0x0000_0001;
#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_CMN_OBJID: u32 = 0x0000_0020;
#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_CMN_MODTIME: u32 = 0x0000_0400;
#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_CMN_CHGTIME: u32 = 0x0000_0800;
#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_CMN_FILEID: u32 = 0x0200_0000;
#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
#[cfg(any(target_os = "macos", test))]
const DARWIN_KNOWN_COMMON_ATTRS: u32 = DARWIN_ATTR_CMN_RETURNED_ATTRS
    | DARWIN_ATTR_CMN_NAME
    | DARWIN_ATTR_CMN_OBJTYPE
    | DARWIN_ATTR_CMN_OBJID
    | DARWIN_ATTR_CMN_MODTIME
    | DARWIN_ATTR_CMN_CHGTIME
    | DARWIN_ATTR_CMN_FILEID;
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
    obj_id: Option<u64>,
    file_id: Option<u64>,
    mod_time: Option<(i64, i64)>,
    chg_time: Option<(i64, i64)>,
    file_size: Option<u64>,
}

#[cfg(any(target_os = "macos", test))]
impl BulkDirEntry<'_> {
    /// Builds a cacheable metadata stamp when size, `mtime`, `ctime`, and at least one of
    /// `ATTR_CMN_OBJID` / `ATTR_CMN_FILEID` were returned by `getattrlistbulk(2)`.
    #[inline]
    fn stat_stamp(&self) -> Option<FileStatStamp> {
        let file_size = self.file_size?;
        let (mod_sec, mod_nsec) = self.mod_time?;
        let (chg_sec, chg_nsec) = self.chg_time?;
        if self.obj_id.is_none() && self.file_id.is_none() {
            return None;
        }
        Some(FileStatStamp::MacOs {
            file_size,
            obj_id: self.obj_id.unwrap_or(0),
            file_id: self.file_id.unwrap_or(0),
            mod_sec,
            mod_nsec,
            chg_sec,
            chg_nsec,
        })
    }
}

/// Safe parser for a single 4-byte-packed 64-bit Darwin `getattrlistbulk(2)` entry requesting
/// `ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_NAME | ATTR_CMN_OBJTYPE | ATTR_CMN_OBJID | ATTR_CMN_MODTIME
/// | ATTR_CMN_CHGTIME | ATTR_CMN_FILEID` and `ATTR_FILE_DATALENGTH`.
/// Fails closed (`None`) on any unexpected attribute bit so the cursor can never misalign, and
/// uses byte-slice `from_ne_bytes` so 64-bit values on 4-byte boundaries never trigger unaligned
/// pointer dereferences on `aarch64-apple-darwin` or `x86_64-apple-darwin`.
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
    let volattr = u32::from_ne_bytes(buf[entry_off + 8..entry_off + 12].try_into().ok()?);
    let dirattr = u32::from_ne_bytes(buf[entry_off + 12..entry_off + 16].try_into().ok()?);
    let fileattr = u32::from_ne_bytes(buf[entry_off + 16..entry_off + 20].try_into().ok()?);
    let forkattr = u32::from_ne_bytes(buf[entry_off + 20..entry_off + 24].try_into().ok()?);
    if (commonattr & !DARWIN_KNOWN_COMMON_ATTRS) != 0
        || volattr != 0
        || dirattr != 0
        || (fileattr & !DARWIN_ATTR_FILE_DATALENGTH) != 0
        || forkattr != 0
    {
        return None;
    }
    let mut cursor = entry_off + 24;

    let mut name: &[u8] = &[];
    let mut name_with_nul: &[u8] = &[];
    if (commonattr & DARWIN_ATTR_CMN_NAME) != 0 {
        if entry_end - cursor < 8 {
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
        if entry_end - cursor < 4 {
            return None;
        }
        obj_type = u32::from_ne_bytes(buf[cursor..cursor + 4].try_into().ok()?);
        cursor += 4;
    }

    let mut obj_id = None;
    if (commonattr & DARWIN_ATTR_CMN_OBJID) != 0 {
        if entry_end - cursor < 8 {
            return None;
        }
        obj_id = Some(u64::from_ne_bytes(
            buf[cursor..cursor + 8].try_into().ok()?,
        ));
        cursor += 8;
    }

    let mut mod_time = None;
    if (commonattr & DARWIN_ATTR_CMN_MODTIME) != 0 {
        if entry_end - cursor < 16 {
            return None;
        }
        let sec = i64::from_ne_bytes(buf[cursor..cursor + 8].try_into().ok()?);
        let nsec = i64::from_ne_bytes(buf[cursor + 8..cursor + 16].try_into().ok()?);
        mod_time = Some((sec, nsec));
        cursor += 16;
    }

    let mut chg_time = None;
    if (commonattr & DARWIN_ATTR_CMN_CHGTIME) != 0 {
        if entry_end - cursor < 16 {
            return None;
        }
        let sec = i64::from_ne_bytes(buf[cursor..cursor + 8].try_into().ok()?);
        let nsec = i64::from_ne_bytes(buf[cursor + 8..cursor + 16].try_into().ok()?);
        chg_time = Some((sec, nsec));
        cursor += 16;
    }

    let mut file_id = None;
    if (commonattr & DARWIN_ATTR_CMN_FILEID) != 0 {
        if entry_end - cursor < 8 {
            return None;
        }
        file_id = Some(u64::from_ne_bytes(
            buf[cursor..cursor + 8].try_into().ok()?,
        ));
        cursor += 8;
    }

    let mut file_size = None;
    if (fileattr & DARWIN_ATTR_FILE_DATALENGTH) != 0 {
        if entry_end - cursor < 8 {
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
        obj_id,
        file_id,
        mod_time,
        chg_time,
        file_size,
    })
}

#[cfg(target_os = "macos")]
#[inline]
fn encode_unix_dir_key(path: &Path, out: &mut Vec<u8>) {
    use std::os::unix::ffi::OsStrExt;
    out.clear();
    out.extend_from_slice(path.as_os_str().as_bytes());
    if out.last() != Some(&b'/') {
        out.push(b'/');
    }
}

/// Directory-sharded parallel search for Unix using `openat(dirfd, name, O_RDONLY | O_CLOEXEC)`
/// (eliminating ancestor path resolution / vnode lock contention and per-file `PathBuf`
/// allocations). On macOS, `getattrlistbulk` fetches `(name, obj_type, obj_id, mod_time,
/// chg_time, file_id, file_size)` in bulk to validate the bounded per-directory content cache
/// on live directory scans and complete cache-miss small-file reads in a single `read()` syscall.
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
        #[cfg(target_os = "macos")]
        macos_cutoff: Option<i128>,
        #[cfg(target_os = "macos")]
        dir_key_buf: Vec<u8>,
        #[cfg(target_os = "macos")]
        seen: DirSeenTracker,
    }

    struct UnixFileEntry<'a> {
        name_ptr: *const libc::c_char,
        name: &'a [u8],
        known_size: Option<u64>,
    }

    #[cfg(target_os = "macos")]
    fn search_cached_unix_slice(
        name: &[u8],
        data: &[u8],
        dir: &UnixDirWork,
        ctx: &FastSearchContext<'_>,
        worker: &mut UnixWorkerState,
    ) -> bool {
        let has_filters = ctx.has_path_filters();
        let has_dirty = !ctx.dirty_disk_paths.is_empty();
        let mut cached_rel: Option<PathBuf> = None;
        let mut cached_full: Option<PathBuf> = None;
        if has_filters || has_dirty {
            let rel = dir.rel_path.join(OsStr::from_bytes(name));
            if has_filters
                && !should_include_relative_path(
                    &rel,
                    ctx.file_exclude_overrides,
                    ctx.include_overrides,
                )
            {
                return true;
            }
            if has_dirty {
                let full = ctx.folder.path.join(&rel);
                if ctx.is_dirty_disk_path(&full) {
                    return true;
                }
                cached_full = Some(full);
            }
            cached_rel = Some(rel);
        }

        let remaining = ctx.remaining_budget();
        if remaining == 0 {
            return false;
        }
        let mut file_matches = Vec::new();
        let outcome = search_complete_slice_inner(
            &mut worker.scratch.fast_searcher,
            &mut worker.scratch.bom_searcher,
            ctx,
            data,
            remaining,
            &mut file_matches,
        );
        if let Ok(ctx_done) = outcome {
            if !file_matches.is_empty() {
                let rel = cached_rel.unwrap_or_else(|| dir.rel_path.join(OsStr::from_bytes(name)));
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
        true
    }

    /// Opens and searches a regular file relative to `dir_fd`. When a complete `< 64 KiB` file
    /// read matches `entry.known_size` and succeeds cleanly, returns `Some(total)` pointing at the
    /// live bytes in `worker.scratch.read_buf[..total]` for optional stat-validated caching.
    fn open_and_search_at(
        dir_fd: libc::c_int,
        entry: UnixFileEntry<'_>,
        dir: &UnixDirWork,
        ctx: &FastSearchContext<'_>,
        worker: &mut UnixWorkerState,
    ) -> Option<usize> {
        if entry
            .known_size
            .is_some_and(|size| size == 0 || size < ctx.prefilter.min_match_bytes() as u64)
        {
            return None;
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
                return None;
            }
            if has_dirty {
                let full = ctx.folder.path.join(&rel);
                if ctx.is_dirty_disk_path(&full) {
                    return None;
                }
                cached_full = Some(full);
            }
            cached_rel = Some(rel);
        }

        let remaining = ctx.remaining_budget();
        if remaining == 0 {
            return None;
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
                return None;
            }
        };
        // SAFETY: `raw_fd >= 0` is a freshly opened owned file descriptor.
        let owned_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let mut file_matches = Vec::new();
        let scratch = &mut worker.scratch;
        let mut cached_read_len = None;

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
                let res = search_complete_slice_inner(
                    &mut scratch.fast_searcher,
                    &mut scratch.bom_searcher,
                    ctx,
                    &scratch.read_buf[..total],
                    remaining,
                    &mut file_matches,
                );
                if res.is_ok() && entry.known_size == Some(total as u64) {
                    cached_read_len = Some(total);
                }
                res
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
        cached_read_len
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
                let _ = open_and_search_at(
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
        const _: () = assert!(DARWIN_ATTR_CMN_RETURNED_ATTRS == libc::ATTR_CMN_RETURNED_ATTRS);
        const _: () = assert!(DARWIN_ATTR_CMN_NAME == libc::ATTR_CMN_NAME);
        const _: () = assert!(DARWIN_ATTR_CMN_OBJTYPE == libc::ATTR_CMN_OBJTYPE);
        const _: () = assert!(DARWIN_ATTR_CMN_OBJID == libc::ATTR_CMN_OBJID);
        const _: () = assert!(DARWIN_ATTR_CMN_MODTIME == libc::ATTR_CMN_MODTIME);
        const _: () = assert!(DARWIN_ATTR_CMN_CHGTIME == libc::ATTR_CMN_CHGTIME);
        const _: () = assert!(DARWIN_ATTR_CMN_FILEID == libc::ATTR_CMN_FILEID);
        const _: () = assert!(DARWIN_ATTR_FILE_DATALENGTH == libc::ATTR_FILE_DATALENGTH);
        const _: () = assert!(std::mem::size_of::<libc::timespec>() == 16);

        let mut attr_list = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS
                | libc::ATTR_CMN_NAME
                | libc::ATTR_CMN_OBJTYPE
                | libc::ATTR_CMN_OBJID
                | libc::ATTR_CMN_MODTIME
                | libc::ATTR_CMN_CHGTIME
                | libc::ATTR_CMN_FILEID,
            volattr: 0,
            dirattr: 0,
            fileattr: libc::ATTR_FILE_DATALENGTH,
            forkattr: 0,
        };
        let buf_bytes_len = std::mem::size_of_val(attr_buf);
        let is_root_dir = dir.rel_path.as_os_str().is_empty();
        let min_match_bytes = ctx.prefilter.min_match_bytes() as u64;
        let cache = global_dir_content_cache();
        encode_unix_dir_key(&dir.io_path, &mut worker.dir_key_buf);
        let existing = cache.get(&worker.dir_key_buf);
        let mut reconciler =
            DirSlabReconciler::new(cache.max_bytes(), existing.as_deref(), &mut worker.seen);
        let mut saw_any_entry = false;
        let mut had_parse_error = false;

        loop {
            if ctx.should_stop() {
                reconciler.finish(
                    &worker.dir_key_buf,
                    cache,
                    existing.as_deref(),
                    &mut worker.seen,
                    false,
                );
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
                reconciler.finish(
                    &worker.dir_key_buf,
                    cache,
                    existing.as_deref(),
                    &mut worker.seen,
                    false,
                );
                return if saw_any_entry { Ok(()) } else { Err(()) };
            }
            if count == 0 {
                reconciler.finish(
                    &worker.dir_key_buf,
                    cache,
                    existing.as_deref(),
                    &mut worker.seen,
                    !had_parse_error && !ctx.should_stop(),
                );
                return Ok(());
            }

            // SAFETY: `attr_buf` contains initialized `u32` words spanning `buf_bytes_len` bytes.
            let bytes =
                unsafe { std::slice::from_raw_parts(attr_buf.as_ptr().cast::<u8>(), buf_bytes_len) };
            let mut offset = 0usize;
            for _ in 0..count {
                if ctx.should_stop() {
                    reconciler.finish(
                        &worker.dir_key_buf,
                        cache,
                        existing.as_deref(),
                        &mut worker.seen,
                        false,
                    );
                    return Ok(());
                }
                let Some(entry) = parse_getattrlistbulk_entry(bytes, offset) else {
                    if !saw_any_entry {
                        reconciler.finish(
                            &worker.dir_key_buf,
                            cache,
                            existing.as_deref(),
                            &mut worker.seen,
                            false,
                        );
                        return Err(());
                    }
                    had_parse_error = true;
                    break;
                };
                saw_any_entry = true;
                offset = entry.next_offset;
                if entry.name.is_empty() || entry.name == b"." || entry.name == b".." {
                    continue;
                }
                if !ctx.include_hidden && entry.name[0] == b'.' {
                    if entry.obj_type == DARWIN_VREG {
                        if let Some(prev) = existing.as_deref() {
                            if entry
                                .file_size
                                .is_some_and(|s| s > 0 && s < SMALL_FILE_BUF_LEN as u64)
                            {
                                if let (Some((ms, mn)), Some((cs, cn))) =
                                    (entry.mod_time, entry.chg_time)
                                {
                                    if is_macos_stamp_settled(ms, mn, cs, cn, worker.macos_cutoff) {
                                        if let Some(stamp) = entry.stat_stamp() {
                                            if let Some((idx, _)) = prev.lookup(entry.name, stamp) {
                                                reconciler.record_hit(
                                                    idx,
                                                    Some(prev),
                                                    &mut worker.seen,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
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
                    let settled_stamp = if entry
                        .file_size
                        .is_some_and(|s| s > 0 && s < SMALL_FILE_BUF_LEN as u64)
                    {
                        match (entry.mod_time, entry.chg_time) {
                            (Some((mod_sec, mod_nsec)), Some((chg_sec, chg_nsec)))
                                if is_macos_stamp_settled(
                                    mod_sec,
                                    mod_nsec,
                                    chg_sec,
                                    chg_nsec,
                                    worker.macos_cutoff,
                                ) =>
                            {
                                entry.stat_stamp()
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };

                    let cached_hit = if let (Some(stamp), Some(prev)) =
                        (settled_stamp, existing.as_deref())
                    {
                        prev.lookup(entry.name, stamp).map(|(idx, meta)| {
                            reconciler.record_hit(idx, Some(prev), &mut worker.seen);
                            (meta.is_binary, idx)
                        })
                    } else {
                        None
                    };

                    if let Some((is_binary, idx)) = cached_hit {
                        if !is_binary && entry.file_size.is_some_and(|s| s >= min_match_bytes) {
                            if let Some(prev) = existing.as_deref() {
                                let data = prev.data_slice(&prev.entries[idx as usize]);
                                if !search_cached_unix_slice(entry.name, data, dir, ctx, worker) {
                                    reconciler.finish(
                                        &worker.dir_key_buf,
                                        cache,
                                        existing.as_deref(),
                                        &mut worker.seen,
                                        false,
                                    );
                                    return Ok(());
                                }
                            }
                        }
                    } else {
                        if ctx.remaining_budget() == 0 {
                            reconciler.finish(
                                &worker.dir_key_buf,
                                cache,
                                existing.as_deref(),
                                &mut worker.seen,
                                false,
                            );
                            return Ok(());
                        }
                        let read_len = open_and_search_at(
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
                        if let (Some(stamp), Some(total)) = (settled_stamp, read_len) {
                            reconciler.record_fresh(
                                entry.name,
                                stamp,
                                &worker.scratch.read_buf[..total],
                                existing.as_deref(),
                                &worker.seen,
                            );
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    let (io_root, macos_cutoff, num_threads) = {
        let root = fs::canonicalize(&ctx.folder.path).unwrap_or_else(|_| ctx.folder.path.clone());
        let mut root_key = Vec::new();
        encode_unix_dir_key(&root, &mut root_key);
        let is_warm = global_dir_content_cache().has_any_with_prefix(&root_key);
        (
            root,
            macos_settled_cutoff(SystemTime::now()),
            dir_search_worker_threads(is_warm),
        )
    };
    #[cfg(not(target_os = "macos"))]
    let (io_root, num_threads) = (ctx.folder.path.clone(), search_worker_threads());

    let queue = DirQueue::new(UnixDirWork {
        io_path: io_root,
        rel_path: PathBuf::new(),
    });

    std::thread::scope(|scope| {
        for _ in 0..num_threads {
            let queue_ref = &queue;
            scope.spawn(move || {
                let mut worker = UnixWorkerState {
                    scratch: FileSearchScratch::new(ctx.multiline),
                    local_subdirs: Vec::new(),
                    local_results: Vec::new(),
                    #[cfg(target_os = "macos")]
                    macos_cutoff,
                    #[cfg(target_os = "macos")]
                    dir_key_buf: Vec::with_capacity(256),
                    #[cfg(target_os = "macos")]
                    seen: DirSeenTracker::default(),
                };
                // 64 KiB (4-byte aligned) holds ~600 bulk entries (~2 syscalls per 1K-file shard).
                #[cfg(target_os = "macos")]
                let mut attr_buf = vec![0u32; 16 * 1024];

                while let Some((dir, _guard)) = queue_ref.pop(ctx) {
                    let Ok(dir_cstr) = CString::new(dir.io_path.as_os_str().as_bytes()) else {
                        continue;
                    };
                    let is_root_dir = dir.rel_path.as_os_str().is_empty();
                    let open_flags = libc::O_RDONLY
                        | libc::O_DIRECTORY
                        | libc::O_CLOEXEC
                        | if is_root_dir { 0 } else { libc::O_NOFOLLOW };
                    let raw_dir_fd = loop {
                        // SAFETY: `dir_cstr` is a NUL-terminated path string.
                        let fd = unsafe { libc::open(dir_cstr.as_ptr(), open_flags) };
                        if fd >= 0 {
                            break fd;
                        }
                        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                            break -1;
                        }
                    };
                    if raw_dir_fd < 0 {
                        #[cfg(target_os = "macos")]
                        {
                            encode_unix_dir_key(&dir.io_path, &mut worker.dir_key_buf);
                            global_dir_content_cache().remove(&worker.dir_key_buf);
                        }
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
        auto_guess_encoding: query.auto_guess_encoding,
        ascii_query: query.query.is_ascii(),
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
        // Not UTF-8 on the matching line: found as the editor decodes it (Windows-1252)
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
                "shard_01/bad_utf8.rs",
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
        assert_eq!(gi_rels.len(), 6);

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
        assert_eq!(e1.stat_stamp(), None); // No obj_id/file_id/timestamps -> uncached fallback
        assert_eq!(e1.next_offset, 52);

        let e2 = parse_getattrlistbulk_entry(&buf, e1.next_offset).unwrap();
        assert_eq!(e2.name, b"sub");
        assert_eq!(e2.obj_type, DARWIN_VDIR);
        assert_eq!(e2.file_size, None);
        assert_eq!(e2.stat_stamp(), None);
        assert_eq!(e2.next_offset, buf.len());

        // Entry 3: 6-attr record (RETURNED_ATTRS | NAME | OBJTYPE | OBJID | MODTIME | CHGTIME + DATALENGTH).
        // Every 64-bit value sits at `offset % 8 == 4` matching XNU `ATTR_PACK8` / `ATTR_PACK_TIME`.
        let mut full6 = Vec::new();
        let name6 = b"six.rs\0";
        let len6: u32 = 84 + 8; // 84 fixed bytes + 7 name bytes + 1 pad = 92
        full6.extend_from_slice(&len6.to_ne_bytes());
        full6.extend_from_slice(
            &(DARWIN_ATTR_CMN_RETURNED_ATTRS
                | DARWIN_ATTR_CMN_NAME
                | DARWIN_ATTR_CMN_OBJTYPE
                | DARWIN_ATTR_CMN_OBJID
                | DARWIN_ATTR_CMN_MODTIME
                | DARWIN_ATTR_CMN_CHGTIME)
                .to_ne_bytes(),
        );
        full6.extend_from_slice(&0u32.to_ne_bytes());
        full6.extend_from_slice(&0u32.to_ne_bytes());
        full6.extend_from_slice(&DARWIN_ATTR_FILE_DATALENGTH.to_ne_bytes());
        full6.extend_from_slice(&0u32.to_ne_bytes());
        full6.extend_from_slice(&60i32.to_ne_bytes()); // +24 + 60 = +84
        full6.extend_from_slice(&(name6.len() as u32).to_ne_bytes());
        full6.extend_from_slice(&DARWIN_VREG.to_ne_bytes()); // +32
        assert_eq!(full6.len() % 8, 4);
        full6.extend_from_slice(&0x1122_3344_5566_7788u64.to_ne_bytes()); // +36 (OBJID)
        full6.extend_from_slice(&1_700_000_001i64.to_ne_bytes()); // +44 (MODTIME.tv_sec)
        full6.extend_from_slice(&123_456_789i64.to_ne_bytes()); // +52 (MODTIME.tv_nsec)
        full6.extend_from_slice(&1_700_000_002i64.to_ne_bytes()); // +60 (CHGTIME.tv_sec)
        full6.extend_from_slice(&987_654_321i64.to_ne_bytes()); // +68 (CHGTIME.tv_nsec)
        full6.extend_from_slice(&512i64.to_ne_bytes()); // +76 (DATALENGTH)
        full6.extend_from_slice(name6); // +84..+91
        full6.push(0); // pad to 92
        let p6 = parse_getattrlistbulk_entry(&full6, 0).unwrap();
        assert_eq!(p6.name, b"six.rs");
        assert_eq!(p6.obj_id, Some(0x1122_3344_5566_7788));
        assert_eq!(p6.file_id, None);
        assert_eq!(p6.mod_time, Some((1_700_000_001, 123_456_789)));
        assert_eq!(p6.chg_time, Some((1_700_000_002, 987_654_321)));
        assert_eq!(p6.file_size, Some(512));
        assert_eq!(
            p6.stat_stamp(),
            Some(FileStatStamp::MacOs {
                file_size: 512,
                obj_id: 0x1122_3344_5566_7788,
                file_id: 0,
                mod_sec: 1_700_000_001,
                mod_nsec: 123_456_789,
                chg_sec: 1_700_000_002,
                chg_nsec: 987_654_321,
            })
        );

        // Entry 4: full 7-attr APFS record adding 64-bit ATTR_CMN_FILEID.
        let mut full7 = Vec::new();
        let name7 = b"apfs.rs\0";
        let len7: u32 = 92 + 8;
        full7.extend_from_slice(&len7.to_ne_bytes());
        full7.extend_from_slice(&DARWIN_KNOWN_COMMON_ATTRS.to_ne_bytes());
        full7.extend_from_slice(&0u32.to_ne_bytes());
        full7.extend_from_slice(&0u32.to_ne_bytes());
        full7.extend_from_slice(&DARWIN_ATTR_FILE_DATALENGTH.to_ne_bytes());
        full7.extend_from_slice(&0u32.to_ne_bytes());
        full7.extend_from_slice(&68i32.to_ne_bytes()); // +24 + 68 = +92
        full7.extend_from_slice(&(name7.len() as u32).to_ne_bytes());
        full7.extend_from_slice(&DARWIN_VREG.to_ne_bytes()); // +32
        full7.extend_from_slice(&0xAAAA_BBBB_0000_0001u64.to_ne_bytes()); // +36 (OBJID)
        full7.extend_from_slice(&1_750_000_010i64.to_ne_bytes()); // +44
        full7.extend_from_slice(&42i64.to_ne_bytes()); // +52
        full7.extend_from_slice(&1_750_000_011i64.to_ne_bytes()); // +60
        full7.extend_from_slice(&99i64.to_ne_bytes()); // +68
        full7.extend_from_slice(&0x0001_0002_0003_0004u64.to_ne_bytes()); // +76 (FILEID)
        full7.extend_from_slice(&2048i64.to_ne_bytes()); // +84 (DATALENGTH)
        full7.extend_from_slice(name7); // +92..+100
        let p7 = parse_getattrlistbulk_entry(&full7, 0).unwrap();
        assert_eq!(p7.name, b"apfs.rs");
        assert_eq!(p7.file_id, Some(0x0001_0002_0003_0004));
        assert_eq!(p7.file_size, Some(2048));
        assert_eq!(
            p7.stat_stamp(),
            Some(FileStatStamp::MacOs {
                file_size: 2048,
                obj_id: 0xAAAA_BBBB_0000_0001,
                file_id: 0x0001_0002_0003_0004,
                mod_sec: 1_750_000_010,
                mod_nsec: 42,
                chg_sec: 1_750_000_011,
                chg_nsec: 99,
            })
        );

        // Unknown attribute bits fail closed (e.g. ATTR_CMN_ERROR, non-zero volattr, extra fileattr).
        let mut bad_cmn = full7.clone();
        bad_cmn[4..8].copy_from_slice(&(DARWIN_KNOWN_COMMON_ATTRS | 0x2000_0000).to_ne_bytes());
        assert!(parse_getattrlistbulk_entry(&bad_cmn, 0).is_none());

        let mut bad_vol = full7.clone();
        bad_vol[8..12].copy_from_slice(&1u32.to_ne_bytes());
        assert!(parse_getattrlistbulk_entry(&bad_vol, 0).is_none());

        let mut bad_file = full7.clone();
        bad_file[16..20].copy_from_slice(&(DARWIN_ATTR_FILE_DATALENGTH | 0x1).to_ne_bytes());
        assert!(parse_getattrlistbulk_entry(&bad_file, 0).is_none());

        // Truncated or malformed entries return None safely.
        assert!(parse_getattrlistbulk_entry(&full7[..80], 0).is_none());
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

    #[test]
    fn test_dir_content_cache_lru_bounds_reconciler_and_racy_cutoffs() {
        use std::time::Duration;

        assert_eq!(
            global_dir_content_cache().max_bytes(),
            CONTENT_CACHE_MAX_BYTES
        );

        let test_fid = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let make_stamp = |size: u64, ver: u64| FileStatStamp::Windows {
            file_size: size,
            last_write_100ns: 133_000_000_000_000_000 + ver,
            change_100ns: 133_000_000_000_000_000 + ver,
            creation_100ns: 133_000_000_000_000_000,
            file_id: test_fid,
            attrs: 0x20,
        };
        let build_one = |name: &[u8], payload: &[u8], ver: u64| -> Arc<CachedDirSlab> {
            let mut b = CachedDirSlabBuilder::new(64 * 1024, 1);
            b.push_raw(
                fnv1a_64(name),
                name,
                make_stamp(payload.len() as u64, ver),
                false,
                payload,
            );
            Arc::new(b.build().unwrap())
        };

        // Measure exact slot size for 1 KiB payload to pick a tight cap holding exactly 2 dirs.
        let sample = build_one(b"a.rs", &[b'x'; 1024], 1);
        let one_slot = DirContentCache::slot_approx_bytes(b"/tmp/foo/d1/".len(), &sample);
        let cap = one_slot * 2 + 16;
        let cache = DirContentCache::new(cap);

        cache.insert(b"/tmp/foo/d1/", build_one(b"a.rs", &[b'1'; 1024], 1));
        cache.insert(b"/tmp/foo/d2/", build_one(b"a.rs", &[b'2'; 1024], 2));
        assert_eq!(cache.len(), 2);
        assert!(cache.total_bytes() <= cap);
        assert!(cache.has_any_with_prefix(b"/tmp/foo/"));
        assert!(!cache.has_any_with_prefix(b"/tmp/fo/"));

        // Touch d1 so d2 becomes LRU victim when d3 is inserted.
        assert!(cache.get(b"/tmp/foo/d1/").is_some());
        cache.insert(b"/tmp/foo/d3/", build_one(b"a.rs", &[b'3'; 1024], 3));
        assert_eq!(cache.len(), 2);
        assert!(cache.total_bytes() <= cap);
        assert!(cache.get(b"/tmp/foo/d1/").is_some());
        assert!(cache.get(b"/tmp/foo/d2/").is_none());
        assert!(cache.get(b"/tmp/foo/d3/").is_some());

        // Oversized single slab is rejected AND evicts stale prior entry for the same key.
        let huge = build_one(b"big.rs", &[b'z'; 4096], 9);
        cache.insert(b"/tmp/foo/d1/", huge);
        assert!(cache.get(b"/tmp/foo/d1/").is_none());
        assert!(cache.total_bytes() <= cap);

        // Duplicate filename dedup in builder retains the latest entry and compacts `entries.len()`.
        let mut dup_builder = CachedDirSlabBuilder::new(64 * 1024, 4);
        dup_builder.push_raw(fnv1a_64(b"dup.rs"), b"dup.rs", make_stamp(3, 1), false, b"old");
        dup_builder.push_raw(fnv1a_64(b"keep.rs"), b"keep.rs", make_stamp(2, 1), false, b"ok");
        dup_builder.push_raw(fnv1a_64(b"dup.rs"), b"dup.rs", make_stamp(3, 2), false, b"new");
        let dup_slab = dup_builder.build().unwrap();
        assert_eq!(dup_slab.entries.len(), 2);
        let (_, latest) = dup_slab.lookup(b"dup.rs", make_stamp(3, 2)).unwrap();
        assert_eq!(dup_slab.data_slice(latest), b"new");
        assert!(dup_slab.lookup(b"dup.rs", make_stamp(3, 1)).is_none());

        // Reconciler: store binary (0 bytes) + UTF-16 BOM (raw bytes) + UTF-8 text.
        let rec_cache = DirContentCache::new(64 * 1024);
        let mut seen = DirSeenTracker::default();
        let utf16_bytes = b"\xFF\xFEh\x00i\x00";
        let bin_bytes = b"ELF\x00binary_payload";
        let txt_bytes = b"hello world";
        let key = b"/ws/dir/";

        let mut rec = DirSlabReconciler::new(rec_cache.max_bytes(), None, &mut seen);
        rec.record_fresh(b"bin.dat", make_stamp(bin_bytes.len() as u64, 1), bin_bytes, None, &seen);
        rec.record_fresh(b"u16.txt", make_stamp(utf16_bytes.len() as u64, 1), utf16_bytes, None, &seen);
        rec.record_fresh(b"a.rs", make_stamp(txt_bytes.len() as u64, 1), txt_bytes, None, &seen);
        rec.finish(key, &rec_cache, None, &mut seen, true);

        let slab1 = rec_cache.get(key).unwrap();
        let bin_meta = slab1.find_by_name(b"bin.dat").unwrap();
        assert!(bin_meta.is_binary);
        assert_eq!(bin_meta.data_len, 0);
        let u16_meta = slab1.find_by_name(b"u16.txt").unwrap();
        assert!(!u16_meta.is_binary);
        assert_eq!(slab1.data_slice(u16_meta), utf16_bytes);

        // 100% cache hit (even with a duplicate OS entry) preserves the exact `Arc` pointer.
        let mut rec2 = DirSlabReconciler::new(rec_cache.max_bytes(), Some(&slab1), &mut seen);
        for (n, sz) in [
            (&b"bin.dat"[..], bin_bytes.len()),
            (&b"bin.dat"[..], bin_bytes.len()), // duplicate entry during scan
            (&b"u16.txt"[..], utf16_bytes.len()),
            (&b"a.rs"[..], txt_bytes.len()),
        ] {
            let (idx, _) = slab1.lookup(n, make_stamp(sz as u64, 1)).unwrap();
            rec2.record_hit(idx, Some(&slab1), &mut seen);
        }
        rec2.finish(key, &rec_cache, Some(&slab1), &mut seen, true);
        let slab2 = rec_cache.get(key).unwrap();
        assert!(Arc::ptr_eq(&slab1, &slab2));

        // Incomplete scan (`completed = false`) leaves existing slab untouched.
        let mut rec_abort = DirSlabReconciler::new(rec_cache.max_bytes(), Some(&slab1), &mut seen);
        let (idx_a, _) = slab1.lookup(b"a.rs", make_stamp(txt_bytes.len() as u64, 1)).unwrap();
        rec_abort.record_hit(idx_a, Some(&slab1), &mut seen);
        rec_abort.finish(key, &rec_cache, Some(&slab1), &mut seen, false);
        assert!(Arc::ptr_eq(&slab1, &rec_cache.get(key).unwrap()));

        // Partial hit with duplicate of kept entry still detects deleted files and compacts.
        let mut rec_del = DirSlabReconciler::new(rec_cache.max_bytes(), Some(&slab1), &mut seen);
        rec_del.record_hit(idx_a, Some(&slab1), &mut seen);
        rec_del.record_hit(idx_a, Some(&slab1), &mut seen);
        rec_del.record_hit(idx_a, Some(&slab1), &mut seen);
        rec_del.finish(key, &rec_cache, Some(&slab1), &mut seen, true);
        let slab3 = rec_cache.get(key).unwrap();
        assert_eq!(slab3.entries.len(), 1);
        assert!(slab3.find_by_name(b"a.rs").is_some());
        assert!(slab3.find_by_name(b"bin.dat").is_none());

        // Empty completed scan removes the directory entry entirely.
        let rec_empty = DirSlabReconciler::new(rec_cache.max_bytes(), Some(&slab3), &mut seen);
        rec_empty.finish(key, &rec_cache, Some(&slab3), &mut seen, true);
        assert!(rec_cache.get(key).is_none());

        // `clear()` drops all cached entries and resets `total_bytes` to zero.
        rec_cache.insert(key, sample);
        assert_eq!(rec_cache.len(), 1);
        assert!(rec_cache.total_bytes() > 0);
        rec_cache.clear();
        assert_eq!(rec_cache.len(), 0);
        assert_eq!(rec_cache.total_bytes(), 0);

        // Windows racy-git cutoff boundary checks (incl. ChangeTime, FileId, and coarse 2s margin).
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let win_cutoff = windows_settled_cutoff(now);
        let zero_fid = [0u8; 16];
        assert!(is_windows_stamp_settled(
            win_cutoff - 1,
            win_cutoff - 1,
            win_cutoff - 1,
            test_fid,
            win_cutoff
        ));
        assert!(!is_windows_stamp_settled(
            win_cutoff,
            win_cutoff - 1,
            win_cutoff - 1,
            test_fid,
            win_cutoff
        )); // at mtime margin
        assert!(!is_windows_stamp_settled(
            win_cutoff - 1,
            win_cutoff,
            win_cutoff - 1,
            test_fid,
            win_cutoff
        )); // at ChangeTime margin
        assert!(!is_windows_stamp_settled(
            win_cutoff + WINDOWS_RACY_MARGIN_100NS + 1,
            win_cutoff - 1,
            win_cutoff - 1,
            test_fid,
            win_cutoff
        )); // future mtime
        assert!(!is_windows_stamp_settled(
            0,
            win_cutoff - 1,
            win_cutoff - 1,
            test_fid,
            win_cutoff
        )); // unset mtime
        assert!(!is_windows_stamp_settled(
            win_cutoff - 1,
            0,
            win_cutoff - 1,
            test_fid,
            win_cutoff
        )); // unset ChangeTime (FAT32 fail-closed)
        assert!(!is_windows_stamp_settled(
            win_cutoff - 1,
            win_cutoff - 1,
            win_cutoff - 1,
            zero_fid,
            win_cutoff
        )); // zero FileId (virtual FS fail-closed)
        assert!(!is_windows_stamp_settled(
            win_cutoff - 10,
            win_cutoff - 10,
            win_cutoff,
            test_fid,
            win_cutoff
        )); // racy creation
        let whole_sec_1s_ago = system_time_to_windows_100ns(now).unwrap() - 10_000_000;
        let whole_sec_3s_ago = system_time_to_windows_100ns(now).unwrap() - 30_000_000;
        assert!(!is_windows_stamp_settled(
            whole_sec_1s_ago,
            whole_sec_1s_ago,
            whole_sec_3s_ago,
            test_fid,
            win_cutoff
        )); // coarse whole-second stamp inside 2s window
        assert!(is_windows_stamp_settled(
            whole_sec_3s_ago,
            whole_sec_3s_ago,
            whole_sec_3s_ago,
            test_fid,
            win_cutoff
        )); // coarse whole-second stamp settled past 2s window
        let pre_epoch = UNIX_EPOCH - Duration::from_secs(1);
        assert_eq!(windows_settled_cutoff(pre_epoch), 0);
        assert!(!is_windows_stamp_settled(
            1,
            1,
            0,
            test_fid,
            windows_settled_cutoff(pre_epoch)
        ));

        // Windows `FILE_ID_EXTD_DIR_INFO` byte parser checks (2 chained records + malformed bounds).
        let mut win_buf = Vec::new();
        let name1_le: Vec<u8> = "a.rs"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let rec1_len = (WIN_FILE_ID_EXTD_HEADER_LEN + name1_le.len()).next_multiple_of(8);
        win_buf.resize(rec1_len, 0);
        win_buf[0..4].copy_from_slice(&(rec1_len as u32).to_le_bytes());
        win_buf[8..16].copy_from_slice(&100i64.to_le_bytes()); // CreationTime
        win_buf[24..32].copy_from_slice(&200i64.to_le_bytes()); // LastWriteTime
        win_buf[32..40].copy_from_slice(&300i64.to_le_bytes()); // ChangeTime
        win_buf[40..48].copy_from_slice(&42i64.to_le_bytes()); // EndOfFile
        win_buf[56..60].copy_from_slice(&0x20u32.to_le_bytes()); // FileAttributes
        win_buf[60..64].copy_from_slice(&(name1_le.len() as u32).to_le_bytes());
        win_buf[68..72].copy_from_slice(&WIN_IO_REPARSE_TAG_SYMLINK.to_le_bytes());
        win_buf[72..88].copy_from_slice(&test_fid);
        win_buf[88..88 + name1_le.len()].copy_from_slice(&name1_le);

        let name2_le: Vec<u8> = "b.txt"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let rec2_off = win_buf.len();
        win_buf.resize(rec2_off + WIN_FILE_ID_EXTD_HEADER_LEN + name2_le.len(), 0);
        win_buf[rec2_off + 60..rec2_off + 64]
            .copy_from_slice(&(name2_le.len() as u32).to_le_bytes());
        win_buf[rec2_off + 88..rec2_off + 88 + name2_le.len()].copy_from_slice(&name2_le);

        let e1 = parse_win_file_id_extd_dir_entry(&win_buf, 0).unwrap();
        assert_eq!(e1.next_offset, Some(rec2_off));
        assert_eq!(e1.name_le, name1_le.as_slice());
        assert_eq!(e1.creation_time, 100);
        assert_eq!(e1.last_write_time, 200);
        assert_eq!(e1.change_time, 300);
        assert_eq!(e1.end_of_file, 42);
        assert_eq!(e1.attrs, 0x20);
        assert_eq!(e1.reparse_tag, WIN_IO_REPARSE_TAG_SYMLINK);
        assert_eq!(e1.file_id, test_fid);
        let e2 = parse_win_file_id_extd_dir_entry(&win_buf, rec2_off).unwrap();
        assert_eq!(e2.next_offset, None);
        assert_eq!(e2.name_le, name2_le.as_slice());
        assert!(parse_win_file_id_extd_dir_entry(&win_buf[..80], 0).is_none());
        let mut bad_odd = win_buf.clone();
        bad_odd[60..64].copy_from_slice(&3u32.to_le_bytes());
        assert!(parse_win_file_id_extd_dir_entry(&bad_odd, 0).is_none());
        let mut bad_overlap = win_buf.clone();
        bad_overlap[0..4].copy_from_slice(&88u32.to_le_bytes());
        assert!(parse_win_file_id_extd_dir_entry(&bad_overlap, 0).is_none());
        let mut bad_oob = win_buf.clone();
        bad_oob[0..4].copy_from_slice(&9999u32.to_le_bytes());
        assert!(parse_win_file_id_extd_dir_entry(&bad_oob, 0).is_none());

        // macOS racy-git cutoff boundary checks (incl. coarse 2s margin for HFS+/FAT32).
        let mac_cutoff = macos_settled_cutoff(now);
        let old_sec = 1_699_999_999;
        assert!(is_macos_stamp_settled(old_sec, 989_999_999, old_sec, 0, mac_cutoff));
        assert!(!is_macos_stamp_settled(old_sec, 990_000_000, old_sec, 0, mac_cutoff)); // at 10ms margin
        assert!(!is_macos_stamp_settled(old_sec, 0, old_sec, 990_000_000, mac_cutoff)); // racy ctime
        assert!(!is_macos_stamp_settled(old_sec, 0, old_sec, 0, mac_cutoff)); // coarse whole-sec inside 2s
        assert!(is_macos_stamp_settled(old_sec - 2, 0, old_sec - 2, 0, mac_cutoff)); // coarse settled past 2s
        assert!(!is_macos_stamp_settled(1_700_000_005, 0, old_sec, 0, mac_cutoff)); // future mtime
        assert!(!is_macos_stamp_settled(old_sec, -1, old_sec, 0, mac_cutoff)); // invalid nsec
        assert!(!is_macos_stamp_settled(old_sec, 1_000_000_000, old_sec, 0, mac_cutoff)); // invalid nsec
        assert!(is_macos_stamp_settled(-10, 500_000_000, old_sec, 0, mac_cutoff)); // pre-1970 file ok
        assert_eq!(macos_settled_cutoff(pre_epoch), None);
        assert!(!is_macos_stamp_settled(old_sec, 0, old_sec, 0, None));
    }

    #[test]
    fn test_workspace_search_content_cache_invalidation_and_racy_writes() {
        use std::time::Duration;

        // Margin strictly exceeds Windows 50ms racy window + 15.6ms NTFS tick quantization.
        const SETTLE_SLEEP: Duration = Duration::from_millis(90);

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let folders = vec![WorkspaceFolder::new(root.to_path_buf(), None, 0)];

        // 1. Immediate same-size overwrite (racy-git protection at BOTH store-time and read-time).
        let racy_path = root.join("racy.rs");
        fs::write(&racy_path, "token_aaaa\n").unwrap();
        let q_fast = |text: &str| SearchQuery {
            query: text.to_string(),
            use_gitignore: false,
            ..Default::default()
        };
        assert_eq!(try_search_text(&folders, &q_fast("token_aaaa")).unwrap().total_matches, 1);
        // Overwrite with identical byte length immediately (potentially within same FS tick).
        fs::write(&racy_path, "token_bbbb\n").unwrap();
        assert_eq!(try_search_text(&folders, &q_fast("token_aaaa")).unwrap().total_matches, 0);
        assert_eq!(try_search_text(&folders, &q_fast("token_bbbb")).unwrap().total_matches, 1);
        // Even after settling past the racy margin, `token_aaaa` must NOT have been cached.
        std::thread::sleep(SETTLE_SLEEP);
        assert_eq!(try_search_text(&folders, &q_fast("token_aaaa")).unwrap().total_matches, 0);
        assert_eq!(try_search_text(&folders, &q_fast("token_bbbb")).unwrap().total_matches, 1);

        // 2. Populate settled directory with text, binary, UTF-16 LE BOM, and > 64 KiB files.
        let alpha_path = root.join("alpha.rs");
        let beta_path = root.join("beta.txt");
        let bin_path = root.join("bin.dat");
        let utf16_path = root.join("utf16.txt");
        let large_path = root.join("large.rs");

        fs::write(&alpha_path, "line0\nAlphaWord alpha_second\nline2\n").unwrap();
        fs::write(&beta_path, "beta_only_marker 12345\n").unwrap();
        fs::write(&bin_path, b"BIN\x00alpha_hidden_inside_binary_file_padding").unwrap();
        let mut utf16 = vec![0xFFu8, 0xFEu8];
        for unit in "alpha_u16 beta_u16\n".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&utf16_path, &utf16).unwrap();
        let mut large_data = "x".repeat(SMALL_FILE_BUF_LEN + 128);
        large_data.push_str("\nlarge_v1\n");
        fs::write(&large_path, &large_data).unwrap();

        std::thread::sleep(SETTLE_SLEEP);

        // Distinct queries against the same settled warm files (proves zero query-result caching).
        let r_alpha = try_search_text(&folders, &q_fast("alpha")).unwrap();
        assert_eq!(r_alpha.total_matches, 3); // 2 in alpha.rs + 1 in utf16.txt; bin.dat skipped!
        assert!(r_alpha.file_results.iter().all(|f| !f.relative_path.ends_with("bin.dat")));

        let r_case = try_search_text(
            &folders,
            &SearchQuery {
                query: "AlphaWord".to_string(),
                match_case: true,
                use_gitignore: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_case.total_matches, 1);

        let r_whole = try_search_text(
            &folders,
            &SearchQuery {
                query: "alpha".to_string(),
                match_whole_word: true,
                use_gitignore: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_whole.total_matches, 0);

        let r_regex = try_search_text(
            &folders,
            &SearchQuery {
                query: r"marker\s+\d{5}".to_string(),
                is_regex: true,
                use_gitignore: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_regex.total_matches, 1);

        let r_ctx = try_search_text(
            &folders,
            &SearchQuery {
                query: "AlphaWord".to_string(),
                use_gitignore: false,
                context_lines_before: 1,
                context_lines_after: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_ctx.file_results[0].matches[0].context_before.len(), 1);
        assert_eq!(r_ctx.file_results[0].matches[0].context_after.len(), 1);

        let r_glob = try_search_text(
            &folders,
            &SearchQuery {
                query: "alpha".to_string(),
                use_gitignore: false,
                files_to_include: vec!["*.txt".to_string()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_glob.total_matches, 1);
        assert!(r_glob.file_results[0].relative_path.ends_with("utf16.txt"));

        // Second distinct query hitting cached UTF-16 LE BOM content.
        assert_eq!(try_search_text(&folders, &q_fast("beta_u16")).unwrap().total_matches, 1);

        // Verify slab invariants on platforms that populate the process-wide content cache.
        #[cfg(any(windows, target_os = "macos"))]
        {
            let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
            let mut dir_key = Vec::new();
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStrExt;
                let mut wide: Vec<u16> = canon.as_os_str().encode_wide().collect();
                if wide.last() != Some(&(b'\\' as u16)) {
                    wide.push(b'\\' as u16);
                }
                encode_wide_le(&wide, &mut dir_key);
            }
            #[cfg(target_os = "macos")]
            encode_unix_dir_key(&canon, &mut dir_key);

            let encode_name = |name: &str| -> Vec<u8> {
                #[cfg(windows)]
                {
                    use std::os::windows::ffi::OsStrExt;
                    let wide: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().collect();
                    let mut out = Vec::new();
                    encode_wide_le(&wide, &mut out);
                    out
                }
                #[cfg(target_os = "macos")]
                {
                    name.as_bytes().to_vec()
                }
            };

            let slab = global_dir_content_cache().get(&dir_key).unwrap();
            let bin_meta = slab.find_by_name(&encode_name("bin.dat")).unwrap();
            assert!(bin_meta.is_binary);
            assert_eq!(bin_meta.data_len, 0);
            let u16_meta = slab.find_by_name(&encode_name("utf16.txt")).unwrap();
            assert!(!u16_meta.is_binary);
            assert_eq!(u16_meta.data_len as usize, utf16.len());
            assert!(slab.find_by_name(&encode_name("large.rs")).is_none());
        }

        // 3. Dirty open editor buffer overrides disk without poisoning the cached disk bytes.
        let dirty = vec![OpenEditorBuffer {
            uri: "file:///alpha.rs".to_string(),
            title: "alpha.rs".to_string(),
            path: Some(alpha_path.clone()),
            content: "dirty_only_token\n".to_string(),
            is_dirty: true,
        }];
        let r_dirty =
            try_search_text_with_open_buffers(&folders, &q_fast("dirty_only_token"), &dirty, None)
                .unwrap();
        assert_eq!(r_dirty.total_matches, 1);
        assert_eq!(
            try_search_text(&folders, &q_fast("dirty_only_token")).unwrap().total_matches,
            0
        );
        assert_eq!(try_search_text(&folders, &q_fast("AlphaWord")).unwrap().total_matches, 1);

        // 4. Settled same-size overwrite invalidates cache immediately and re-caches once settled.
        std::thread::sleep(SETTLE_SLEEP);
        fs::write(&racy_path, "token_cccc\n").unwrap();
        assert_eq!(try_search_text(&folders, &q_fast("token_bbbb")).unwrap().total_matches, 0);
        assert_eq!(try_search_text(&folders, &q_fast("token_cccc")).unwrap().total_matches, 1);
        std::thread::sleep(SETTLE_SLEEP);
        assert_eq!(try_search_text(&folders, &q_fast("token_cccc")).unwrap().total_matches, 1);

        // 5. Create, modify (different size), delete, and edit > 64 KiB file.
        let added_path = root.join("added.rs");
        fs::write(&added_path, "brand_new_symbol\n").unwrap();
        fs::write(&beta_path, "beta_resized_longer_symbol_99999\n").unwrap();
        fs::remove_file(&alpha_path).unwrap();
        let mut large_v2 = "x".repeat(SMALL_FILE_BUF_LEN + 128);
        large_v2.push_str("\nlarge_v2\n");
        fs::write(&large_path, &large_v2).unwrap();

        assert_eq!(try_search_text(&folders, &q_fast("brand_new_symbol")).unwrap().total_matches, 1);
        assert_eq!(try_search_text(&folders, &q_fast("beta_only_marker")).unwrap().total_matches, 0);
        assert_eq!(try_search_text(&folders, &q_fast("beta_resized_longer")).unwrap().total_matches, 1);
        assert_eq!(try_search_text(&folders, &q_fast("AlphaWord")).unwrap().total_matches, 0);
        assert_eq!(try_search_text(&folders, &q_fast("large_v1")).unwrap().total_matches, 0);
        assert_eq!(try_search_text(&folders, &q_fast("large_v2")).unwrap().total_matches, 1);

        // 6. Same-size atomic rename with identical mtime must invalidate via FileId / ChangeTime.
        let rename_dst = root.join("rename_target.rs");
        let rename_src = root.join("rename_source.rs");
        fs::write(&rename_dst, "rename_old_val\n").unwrap();
        fs::write(&rename_src, "rename_new_val\n").unwrap();
        let shared_mtime = fs::metadata(&rename_dst).unwrap().modified().unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&rename_src)
            .unwrap()
            .set_modified(shared_mtime)
            .unwrap();
        std::thread::sleep(SETTLE_SLEEP);
        assert_eq!(
            try_search_text(&folders, &q_fast("rename_old_val")).unwrap().total_matches,
            1
        );
        fs::rename(&rename_src, &rename_dst).unwrap();
        assert_eq!(
            try_search_text(&folders, &q_fast("rename_old_val")).unwrap().total_matches,
            0
        );
        assert_eq!(
            try_search_text(&folders, &q_fast("rename_new_val")).unwrap().total_matches,
            1
        );
        std::thread::sleep(SETTLE_SLEEP);
        assert_eq!(
            try_search_text(&folders, &q_fast("rename_old_val")).unwrap().total_matches,
            0
        );
        assert_eq!(
            try_search_text(&folders, &q_fast("rename_new_val")).unwrap().total_matches,
            1
        );

        // 7. Same-size in-place overwrite that restores original mtime must invalidate via ChangeTime.
        let mtime_path = root.join("preserved_mtime.rs");
        fs::write(&mtime_path, "mtime_before_x\n").unwrap();
        let orig_mtime = fs::metadata(&mtime_path).unwrap().modified().unwrap();
        std::thread::sleep(SETTLE_SLEEP);
        assert_eq!(
            try_search_text(&folders, &q_fast("mtime_before_x")).unwrap().total_matches,
            1
        );
        fs::write(&mtime_path, "mtime_after__y\n").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&mtime_path)
            .unwrap()
            .set_modified(orig_mtime)
            .unwrap();
        assert_eq!(
            try_search_text(&folders, &q_fast("mtime_before_x")).unwrap().total_matches,
            0
        );
        assert_eq!(
            try_search_text(&folders, &q_fast("mtime_after__y")).unwrap().total_matches,
            1
        );
        std::thread::sleep(SETTLE_SLEEP);
        assert_eq!(
            try_search_text(&folders, &q_fast("mtime_before_x")).unwrap().total_matches,
            0
        );
        assert_eq!(
            try_search_text(&folders, &q_fast("mtime_after__y")).unwrap().total_matches,
            1
        );

        // 8. Alternating `include_hidden` never leaks hidden files and preserves the cached slab.
        let hidden_path = root.join(".hidden_cache_probe");
        fs::write(&hidden_path, "secret_hidden_needle\n").unwrap();
        std::thread::sleep(SETTLE_SLEEP);
        let q_hidden = SearchQuery {
            query: "secret_hidden_needle".to_string(),
            use_gitignore: false,
            include_hidden: true,
            ..Default::default()
        };
        assert_eq!(try_search_text(&folders, &q_hidden).unwrap().total_matches, 1);
        #[cfg(any(windows, target_os = "macos"))]
        let slab_with_hidden = {
            let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
            let mut key = Vec::new();
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStrExt;
                let mut wide: Vec<u16> = canon.as_os_str().encode_wide().collect();
                if wide.last() != Some(&(b'\\' as u16)) {
                    wide.push(b'\\' as u16);
                }
                encode_wide_le(&wide, &mut key);
            }
            #[cfg(target_os = "macos")]
            encode_unix_dir_key(&canon, &mut key);
            (key.clone(), global_dir_content_cache().get(&key).unwrap())
        };
        assert_eq!(
            try_search_text(&folders, &q_fast("secret_hidden_needle"))
                .unwrap()
                .total_matches,
            0
        );
        #[cfg(any(windows, target_os = "macos"))]
        let hidden_dir_key = {
            let (key, prev_slab) = slab_with_hidden;
            let after_slab = global_dir_content_cache().get(&key).unwrap();
            assert!(Arc::ptr_eq(&prev_slab, &after_slab));
            key
        };
        assert_eq!(try_search_text(&folders, &q_hidden).unwrap().total_matches, 1);

        // 9. Explicit cache clear evicts this directory's slab without breaking subsequent searches.
        clear_content_cache();
        #[cfg(any(windows, target_os = "macos"))]
        assert!(global_dir_content_cache().get(&hidden_dir_key).is_none());
        assert_eq!(try_search_text(&folders, &q_hidden).unwrap().total_matches, 1);
    }
}

#[cfg(test)]
mod encoding_tests {
    use super::*;

    fn folder(dir: &Path) -> Vec<WorkspaceFolder> {
        vec![WorkspaceFolder::new(dir.to_path_buf(), None, 0)]
    }

    fn literal(query: &str) -> SearchQuery {
        SearchQuery {
            query: query.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn finds_words_in_windows_1252_files() {
        let tmp = tempfile::tempdir().unwrap();
        // "café needle\nnaïve\n" in Windows-1252: not valid UTF-8.
        fs::write(tmp.path().join("legacy.txt"), b"caf\xe9 needle\nna\xefve\n").unwrap();
        fs::write(tmp.path().join("plain.txt"), "nothing here\n").unwrap();

        let ascii = search_text(&folder(tmp.path()), &literal("needle"));
        assert_eq!(ascii.total_matches, 1);
        assert_eq!(ascii.file_results[0].matches[0].line_content, "café needle");

        let accented = search_text(&folder(tmp.path()), &literal("naïve"));
        assert_eq!(accented.total_matches, 1);
        assert_eq!(accented.file_results[0].matches[0].line_number, 2);
    }

    #[test]
    fn large_windows_1252_files_are_searched_too() {
        let tmp = tempfile::tempdir().unwrap();
        let mut data = Vec::new();
        for _ in 0..20_000 {
            data.extend_from_slice(b"filler line caf\xe9\n");
        }
        data.extend_from_slice(b"the needle r\xe9sum\xe9\n");
        fs::write(tmp.path().join("big.txt"), &data).unwrap();

        let res = search_text(&folder(tmp.path()), &literal("needle résumé"));
        assert_eq!(res.total_matches, 1);
        assert_eq!(res.file_results[0].matches[0].line_number, 20_001);
    }

    #[test]
    fn replace_in_files_keeps_the_original_encoding() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("legacy.txt");
        fs::write(&path, b"caf\xe9 old\n").unwrap();

        let res = replace_in_workspace(&folder(tmp.path()), &literal("old"), "naïve").unwrap();
        assert_eq!(res.files_modified, 1);
        assert!(res.skipped_files.is_empty());
        assert_eq!(fs::read(&path).unwrap(), b"caf\xe9 na\xefve\n");
    }

    #[test]
    fn replace_in_files_skips_files_that_cannot_store_the_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("legacy.txt");
        let utf8 = tmp.path().join("utf8.txt");
        fs::write(&legacy, b"caf\xe9 old\n").unwrap();
        fs::write(&utf8, "old\n").unwrap();

        // U+4E2D can't be stored in Windows-1252: never write `&#20013;` into the file.
        let res = replace_in_workspace(&folder(tmp.path()), &literal("old"), "中").unwrap();
        assert_eq!(res.files_modified, 1);
        assert_eq!(fs::read(&legacy).unwrap(), b"caf\xe9 old\n");
        assert_eq!(fs::read_to_string(&utf8).unwrap(), "中\n");
        assert_eq!(res.skipped_files.len(), 1);
        assert_eq!(res.skipped_files[0].0, legacy);
        assert!(res.skipped_files[0].1.contains("legacy.txt"));

        let single = replace_in_file(&legacy, &literal("old"), "中", false);
        assert!(single.is_err());
        assert_eq!(fs::read(&legacy).unwrap(), b"caf\xe9 old\n");
    }

    #[test]
    fn exact_encoding_rejects_lossy_output() {
        assert_eq!(
            encode_text_exactly("café", TextEncoding::Windows1252).as_deref(),
            Some(&b"caf\xe9"[..])
        );
        assert!(encode_text_exactly("中", TextEncoding::Windows1252).is_none());
        assert!(encode_text_exactly("€", TextEncoding::Iso8859_1).is_none());
    }
}
