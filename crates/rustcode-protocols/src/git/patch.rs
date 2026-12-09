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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineDiffHunk {
    orig_start: usize,
    orig_end: usize,
    mod_start: usize,
    mod_end: usize,
}

fn find_middle_snake(
    a: &[&str],
    a_start: usize,
    a_end: usize,
    b: &[&str],
    b_start: usize,
    b_end: usize,
) -> (usize, usize, usize, usize) {
    let n = (a_end - a_start) as isize;
    let m = (b_end - b_start) as isize;
    let delta = n - m;
    let is_odd = (delta & 1) != 0;
    let max_d = (n + m + 1) / 2;
    let offset = max_d + 1;
    let size = (2 * max_d + 3) as usize;
    let mut vf = vec![0isize; size];
    let mut vb = vec![0isize; size];

    for d in 0..=max_d {
        let mut k = -d;
        while k <= d {
            let k_idx = (offset + k) as usize;
            let mut x = if k == -d || (k != d && vf[k_idx - 1] < vf[k_idx + 1]) {
                vf[k_idx + 1]
            } else {
                vf[k_idx - 1] + 1
            };
            let mut y = x - k;
            let start_x = x;
            let start_y = y;
            while x < n && y < m && a[a_start + x as usize] == b[b_start + y as usize] {
                x += 1;
                y += 1;
            }
            vf[k_idx] = x;
            if is_odd {
                let rev_k = delta - k;
                if rev_k > -d && rev_k < d {
                    let rev_x = n - vb[(offset + rev_k) as usize];
                    if x >= rev_x {
                        return (
                            a_start + start_x as usize,
                            b_start + start_y as usize,
                            a_start + x as usize,
                            b_start + y as usize,
                        );
                    }
                }
            }
            k += 2;
        }

        let mut k = -d;
        while k <= d {
            let k_idx = (offset + k) as usize;
            let mut rx = if k == -d || (k != d && vb[k_idx - 1] < vb[k_idx + 1]) {
                vb[k_idx + 1]
            } else {
                vb[k_idx - 1] + 1
            };
            let mut ry = rx - k;
            let end_rx = rx;
            let end_ry = ry;
            while rx < n && ry < m && a[a_end - 1 - rx as usize] == b[b_end - 1 - ry as usize] {
                rx += 1;
                ry += 1;
            }
            vb[k_idx] = rx;
            if !is_odd {
                let fwd_k = delta - k;
                if (-d..=d).contains(&fwd_k) {
                    let fwd_x = vf[(offset + fwd_k) as usize];
                    if fwd_x >= n - rx {
                        return (
                            a_start + (n - rx) as usize,
                            b_start + (m - ry) as usize,
                            a_start + (n - end_rx) as usize,
                            b_start + (m - end_ry) as usize,
                        );
                    }
                }
            }
            k += 2;
        }
    }

    (a_start, b_start, a_start, b_start)
}

fn myers_linear_rec(
    a: &[&str],
    mut a_start: usize,
    mut a_end: usize,
    b: &[&str],
    mut b_start: usize,
    mut b_end: usize,
    out: &mut Vec<LineDiffHunk>,
) {
    while a_start < a_end && b_start < b_end && a[a_start] == b[b_start] {
        a_start += 1;
        b_start += 1;
    }
    while a_start < a_end && b_start < b_end && a[a_end - 1] == b[b_end - 1] {
        a_end -= 1;
        b_end -= 1;
    }
    if a_start == a_end && b_start == b_end {
        return;
    }
    if a_start == a_end || b_start == b_end {
        out.push(LineDiffHunk {
            orig_start: a_start,
            orig_end: a_end,
            mod_start: b_start,
            mod_end: b_end,
        });
        return;
    }

    let (sx, sy, ux, uy) = find_middle_snake(a, a_start, a_end, b, b_start, b_end);
    if (sx == a_start && sy == b_start && ux == a_start && uy == b_start)
        || (sx == a_end && sy == b_end && ux == a_end && uy == b_end)
    {
        out.push(LineDiffHunk {
            orig_start: a_start,
            orig_end: a_end,
            mod_start: b_start,
            mod_end: b_end,
        });
        return;
    }

    myers_linear_rec(a, a_start, sx, b, b_start, sy, out);
    myers_linear_rec(a, ux, a_end, b, uy, b_end, out);
}

