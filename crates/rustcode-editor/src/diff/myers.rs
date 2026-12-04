//! Linear-space Myers & Patience Diff Algorithm and display models.
//!
//! Backed by the `/rust-anything`-gated linear-space Patience + Myers engine
//! (`diff/engine.rs`, 1195/1195 exact differential pass, `O(N + M)` memory)
//! producing line changes, word-level UTF-16 inline diffs, collapsible hidden
//! unchanged regions, moved-code blocks, and inline/side-by-side display lists.

#![forbid(unsafe_code)]

use super::engine::{
    compute_full_diff, compute_hidden_regions, myers_linear_hunks, split_diff_lines,
    HiddenRegion, LineHunk, LineWordDiff, MovedBlock, WordSpan,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffOpKind {
    Equal,
    Insert,
    Delete,
    Modify,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffChange {
    pub kind: DiffOpKind,
    pub old_line: Option<usize>, // 1-based line number in original
    pub new_line: Option<usize>, // 1-based line number in modified
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffViewMode {
    SideBySide,
    Inline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineDiffRow {
    pub kind: DiffOpKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
    pub prefix: char,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffCell {
    pub line_num: Option<usize>,
    pub text: String,
    pub kind: DiffOpKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideBySideDiffRow {
    pub left: Option<DiffCell>,
    pub right: Option<DiffCell>,
    pub kind: DiffOpKind,
}

/// Computes the raw edit script between two slices of strings using linear-space Myers (`O(N + M)` memory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditOp<T> {
    Keep(T),
    Delete(T),
    Insert(T),
}

/// Computes a shortest edit script between `a` and `b` using linear-space divide-and-conquer Myers.
pub fn myers_diff<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<EditOp<&'a str>> {
    let n = a.len();
    let m = b.len();
    if n == 0 && m == 0 {
        return Vec::new();
    }
    if n == 0 {
        return b.iter().map(|&s| EditOp::Insert(s)).collect();
    }
    if m == 0 {
        return a.iter().map(|&s| EditOp::Delete(s)).collect();
    }

    let hunks = myers_linear_hunks(a, b);
    let mut edits = Vec::with_capacity(n.max(m));
    let mut a_pos = 0usize;
    let mut b_pos = 0usize;

    for h in hunks {
        while a_pos < h.orig_start && b_pos < h.mod_start {
            edits.push(EditOp::Keep(a[a_pos]));
            a_pos += 1;
            b_pos += 1;
        }
        while a_pos < h.orig_end {
            edits.push(EditOp::Delete(a[a_pos]));
            a_pos += 1;
        }
        while b_pos < h.mod_end {
            edits.push(EditOp::Insert(b[b_pos]));
            b_pos += 1;
        }
    }
    while a_pos < n && b_pos < m {
        edits.push(EditOp::Keep(a[a_pos]));
        a_pos += 1;
        b_pos += 1;
    }
    while a_pos < n {
        edits.push(EditOp::Delete(a[a_pos]));
        a_pos += 1;
    }
    while b_pos < m {
        edits.push(EditOp::Insert(b[b_pos]));
        b_pos += 1;
    }
    edits
}

/// Diff model representing the complete diff between original and modified text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffModel {
    pub changes: Vec<DiffChange>,
    pub inline_rows: Vec<InlineDiffRow>,
    pub side_by_side_rows: Vec<SideBySideDiffRow>,
    pub additions: usize,
    pub deletions: usize,
    pub modifications: usize,
    /// Structured 0-based line hunks produced by Patience + linear-space Myers.
    pub hunks: Vec<LineHunk>,
    /// Word-level UTF-16 inline diffs for paired modified lines.
    pub word_diffs: Vec<LineWordDiff>,
    /// Collapsible unchanged regions (default 3 context lines, min 4 hidden lines).
    pub hidden_regions: Vec<HiddenRegion>,
    /// Detected moved code blocks across hunks.
    pub moved_blocks: Vec<MovedBlock>,
}

impl DiffModel {
    pub const DEFAULT_CONTEXT_LINES: usize = 3;
    pub const DEFAULT_MIN_HIDDEN_LINES: usize = 4;

    pub fn compute(original: &str, modified: &str) -> Self {
        Self::compute_with_options(
            original,
            modified,
            Self::DEFAULT_CONTEXT_LINES,
            Self::DEFAULT_MIN_HIDDEN_LINES,
        )
    }

    pub fn compute_with_options(
        original: &str,
        modified: &str,
        context_lines: usize,
        min_hidden_lines: usize,
    ) -> Self {
        let orig_lines = split_diff_lines(original);
        let mod_lines = split_diff_lines(modified);
        let full = compute_full_diff(original, modified, context_lines, min_hidden_lines);

        let mut changes = Vec::new();
        let mut additions = 0usize;
        let mut deletions = 0usize;
        let mut a_pos = 0usize;
        let mut b_pos = 0usize;

        for h in &full.hunks {
            while a_pos < h.orig_start && b_pos < h.mod_start {
                changes.push(DiffChange {
                    kind: DiffOpKind::Equal,
                    old_line: Some(a_pos + 1),
                    new_line: Some(b_pos + 1),
                    text: orig_lines[a_pos].to_string(),
                });
                a_pos += 1;
                b_pos += 1;
            }
            while a_pos < h.orig_end {
                changes.push(DiffChange {
                    kind: DiffOpKind::Delete,
                    old_line: Some(a_pos + 1),
                    new_line: None,
                    text: orig_lines[a_pos].to_string(),
                });
                a_pos += 1;
                deletions += 1;
            }
            while b_pos < h.mod_end {
                changes.push(DiffChange {
                    kind: DiffOpKind::Insert,
                    old_line: None,
                    new_line: Some(b_pos + 1),
                    text: mod_lines[b_pos].to_string(),
                });
                b_pos += 1;
                additions += 1;
            }
        }
        while a_pos < orig_lines.len() && b_pos < mod_lines.len() {
            changes.push(DiffChange {
                kind: DiffOpKind::Equal,
                old_line: Some(a_pos + 1),
                new_line: Some(b_pos + 1),
                text: orig_lines[a_pos].to_string(),
            });
            a_pos += 1;
            b_pos += 1;
        }

        // Build inline display rows
        let mut inline_rows = Vec::with_capacity(changes.len());
        for c in &changes {
            let (prefix, kind) = match c.kind {
                DiffOpKind::Equal => (' ', DiffOpKind::Equal),
                DiffOpKind::Insert => ('+', DiffOpKind::Insert),
                DiffOpKind::Delete => ('-', DiffOpKind::Delete),
                DiffOpKind::Modify => ('~', DiffOpKind::Modify),
            };
            inline_rows.push(InlineDiffRow {
                kind,
                old_line: c.old_line,
                new_line: c.new_line,
                text: c.text.clone(),
                prefix,
            });
        }

        // Build side-by-side display rows with modification pairing
        let mut side_by_side_rows = Vec::new();
        let mut modifications = 0usize;
        let mut i = 0usize;
        while i < changes.len() {
            match changes[i].kind {
                DiffOpKind::Equal => {
                    side_by_side_rows.push(SideBySideDiffRow {
                        left: Some(DiffCell {
                            line_num: changes[i].old_line,
                            text: changes[i].text.clone(),
                            kind: DiffOpKind::Equal,
                        }),
                        right: Some(DiffCell {
                            line_num: changes[i].new_line,
                            text: changes[i].text.clone(),
                            kind: DiffOpKind::Equal,
                        }),
                        kind: DiffOpKind::Equal,
                    });
                    i += 1;
                }
                DiffOpKind::Delete | DiffOpKind::Insert => {
                    let mut del_chunk = Vec::new();
                    let mut ins_chunk = Vec::new();
                    while i < changes.len()
                        && (changes[i].kind == DiffOpKind::Delete
                            || changes[i].kind == DiffOpKind::Insert)
                    {
                        if changes[i].kind == DiffOpKind::Delete {
                            del_chunk.push(&changes[i]);
                        } else {
                            ins_chunk.push(&changes[i]);
                        }
                        i += 1;
                    }

                    let max_chunk = del_chunk.len().max(ins_chunk.len());
                    for j in 0..max_chunk {
                        let left = del_chunk.get(j).map(|d| DiffCell {
                            line_num: d.old_line,
                            text: d.text.clone(),
                            kind: if ins_chunk.get(j).is_some() {
                                DiffOpKind::Modify
                            } else {
                                DiffOpKind::Delete
                            },
                        });
                        let right = ins_chunk.get(j).map(|ins| DiffCell {
                            line_num: ins.new_line,
                            text: ins.text.clone(),
                            kind: if del_chunk.get(j).is_some() {
                                DiffOpKind::Modify
                            } else {
                                DiffOpKind::Insert
                            },
                        });

                        let row_kind = match (left.as_ref(), right.as_ref()) {
                            (Some(_), Some(_)) => {
                                modifications += 1;
                                DiffOpKind::Modify
                            }
                            (Some(_), None) => DiffOpKind::Delete,
                            (None, Some(_)) => DiffOpKind::Insert,
                            (None, None) => DiffOpKind::Equal,
                        };

                        side_by_side_rows.push(SideBySideDiffRow {
                            left,
                            right,
                            kind: row_kind,
                        });
                    }
                }
                DiffOpKind::Modify => {
                    i += 1;
                }
            }
        }

        Self {
            changes,
            inline_rows,
            side_by_side_rows,
            additions,
            deletions,
            modifications,
            hunks: full.hunks,
            word_diffs: full.word_diffs,
            hidden_regions: full.hidden_regions,
            moved_blocks: full.moved_blocks,
        }
    }

    /// Recomputes `hidden_regions` for updated context/threshold settings without re-diffing lines.
    pub fn recompute_hidden_regions(
        &mut self,
        orig_line_count: usize,
        mod_line_count: usize,
        context_lines: usize,
        min_hidden_lines: usize,
    ) {
        self.hidden_regions = compute_hidden_regions(
            orig_line_count,
            mod_line_count,
            &self.hunks,
            context_lines,
            min_hidden_lines,
        );
    }

    /// Returns word-level inline spans for a paired 0-based `(orig_line, mod_line)`.
    pub fn word_spans_for_pair(&self, orig_line: usize, mod_line: usize) -> Option<&[WordSpan]> {
        self.word_diffs
            .iter()
            .find(|w| w.orig_line == orig_line && w.mod_line == mod_line)
            .map(|w| w.spans.as_slice())
    }

    /// Formats a unified diff patch for a single hunk `hunk_idx` (suitable for `git apply --cached`).
    ///
    /// Preserves per-line CRLF (`\r\n`) endings so `git apply --cached` applies cleanly on CRLF
    /// files, derives `new_start` from `pre_start_orig` (no prior-hunk delta in a single-hunk
    /// patch), and returns `None` if the hunk bounds do not fit `original`/`modified`.
    pub fn hunk_unified_patch(
        &self,
        path: &str,
        original: &str,
        modified: &str,
        hunk_idx: usize,
        context: usize,
    ) -> Option<String> {
        let hunk = *self.hunks.get(hunk_idx)?;
        let orig_lines = split_diff_lines_with_crlf(original);
        let mod_lines = split_diff_lines_with_crlf(modified);

        if hunk.orig_start > hunk.orig_end
            || hunk.orig_end > orig_lines.len()
            || hunk.mod_start > hunk.mod_end
            || hunk.mod_end > mod_lines.len()
        {
            return None;
        }

        let pre_start_orig = hunk.orig_start.saturating_sub(context);
        let pre_len = hunk.orig_start - pre_start_orig;
        let post_end_orig = (hunk.orig_end + context).min(orig_lines.len());
        let post_len = post_end_orig - hunk.orig_end;

        let old_count = pre_len + (hunk.orig_end - hunk.orig_start) + post_len;
        let new_count = pre_len + (hunk.mod_end - hunk.mod_start) + post_len;
        let old_start_1 = if old_count == 0 {
            pre_start_orig
        } else {
            pre_start_orig + 1
        };
        let new_start_1 = if new_count == 0 {
            pre_start_orig
        } else {
            pre_start_orig + 1
        };

        let mut patch = String::new();
        patch.push_str(&format!("--- a/{path}\n+++ b/{path}\n"));
        patch.push_str(&format!(
            "@@ -{old_start_1},{old_count} +{new_start_1},{new_count} @@\n"
        ));
        for &(line, has_cr) in &orig_lines[pre_start_orig..hunk.orig_start] {
            patch.push(' ');
            patch.push_str(line);
            patch.push_str(if has_cr { "\r\n" } else { "\n" });
        }
        for &(line, has_cr) in &orig_lines[hunk.orig_start..hunk.orig_end] {
            patch.push('-');
            patch.push_str(line);
            patch.push_str(if has_cr { "\r\n" } else { "\n" });
        }
        for &(line, has_cr) in &mod_lines[hunk.mod_start..hunk.mod_end] {
            patch.push('+');
            patch.push_str(line);
            patch.push_str(if has_cr { "\r\n" } else { "\n" });
        }
        for &(line, has_cr) in &orig_lines[hunk.orig_end..post_end_orig] {
            patch.push(' ');
            patch.push_str(line);
            patch.push_str(if has_cr { "\r\n" } else { "\n" });
        }
        Some(patch)
    }
}

fn split_diff_lines_with_crlf(text: &str) -> Vec<(&str, bool)> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let has_cr = i > start && bytes[i - 1] == b'\r';
            let end = if has_cr { i - 1 } else { i };
            lines.push((&text[start..end], has_cr));
            start = i + 1;
        }
    }
    if start < text.len() {
        let tail = &text[start..];
        let has_cr = tail.ends_with('\r');
        let content = if has_cr {
            &tail[..tail.len() - 1]
        } else {
            tail
        };
        lines.push((content, has_cr));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_myers_diff_empty() {
        let diff = DiffModel::compute("", "");
        assert!(diff.changes.is_empty());
        assert_eq!(diff.additions, 0);
        assert_eq!(diff.deletions, 0);
        assert!(diff.hunks.is_empty());
    }

    #[test]
    fn test_myers_diff_pure_insertions() {
        let diff = DiffModel::compute("", "alpha\nbeta\ngamma");
        assert_eq!(diff.additions, 3);
        assert_eq!(diff.deletions, 0);
        assert_eq!(diff.inline_rows.len(), 3);
        assert_eq!(diff.inline_rows[0].prefix, '+');
        assert_eq!(diff.inline_rows[0].text, "alpha");
        assert_eq!(diff.inline_rows[0].new_line, Some(1));
    }

    #[test]
    fn test_myers_diff_pure_deletions() {
        let diff = DiffModel::compute("line 1\nline 2", "");
        assert_eq!(diff.deletions, 2);
        assert_eq!(diff.additions, 0);
        assert_eq!(diff.inline_rows.len(), 2);
        assert_eq!(diff.inline_rows[0].prefix, '-');
        assert_eq!(diff.inline_rows[0].text, "line 1");
        assert_eq!(diff.inline_rows[0].old_line, Some(1));
    }

    #[test]
    fn test_myers_diff_identical() {
        let diff = DiffModel::compute("hello\nworld", "hello\nworld");
        assert_eq!(diff.additions, 0);
        assert_eq!(diff.deletions, 0);
        assert_eq!(diff.inline_rows.len(), 2);
        assert_eq!(diff.inline_rows[0].prefix, ' ');
        assert_eq!(diff.inline_rows[1].prefix, ' ');
        assert_eq!(diff.side_by_side_rows.len(), 2);
        assert_eq!(diff.side_by_side_rows[0].left.as_ref().unwrap().text, "hello");
        assert_eq!(diff.side_by_side_rows[0].right.as_ref().unwrap().text, "hello");
    }

    #[test]
    fn test_myers_diff_modifications_and_pairing() {
        let old_text = "fn main() {\n    let x = 1;\n    println!(\"{}\", x);\n}";
        let new_text = "fn main() {\n    let x = 42;\n    let y = 100;\n    println!(\"{}\", x + y);\n}";

        let diff = DiffModel::compute(old_text, new_text);
        assert!(diff.additions > 0);
        assert!(diff.deletions > 0);
        assert!(diff.side_by_side_rows.iter().any(|r| r.kind == DiffOpKind::Modify));
        assert!(diff.inline_rows.iter().any(|r| r.prefix == '+'));
        assert!(diff.inline_rows.iter().any(|r| r.prefix == '-'));
        assert!(!diff.word_diffs.is_empty());
    }

    #[test]
    fn test_myers_diff_crlf_and_trailing_newline_handling() {
        let old_text = "line1\r\nline2\r\nline3";
        let new_text = "line1\nline2_modified\nline3\n";

        let diff = DiffModel::compute(old_text, new_text);
        assert_eq!(diff.additions, 1);
        assert_eq!(diff.deletions, 1);
        assert_eq!(diff.modifications, 1);
    }

    #[test]
    fn test_myers_diff_roundtrip_transformation_property() {
        let a = ["Apple", "Banana", "Cherry", "Date", "Elderberry"];
        let b = ["Banana", "Cherry Pie", "Date", "Elderberry", "Fig", "Grape"];

        let edits = myers_diff(&a, &b);
        let mut reconstructed = Vec::new();
        let mut a_idx = 0;

        for op in edits {
            match op {
                EditOp::Keep(t) => {
                    assert_eq!(a[a_idx], t);
                    reconstructed.push(t);
                    a_idx += 1;
                }
                EditOp::Delete(t) => {
                    assert_eq!(a[a_idx], t);
                    a_idx += 1;
                }
                EditOp::Insert(t) => {
                    reconstructed.push(t);
                }
            }
        }
        assert_eq!(a_idx, a.len());
        assert_eq!(reconstructed, b.to_vec());
    }

    #[test]
    fn test_hunk_unified_patch_generation() {
        let orig = "a\nb\nc\nd\ne\n";
        let modi = "a\nb\nC_MOD\nd\ne\n";
        let diff = DiffModel::compute(orig, modi);
        let patch = diff
            .hunk_unified_patch("src/lib.rs", orig, modi, 0, 1)
            .expect("patch");
        assert!(patch.contains("--- a/src/lib.rs"));
        assert!(patch.contains("+++ b/src/lib.rs"));
        assert!(patch.contains("-c\n+C_MOD\n"));
    }

    #[test]
    fn test_hunk_unified_patch_multi_hunk_crlf_and_bounds_safety() {
        // Multi-hunk: hunk 0 inserts 3 lines; hunk 1 modifies line 4 (1-based) in original.
        // Single-hunk patch for hunk 1 is applied directly to `original`, so new_start MUST equal old_start!
        let orig = "l1\nl2\nl3\nl4\nl5\n";
        let modi = "l1\nINS1\nINS2\nINS3\nl2\nl3\nl4_mod\nl5\n";
        let diff = DiffModel::compute(orig, modi);
        assert_eq!(diff.hunks.len(), 2);

        let patch1 = diff
            .hunk_unified_patch("src/main.rs", orig, modi, 1, 1)
            .expect("second hunk patch");
        assert!(
            patch1.contains("@@ -3,3 +3,3 @@\n"),
            "expected @@ -3,3 +3,3 @@, got:\n{patch1}"
        );
        assert!(patch1.contains(" l3\n-l4\n+l4_mod\n l5\n"));

        // CRLF files must keep LF headers and preserve CRLF on all body lines
        let orig_crlf = "a\r\nb\r\nc\r\n";
        let modi_crlf = "a\r\nB_NEW\r\nc\r\n";
        let diff_crlf = DiffModel::compute(orig_crlf, modi_crlf);
        let patch_crlf = diff_crlf
            .hunk_unified_patch("win.txt", orig_crlf, modi_crlf, 0, 1)
            .expect("crlf patch");
        assert!(patch_crlf.starts_with("--- a/win.txt\n+++ b/win.txt\n@@ -1,3 +1,3 @@\n"));
        assert!(patch_crlf.contains(" a\r\n-b\r\n+B_NEW\r\n c\r\n"));

        // Mismatched / shorter buffers must return None instead of panicking or underflowing
        assert!(diff.hunk_unified_patch("src/main.rs", "short\n", modi, 1, 1).is_none());
        assert!(diff.hunk_unified_patch("src/main.rs", orig, "short\n", 1, 1).is_none());
    }
}
