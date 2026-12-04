//! Unified diff parser, inline gutter diff extractor, and partial hunk / line-level
//! unified diff patch builder for `git apply --cached --unidiff-zero`.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitDiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiffLine {
    pub kind: GitDiffLineKind,
    /// 1-based line number in the old (left) file, if present.
    pub old_line: Option<usize>,
    /// 1-based line number in the new (right) file, if present.
    pub new_line: Option<usize>,
    /// Raw line text without the leading `+` / `-` / ` ` marker or trailing `\r\n` / `\n`.
    pub content: String,
    /// True if this line originally ended with CRLF (`\r\n`).
    #[serde(default)]
    pub crlf: bool,
    /// True if this line is immediately followed by `\ No newline at end of file`.
    pub no_newline_at_eof: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiffHunk {
    pub index: usize,
    pub header: String,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<GitDiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiffFile {
    pub old_path: String,
    pub new_path: String,
    pub header_lines: Vec<String>,
    pub hunks: Vec<GitDiffHunk>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitGutterChangeKind {
    Added,
    Modified,
    Deleted,
}

/// Structured line-level diff hunk for inline editor gutter indicators and diff peek.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitGutterChange {
    pub kind: GitGutterChangeKind,
    /// 1-based inclusive start line in the working document (for `Deleted`, the anchor line after which deletion occurred; `0` if deleted at top of file).
    pub start_line: usize,
    /// 1-based inclusive end line in the working document.
    pub end_line: usize,
    /// 1-based start line in the original (HEAD / index) document.
    pub old_start_line: usize,
    /// Original lines removed/replaced.
    pub old_lines: Vec<String>,
    /// New lines added/replacing.
    pub new_lines: Vec<String>,
}

/// Parses `git diff` unified diff output into structured [`GitDiffFile`]s and [`GitDiffHunk`]s,
/// preserving per-line CRLF (`\r\n`) endings so patches re-apply cleanly on CRLF-tracked files.
pub fn parse_unified_diff(diff: &str) -> Vec<GitDiffFile> {
    let mut files: Vec<GitDiffFile> = Vec::new();
    let mut current_file: Option<GitDiffFile> = None;
    let mut current_hunk: Option<GitDiffHunk> = None;
    let mut old_ln = 0usize;
    let mut new_ln = 0usize;

    let mut raw_lines: Vec<&str> = diff.split('\n').collect();
    if raw_lines.last() == Some(&"") {
        raw_lines.pop();
    }

    for raw_line in raw_lines {
        let header_line = raw_line.trim_end_matches('\r');

        if header_line.starts_with("diff --git ") {
            if let Some(hunk) = current_hunk.take() {
                if let Some(ref mut f) = current_file {
                    f.hunks.push(hunk);
                }
            }
            if let Some(f) = current_file.take() {
                files.push(f);
            }
            current_file = Some(GitDiffFile {
                old_path: String::new(),
                new_path: String::new(),
                header_lines: vec![header_line.to_string()],
                hunks: Vec::new(),
            });
            continue;
        }

        if let Some(ref mut file) = current_file {
            if current_hunk.is_none() {
                if let Some(rest) = header_line.strip_prefix("--- ") {
                    file.old_path = rest.strip_prefix("a/").unwrap_or(rest).to_string();
                    file.header_lines.push(header_line.to_string());
                    continue;
                }
                if let Some(rest) = header_line.strip_prefix("+++ ") {
                    file.new_path = rest.strip_prefix("b/").unwrap_or(rest).to_string();
                    file.header_lines.push(header_line.to_string());
                    continue;
                }
                if !header_line.starts_with("@@ ") {
                    file.header_lines.push(header_line.to_string());
                    continue;
                }
            }
        } else if header_line.starts_with("--- ") {
            let stripped = header_line.strip_prefix("--- ").unwrap_or("");
            let old_p = stripped.strip_prefix("a/").unwrap_or(stripped).to_string();
            current_file = Some(GitDiffFile {
                old_path: old_p,
                new_path: String::new(),
                header_lines: vec![header_line.to_string()],
                hunks: Vec::new(),
            });
            continue;
        }

        if header_line.starts_with("@@ ") {
            if let Some(hunk) = current_hunk.take() {
                if let Some(ref mut f) = current_file {
                    f.hunks.push(hunk);
                }
            }
            if let Some((os, oc, ns, nc)) = parse_hunk_header(header_line) {
                let hunk_idx = current_file.as_ref().map(|f| f.hunks.len()).unwrap_or(0);
                old_ln = os;
                new_ln = ns;
                current_hunk = Some(GitDiffHunk {
                    index: hunk_idx,
                    header: header_line.to_string(),
                    old_start: os,
                    old_count: oc,
                    new_start: ns,
                    new_count: nc,
                    lines: Vec::new(),
                });
            }
            continue;
        }

        if let Some(ref mut hunk) = current_hunk {
            if header_line == r"\ No newline at end of file" {
                if let Some(last) = hunk.lines.last_mut() {
                    last.no_newline_at_eof = true;
                }
                continue;
            }
            let has_cr = raw_line.ends_with('\r');
            let body = if has_cr {
                &raw_line[..raw_line.len() - 1]
            } else {
                raw_line
            };
            if let Some(content) = body.strip_prefix('+') {
                hunk.lines.push(GitDiffLine {
                    kind: GitDiffLineKind::Added,
                    old_line: None,
                    new_line: Some(new_ln),
                    content: content.to_string(),
                    crlf: has_cr,
                    no_newline_at_eof: false,
                });
                new_ln += 1;
            } else if let Some(content) = body.strip_prefix('-') {
                hunk.lines.push(GitDiffLine {
                    kind: GitDiffLineKind::Removed,
                    old_line: Some(old_ln),
                    new_line: None,
                    content: content.to_string(),
                    crlf: has_cr,
                    no_newline_at_eof: false,
                });
                old_ln += 1;
            } else if let Some(content) = body.strip_prefix(' ') {
                hunk.lines.push(GitDiffLine {
                    kind: GitDiffLineKind::Context,
                    old_line: Some(old_ln),
                    new_line: Some(new_ln),
                    content: content.to_string(),
                    crlf: has_cr,
                    no_newline_at_eof: false,
                });
                old_ln += 1;
                new_ln += 1;
            }
        }
    }

    if let Some(hunk) = current_hunk.take() {
        if let Some(ref mut f) = current_file {
            f.hunks.push(hunk);
        }
    }
    if let Some(f) = current_file.take() {
        files.push(f);
    }

    files
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = line.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let ranges = &rest[..end];
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;

    let (os, oc) = parse_range_spec(old_part)?;
    let (ns, nc) = parse_range_spec(new_part)?;
    Some((os, oc, ns, nc))
}

fn parse_range_spec(spec: &str) -> Option<(usize, usize)> {
    if let Some((s, c)) = spec.split_once(',') {
        Some((s.parse().ok()?, c.parse().ok()?))
    } else {
        Some((spec.parse().ok()?, 1))
    }
}

/// Extracts structured line-level [`GitGutterChange`] blocks from unified diff output
/// for inline editor gutter diff markers and diff peek widgets.
pub fn extract_gutter_changes(diff: &str) -> Vec<GitGutterChange> {
    let files = parse_unified_diff(diff);
    let mut changes = Vec::new();

    for file in files {
        for hunk in file.hunks {
            let mut i = 0;
            let lines = &hunk.lines;
            let mut last_new_line = hunk.new_start.saturating_sub(1);
            let mut last_old_line = hunk.old_start.saturating_sub(1);

            while i < lines.len() {
                if lines[i].kind == GitDiffLineKind::Context {
                    if let Some(nl) = lines[i].new_line {
                        last_new_line = nl;
                    }
                    if let Some(ol) = lines[i].old_line {
                        last_old_line = ol;
                    }
                    i += 1;
                    continue;
                }

                // Collect contiguous run of Removed / Added lines
                let mut removed = Vec::new();
                let mut added = Vec::new();
                let mut old_start: Option<usize> = None;
                let mut new_start: Option<usize> = None;
                let mut new_end: Option<usize> = None;

                while i < lines.len() && lines[i].kind != GitDiffLineKind::Context {
                    match lines[i].kind {
                        GitDiffLineKind::Removed => {
                            if old_start.is_none() {
                                old_start = lines[i].old_line;
                            }
                            if let Some(ol) = lines[i].old_line {
                                last_old_line = ol;
                            }
                            removed.push(lines[i].content.clone());
                        }
                        GitDiffLineKind::Added => {
                            if new_start.is_none() {
                                new_start = lines[i].new_line;
                            }
                            if let Some(nl) = lines[i].new_line {
                                new_end = Some(nl);
                                last_new_line = nl;
                            }
                            added.push(lines[i].content.clone());
                        }
                        GitDiffLineKind::Context => break,
                    }
                    i += 1;
                }

                let (kind, start_line, end_line) = match (!removed.is_empty(), !added.is_empty()) {
                    (false, true) => (
                        GitGutterChangeKind::Added,
                        new_start.unwrap_or(1),
                        new_end.unwrap_or(1),
                    ),
                    (true, true) => (
                        GitGutterChangeKind::Modified,
                        new_start.unwrap_or(1),
                        new_end.unwrap_or(1),
                    ),
                    (true, false) => (
                        GitGutterChangeKind::Deleted,
                        last_new_line,
                        last_new_line,
                    ),
                    (false, false) => continue,
                };

                changes.push(GitGutterChange {
                    kind,
                    start_line,
                    end_line,
                    old_start_line: old_start.unwrap_or(last_old_line.max(1)),
                    old_lines: removed,
                    new_lines: added,
                });
            }
        }
    }

    changes
}

/// Builds a valid unified diff patch containing ONLY the hunk at `hunk_index` of `file`,
/// suitable for piping into `git apply --cached` (or `git apply --cached -R`).
pub fn build_single_hunk_patch(file: &GitDiffFile, hunk_index: usize) -> Option<String> {
    let hunk = file.hunks.get(hunk_index)?;
    let mut patch = String::new();
    append_file_headers(&mut patch, file);
    append_hunk(&mut patch, hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count, &hunk.lines);
    Some(patch)
}

/// Builds a minimal unified diff patch containing ONLY the selected 1-based line numbers
/// across all hunks of `file`.
///
/// - When `reverse_unstage == false` (staging from working tree to index via `git apply --cached --unidiff-zero`):
///   `selected_lines` contains 1-based line numbers in the working tree (matching `Added.new_line`)
///   or removed line numbers (matching `Removed.old_line` / adjacent anchor).
///   Unselected `+` lines are dropped; unselected `-` lines become context lines (` `).
/// - When `reverse_unstage == true` (unstaging from index via `git apply --cached -R --unidiff-zero`):
///   `selected_lines` contains 1-based line numbers in the staged file (matching `Added.new_line`
///   or `Removed.old_line`).
///   Unselected `-` lines are dropped; unselected `+` lines become context lines (` `).
pub fn build_selected_lines_patch(
    file: &GitDiffFile,
    selected_lines: &HashSet<usize>,
    reverse_unstage: bool,
) -> Option<String> {
    if selected_lines.is_empty() {
        return None;
    }

    let mut patch_hunks = String::new();
    let mut cumulative_delta: isize = 0;

    for hunk in &file.hunks {
        let mut out_lines: Vec<GitDiffLine> = Vec::new();
        let mut has_selected_change = false;

        for line in &hunk.lines {
            match line.kind {
                GitDiffLineKind::Context => {
                    out_lines.push(line.clone());
                }
                GitDiffLineKind::Added => {
                    let is_selected = line
                        .new_line
                        .is_some_and(|ln| selected_lines.contains(&ln));
                    if !reverse_unstage {
                        if is_selected {
                            has_selected_change = true;
                            out_lines.push(line.clone());
                        }
                        // Unselected `+` in forward staging: omit completely
                    } else if is_selected {
                        has_selected_change = true;
                        out_lines.push(line.clone());
                    } else {
                        // Unselected `+` in reverse unstaging stays in the index as context
                        let mut ctx = line.clone();
                        ctx.kind = GitDiffLineKind::Context;
                        out_lines.push(ctx);
                    }
                }
                GitDiffLineKind::Removed => {
                    let is_selected = line
                        .old_line
                        .is_some_and(|ln| selected_lines.contains(&ln));
                    if !reverse_unstage {
                        if is_selected {
                            has_selected_change = true;
                            out_lines.push(line.clone());
                        } else {
                            // Unselected `-` in forward staging remains in the index as context
                            let mut ctx = line.clone();
                            ctx.kind = GitDiffLineKind::Context;
                            out_lines.push(ctx);
                        }
                    } else if is_selected {
                        has_selected_change = true;
                        out_lines.push(line.clone());
                    }
                    // Unselected `-` in reverse unstaging: omit completely
                }
            }
        }

        if !has_selected_change {
            continue;
        }

        let old_count = out_lines
            .iter()
            .filter(|l| matches!(l.kind, GitDiffLineKind::Context | GitDiffLineKind::Removed))
            .count();
        let new_count = out_lines
            .iter()
            .filter(|l| matches!(l.kind, GitDiffLineKind::Context | GitDiffLineKind::Added))
            .count();

        let (old_start, new_start) = if !reverse_unstage {
            let os = hunk.old_start;
            let ns = if old_count == 0 {
                // Pure insertion after old line `os`: new lines start at `os + 1 + delta`
                (os as isize + 1 + cumulative_delta).max(1) as usize
            } else if new_count == 0 {
                // Pure deletion starting at old line `os`: anchor is `os - 1 + delta`
                (os as isize - 1 + cumulative_delta).max(0) as usize
            } else {
                (os as isize + cumulative_delta).max(1) as usize
            };
            cumulative_delta += new_count as isize - old_count as isize;
            (os, ns)
        } else {
            // For reverse application (`git apply -R`), git matches the `+` (index) side
            let ns = hunk.new_start;
            let os = if old_count == 0 {
                // Reverse of pure insertion at new line `ns`: old anchor is `ns - 1 - delta`
                (ns as isize - 1 - cumulative_delta).max(0) as usize
            } else if new_count == 0 {
                // Reverse of pure deletion after new line `ns`: old lines start at `ns + 1 - delta`
                (ns as isize + 1 - cumulative_delta).max(1) as usize
            } else {
                (ns as isize - cumulative_delta).max(1) as usize
            };
            cumulative_delta += new_count as isize - old_count as isize;
            (os, ns)
        };

        append_hunk(&mut patch_hunks, old_start, old_count, new_start, new_count, &out_lines);
    }

    if patch_hunks.is_empty() {
        return None;
    }

    let mut full = String::new();
    append_file_headers(&mut full, file);
    full.push_str(&patch_hunks);
    Some(full)
}

fn append_file_headers(out: &mut String, file: &GitDiffFile) {
    let mut has_minus = false;
    let mut has_plus = false;
    for h in &file.header_lines {
        if h.starts_with("--- ") {
            has_minus = true;
        } else if h.starts_with("+++ ") {
            has_plus = true;
        }
        out.push_str(h);
        out.push('\n');
    }
    if !has_minus {
        out.push_str(&format!("--- a/{}\n", file.old_path));
    }
    if !has_plus {
        out.push_str(&format!("+++ b/{}\n", file.new_path));
    }
}

fn append_hunk(
    out: &mut String,
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
    lines: &[GitDiffLine],
) {
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        old_start, old_count, new_start, new_count
    ));
    for line in lines {
        let prefix = match line.kind {
            GitDiffLineKind::Context => ' ',
            GitDiffLineKind::Added => '+',
            GitDiffLineKind::Removed => '-',
        };
        out.push(prefix);
        out.push_str(&line.content);
        if line.crlf {
            out.push('\r');
        }
        out.push('\n');
        if line.no_newline_at_eof {
            out.push_str("\\ No newline at end of file\n");
        }
    }
}