fn myers_line_hunks(orig: &[&str], modified: &[&str]) -> Vec<LineDiffHunk> {
    let mut raw = Vec::new();
    myers_linear_rec(orig, 0, orig.len(), modified, 0, modified.len(), &mut raw);
    let mut merged: Vec<LineDiffHunk> = Vec::with_capacity(raw.len());
    for h in raw {
        if let Some(last) = merged.last_mut() {
            if h.orig_start <= last.orig_end && h.mod_start <= last.mod_end {
                last.orig_end = last.orig_end.max(h.orig_end);
                last.mod_end = last.mod_end.max(h.mod_end);
                continue;
            }
        }
        merged.push(h);
    }
    merged
}

fn split_lines_for_staging(text: &str) -> (Vec<&str>, bool) {
    if text.is_empty() {
        return (Vec::new(), false);
    }
    let trailing_nl = text.ends_with('\n');
    let body = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let lines: Vec<&str> = body
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    (lines, trailing_nl)
}

/// Apply only the changes between `original` (e.g. Git index `:0:<path>`) and `modified`
/// (in-memory editor buffer) that intersect `selected_ranges` (1-based inclusive `(start, end)`
/// line ranges in `modified`).
///
/// Matches VS Code's `intersectDiffWithRange` and `applyLineChanges` (`extensions/git/src/staging.ts`):
/// - Pure insertions stage only the selected inserted lines (supporting line-level staging).
/// - Equal-length modifications (`orig_len == mod_len`) map intersected lines 1-to-1, staging
///   only the selected modified lines while leaving unselected lines in the block original.
/// - Unequal-length modifications (`orig_len != mod_len`) replace the whole original range
///   with only the intersected modified lines (leaving the original range untouched when no
///   selected range intersects the hunk).
/// - Pure deletions stage the deletion when any selected range touches an adjacent line
///   (`start - 1 <= anchor <= end`, where `anchor == 0` for top-of-file deletions).
/// - Preserves line ending style (CRLF vs LF) and trailing newline semantics.
///
/// Returns `None` when `selected_ranges` does not intersect any change.
pub fn apply_selected_line_changes(
    original: &str,
    modified: &str,
    selected_ranges: &[(usize, usize)],
) -> Option<String> {
    if selected_ranges.is_empty() {
        return None;
    }
    let (orig_lines, orig_trailing_nl) = split_lines_for_staging(original);
    let (mod_lines, mod_trailing_nl) = split_lines_for_staging(modified);

    let is_line_selected = |line_1based: usize| -> bool {
        selected_ranges
            .iter()
            .any(|&(s, e)| (s..=e).contains(&line_1based))
    };

    let hunks = myers_line_hunks(&orig_lines, &mod_lines);

    let mut out_lines: Vec<&str> = Vec::with_capacity(orig_lines.len().max(mod_lines.len()));
    let mut orig_pos = 0usize;
    let mut applied_any = false;
    let mut touched_eof = false;

    for h in &hunks {
        if orig_pos < h.orig_start {
            out_lines.extend_from_slice(&orig_lines[orig_pos..h.orig_start]);
        }
        let orig_len = h.orig_end - h.orig_start;
        let mod_len = h.mod_end - h.mod_start;

        match (orig_len > 0, mod_len > 0) {
            (false, true) => {
                // Pure insertion: stage only the selected lines within the inserted hunk.
                let mut any_inserted = false;
                for (offset, &line) in mod_lines[h.mod_start..h.mod_end].iter().enumerate() {
                    let mod_idx = h.mod_start + offset;
                    if is_line_selected(mod_idx + 1) {
                        out_lines.push(line);
                        any_inserted = true;
                        if mod_idx + 1 == mod_lines.len() {
                            touched_eof = true;
                        }
                    }
                }
                if any_inserted {
                    applied_any = true;
                }
            }
            (true, false) => {
                // Pure deletion: anchor is `h.mod_start` (0 for top-of-file deletion).
                let anchor = h.mod_start;
                let intersects = selected_ranges
                    .iter()
                    .any(|&(s, e)| (s.saturating_sub(1)..=e).contains(&anchor));
                if intersects {
                    applied_any = true;
                    if h.orig_end == orig_lines.len() {
                        touched_eof = true;
                    }
                } else {
                    out_lines.extend_from_slice(&orig_lines[h.orig_start..h.orig_end]);
                }
            }
            (true, true) => {
                if orig_len == mod_len {
                    // Equal-length modification heuristic (VS Code `intersectDiffWithRange`):
                    // map intersected modified lines 1-to-1 to their original counterparts so
                    // only selected lines are staged.
                    for (offset, (&orig_line, &mod_line)) in orig_lines[h.orig_start..h.orig_end]
                        .iter()
                        .zip(&mod_lines[h.mod_start..h.mod_end])
                        .enumerate()
                    {
                        let mod_line_1based = h.mod_start + offset + 1;
                        if is_line_selected(mod_line_1based) {
                            out_lines.push(mod_line);
                            if orig_line != mod_line {
                                applied_any = true;
                            }
                            if mod_line_1based == mod_lines.len() {
                                touched_eof = true;
                            }
                        } else {
                            out_lines.push(orig_line);
                        }
                    }
                } else {
                    // Unequal-length modification (VS Code `intersectDiffWithRange` +
                    // `applyLineChanges`): keep the whole original range and replace it with
                    // only the intersected modified lines.
                    let mut selected_mod: Vec<&str> = Vec::new();
                    let mut selected_eof = false;
                    for (offset, &mod_line) in mod_lines[h.mod_start..h.mod_end].iter().enumerate()
                    {
                        let mod_line_1based = h.mod_start + offset + 1;
                        if is_line_selected(mod_line_1based) {
                            selected_mod.push(mod_line);
                            if mod_line_1based == mod_lines.len() {
                                selected_eof = true;
                            }
                        }
                    }
                    let orig_slice = &orig_lines[h.orig_start..h.orig_end];
                    if selected_mod.is_empty() {
                        out_lines.extend_from_slice(orig_slice);
                    } else {
                        if selected_mod.as_slice() != orig_slice {
                            applied_any = true;
                        }
                        if selected_eof {
                            touched_eof = true;
                        }
                        out_lines.extend_from_slice(&selected_mod);
                    }
                }
            }
            (false, false) => {}
        }
        orig_pos = h.orig_end;
    }

    if orig_pos < orig_lines.len() {
        out_lines.extend_from_slice(&orig_lines[orig_pos..]);
    }

    // Handle trailing-newline-only changes when the final line of `modified` is selected.
    if orig_trailing_nl != mod_trailing_nl {
        let last_mod_line = mod_lines.len().max(1);
        if is_line_selected(last_mod_line) {
            touched_eof = true;
            applied_any = true;
        }
    }

    if !applied_any {
        return None;
    }

    if out_lines.is_empty() {
        return Some(String::new());
    }

    let eol = if original.contains("\r\n") {
        "\r\n"
    } else if original.contains('\n') {
        "\n"
    } else if modified.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let out_trailing_nl = if touched_eof {
        mod_trailing_nl
    } else if original.is_empty() {
        true
    } else {
        orig_trailing_nl
    };

    let mut out = out_lines.join(eol);
    if out_trailing_nl {
        out.push_str(eol);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_selected_line_changes_handles_insert_modify_delete_crlf_and_eof() {
        // Pure insertion: stage only line 2 out of a 2-line insertion (lines 2..3).
        let base = "a\nb\nc\n";
        let modified = "a\nNEW_ONE\nNEW_TWO\nb\nc\n";
        assert_eq!(
            apply_selected_line_changes(base, modified, &[(2, 2)]).as_deref(),
            Some("a\nNEW_ONE\nb\nc\n")
        );
        assert_eq!(
            apply_selected_line_changes(base, modified, &[(1, 1)]),
            None
        );

        // Two modified hunks: selecting only hunk 2 leaves hunk 1 untouched.
        let orig_m = "one\ntwo\nthree\nfour\nfive\n";
        let mod_m = "ONE\ntwo\nthree\nFOUR\nfive\n";
        assert_eq!(
            apply_selected_line_changes(orig_m, mod_m, &[(3, 3)]),
            None
        );
        assert_eq!(
            apply_selected_line_changes(orig_m, mod_m, &[(4, 4)]).as_deref(),
            Some("one\ntwo\nthree\nFOUR\nfive\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_m, mod_m, &[(1, 5)]).as_deref(),
            Some(mod_m)
        );

        // Pure deletions: mid-file, top-of-file, and full-file deletions.
        assert_eq!(
            apply_selected_line_changes("a\ndel\nb\n", "a\nb\n", &[(1, 1)]).as_deref(),
            Some("a\nb\n")
        );
        assert_eq!(
            apply_selected_line_changes("a\ndel\nb\n", "a\nb\n", &[(2, 2)]).as_deref(),
            Some("a\nb\n")
        );
        assert_eq!(
            apply_selected_line_changes("top\nbody\n", "body\n", &[(1, 1)]).as_deref(),
            Some("body\n")
        );
        assert_eq!(
            apply_selected_line_changes("only\n", "", &[(1, 1)]).as_deref(),
            Some("")
        );

        // CRLF index preserved when editing in CRLF; LF index preserved when editor has CRLF.
        assert_eq!(
            apply_selected_line_changes(
                "one\r\ntwo\r\nthree\r\n",
                "one\r\nTWO\r\nthree\r\n",
                &[(2, 2)],
            )
            .as_deref(),
            Some("one\r\nTWO\r\nthree\r\n")
        );
        assert_eq!(
            apply_selected_line_changes("one\ntwo\n", "one\r\ntwo\r\n", &[(1, 2)]),
            None
        );
        assert_eq!(
            apply_selected_line_changes("one\ntwo\n", "one\r\nTWO\r\n", &[(2, 2)]).as_deref(),
            Some("one\nTWO\n")
        );

        // Trailing newline changes apply only when the final line is selected.
        assert_eq!(
            apply_selected_line_changes("a\nb", "a\nb\n", &[(1, 1)]),
            None
        );
        assert_eq!(
            apply_selected_line_changes("a\nb", "a\nb\n", &[(2, 2)]).as_deref(),
            Some("a\nb\n")
        );
        assert_eq!(
            apply_selected_line_changes("a\nb\n", "a\nb", &[(2, 2)]).as_deref(),
            Some("a\nb")
        );

        // Untracked / empty original stages selected lines cleanly.
        assert_eq!(
            apply_selected_line_changes("", "first\nsecond\n", &[(1, 1)]).as_deref(),
            Some("first\n")
        );
        assert_eq!(
            apply_selected_line_changes("", "single_no_nl", &[(1, 1)]).as_deref(),
            Some("single_no_nl")
        );
    }

    #[test]
    fn apply_selected_line_changes_stages_only_intersected_lines_on_equal_length_modified_blocks() {
        // 3 consecutive lines modified; cursor on middle line only stages just the middle line.
        let original = "line1\nline2\nline3\n";
        let modified = "LINE1\nLINE2\nLINE3\n";
        assert_eq!(
            apply_selected_line_changes(original, modified, &[(2, 2)]).as_deref(),
            Some("line1\nLINE2\nline3\n")
        );

        // Surrounded by unchanged context lines: sequential line-by-line staging works cleanly.
        let orig_ctx = "hdr\na\nb\nc\nftr\n";
        let mod_ctx = "hdr\nA\nB\nC\nftr\n";
        let step1 = apply_selected_line_changes(orig_ctx, mod_ctx, &[(3, 3)]).unwrap();
        assert_eq!(step1, "hdr\na\nB\nc\nftr\n");
        // Staging an already-staged line returns None.
        assert_eq!(apply_selected_line_changes(&step1, mod_ctx, &[(3, 3)]), None);
        // Staging line 2 on top of the updated staged content leaves line 4 original.
        let step2 = apply_selected_line_changes(&step1, mod_ctx, &[(2, 2)]).unwrap();
        assert_eq!(step2, "hdr\nA\nB\nc\nftr\n");

        // Multi-cursor / disjoint selections inside the same equal-length modified block.
        assert_eq!(
            apply_selected_line_changes(original, modified, &[(1, 1), (3, 3)]).as_deref(),
            Some("LINE1\nline2\nLINE3\n")
        );
        // Unsorted and overlapping selections do not duplicate or corrupt line offsets.
        assert_eq!(
            apply_selected_line_changes(original, modified, &[(3, 3), (1, 1)]).as_deref(),
            Some("LINE1\nline2\nLINE3\n")
        );
        assert_eq!(
            apply_selected_line_changes(original, modified, &[(1, 2), (2, 3)]).as_deref(),
            Some("LINE1\nLINE2\nLINE3\n")
        );

        // Selection spanning unchanged line into part of an equal-length modified block.
        assert_eq!(
            apply_selected_line_changes(orig_ctx, mod_ctx, &[(1, 2)]).as_deref(),
            Some("hdr\nA\nb\nc\nftr\n")
        );

        // Unequal-length modifications replace the whole original range with only the
        // intersected modified lines.
        assert_eq!(
            apply_selected_line_changes("a\nb\nc\n", "a\nB1\nB2\nc\n", &[(2, 2)]).as_deref(),
            Some("a\nB1\nc\n")
        );
        assert_eq!(
            apply_selected_line_changes("a\nb\nc\n", "a\nB1\nB2\nc\n", &[(3, 3)]).as_deref(),
            Some("a\nB2\nc\n")
        );
        assert_eq!(
            apply_selected_line_changes("a\nb\nc\n", "a\nB1\nB2\nc\n", &[(2, 3)]).as_deref(),
            Some("a\nB1\nB2\nc\n")
        );
        assert_eq!(
            apply_selected_line_changes("a\nb\nc\n", "a\nB1\nB2\nc\n", &[(1, 1)]),
            None
        );
        assert_eq!(
            apply_selected_line_changes("a\nb1\nb2\nc\n", "a\nB\nc\n", &[(2, 2)]).as_deref(),
            Some("a\nB\nc\n")
        );

        // CRLF and trailing newline semantics on equal-length modified blocks at EOF.
        assert_eq!(
            apply_selected_line_changes(
                "one\r\ntwo\r\nthree",
                "ONE\r\nTWO\r\nTHREE\r\n",
                &[(2, 2)],
            )
            .as_deref(),
            Some("one\r\nTWO\r\nthree")
        );
        assert_eq!(
            apply_selected_line_changes(
                "one\r\ntwo\r\nthree",
                "ONE\r\nTWO\r\nTHREE\r\n",
                &[(3, 3)],
            )
            .as_deref(),
            Some("one\r\ntwo\r\nTHREE\r\n")
        );
    }

    #[test]
    fn apply_selected_line_changes_replaces_original_block_with_intersected_lines_on_unequal_length_modified_blocks() {
        // Exact VS Code parity: replace 2 lines with 3 new lines; cursor on new line 2 stages
        // the 2 old lines replaced by new line 2 only.
        assert_eq!(
            apply_selected_line_changes("old1\nold2\n", "new1\nnew2\nnew3\n", &[(2, 2)]).as_deref(),
            Some("new2\n")
        );

        // Surrounded by context lines: single cursor, partial ranges, context-spanning ranges,
        // non-intersecting cursor, and sequential staging.
        let orig_grow = "hdr\nold1\nold2\nftr\n";
        let mod_grow = "hdr\nnew1\nnew2\nnew3\nftr\n";
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(1, 1)]),
            None
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(5, 5)]),
            None
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(2, 2)]).as_deref(),
            Some("hdr\nnew1\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(3, 3)]).as_deref(),
            Some("hdr\nnew2\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(4, 4)]).as_deref(),
            Some("hdr\nnew3\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(2, 3)]).as_deref(),
            Some("hdr\nnew1\nnew2\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(3, 4)]).as_deref(),
            Some("hdr\nnew2\nnew3\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(2, 4)]).as_deref(),
            Some(mod_grow)
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(1, 2)]).as_deref(),
            Some("hdr\nnew1\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(4, 5)]).as_deref(),
            Some("hdr\nnew3\nftr\n")
        );

        // Sequential staging: after staging `new2`, re-staging `new2` is a no-op and staging
        // `new1` then `new3` inserts them around `new2`.
        let step1 = apply_selected_line_changes(orig_grow, mod_grow, &[(3, 3)]).unwrap();
        assert_eq!(step1, "hdr\nnew2\nftr\n");
        assert_eq!(apply_selected_line_changes(&step1, mod_grow, &[(3, 3)]), None);
        let step2 = apply_selected_line_changes(&step1, mod_grow, &[(2, 2)]).unwrap();
        assert_eq!(step2, "hdr\nnew1\nnew2\nftr\n");
        let step3 = apply_selected_line_changes(&step2, mod_grow, &[(4, 4)]).unwrap();
        assert_eq!(step3, mod_grow);

        // Shrink case: 3 original lines replaced by 2 modified lines.
        let orig_shrink = "hdr\nold1\nold2\nold3\nftr\n";
        let mod_shrink = "hdr\nnew1\nnew2\nftr\n";
        assert_eq!(
            apply_selected_line_changes(orig_shrink, mod_shrink, &[(2, 2)]).as_deref(),
            Some("hdr\nnew1\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_shrink, mod_shrink, &[(3, 3)]).as_deref(),
            Some("hdr\nnew2\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_shrink, mod_shrink, &[(2, 3)]).as_deref(),
            Some(mod_shrink)
        );
        assert_eq!(
            apply_selected_line_changes(orig_shrink, mod_shrink, &[(1, 1)]),
            None
        );

        // Multiple non-adjacent, unsorted, and overlapping selections inside the same
        // unequal-length hunk replace the original block once without duplicating lines.
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(2, 2), (4, 4)]).as_deref(),
            Some("hdr\nnew1\nnew3\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(4, 4), (2, 2)]).as_deref(),
            Some("hdr\nnew1\nnew3\nftr\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_grow, mod_grow, &[(2, 3), (3, 4)]).as_deref(),
            Some(mod_grow)
        );

        // Multiple unequal-length hunks in one file remain independent.
        let orig_two = "a1\na2\nmid\nb1\nb2\n";
        let mod_two = "A1\nA2\nA3\nmid\nB1\nB2\nB3\n";
        assert_eq!(
            apply_selected_line_changes(orig_two, mod_two, &[(6, 6)]).as_deref(),
            Some("a1\na2\nmid\nB2\n")
        );
        assert_eq!(
            apply_selected_line_changes(orig_two, mod_two, &[(2, 2), (6, 6)]).as_deref(),
            Some("A2\nmid\nB2\n")
        );

        // CRLF line endings preserved on unequal-length modified blocks.
        assert_eq!(
            apply_selected_line_changes(
                "hdr\r\nold1\r\nold2\r\nftr\r\n",
                "hdr\r\nnew1\r\nnew2\r\nnew3\r\nftr\r\n",
                &[(3, 3)],
            )
            .as_deref(),
            Some("hdr\r\nnew2\r\nftr\r\n")
        );
        assert_eq!(
            apply_selected_line_changes(
                "hdr\nold1\nold2\nftr\n",
                "hdr\r\nnew1\r\nnew2\r\nnew3\r\nftr\r\n",
                &[(3, 3)],
            )
            .as_deref(),
            Some("hdr\nnew2\nftr\n")
        );

        // Missing trailing newline / EOF semantics on unequal-length modified blocks.
        assert_eq!(
            apply_selected_line_changes("a\nold1\nold2", "a\nnew1\nnew2\nnew3\n", &[(3, 3)])
                .as_deref(),
            Some("a\nnew2")
        );
        assert_eq!(
            apply_selected_line_changes("a\nold1\nold2", "a\nnew1\nnew2\nnew3\n", &[(4, 4)])
                .as_deref(),
            Some("a\nnew3\n")
        );
        assert_eq!(
            apply_selected_line_changes("a\nold1\nold2\n", "a\nnew1\nnew2\nnew3", &[(3, 3)])
                .as_deref(),
            Some("a\nnew2\n")
        );
        assert_eq!(
            apply_selected_line_changes("a\nold1\nold2\n", "a\nnew1\nnew2\nnew3", &[(4, 4)])
                .as_deref(),
            Some("a\nnew3")
        );
        assert_eq!(
            apply_selected_line_changes(
                "a\r\nold1\r\nold2",
                "a\r\nnew1\r\nnew2\r\nnew3\r\n",
                &[(3, 3)],
            )
            .as_deref(),
            Some("a\r\nnew2")
        );
        assert_eq!(
            apply_selected_line_changes(
                "a\r\nold1\r\nold2",
                "a\r\nnew1\r\nnew2\r\nnew3\r\n",
                &[(4, 4)],
            )
            .as_deref(),
            Some("a\r\nnew3\r\n")
        );
    }
}
