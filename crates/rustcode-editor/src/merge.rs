//! 3-way merge conflict marker parser.
//!
//! Parses standard two-way (`<<<<<<<` / `=======` / `>>>>>>>`) and diff3/zdiff3
//! three-way (`<<<<<<<` / `|||||||` / `=======` / `>>>>>>>`) Git conflict markers,
//! handling CRLF line endings cleanly and reporting nested or malformed markers
//! without panicking.

use serde::{Deserialize, Serialize};

/// Half-open 0-based line range `[start_line, end_line)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictLineRange {
    /// 0-based inclusive start line index.
    pub start_line: usize,
    /// 0-based exclusive end line index.
    pub end_line: usize,
}

impl ConflictLineRange {
    pub fn new(start_line: usize, end_line: usize) -> Self {
        Self {
            start_line,
            end_line: end_line.max(start_line),
        }
    }

    pub fn len(&self) -> usize {
        self.end_line.saturating_sub(self.start_line)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn contains_line(&self, line: usize) -> bool {
        line >= self.start_line && line < self.end_line
    }
}

/// Kind of malformed/nested marker encountered while parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictErrorKind {
    NestedMarker,
    UnexpectedBaseMarker,
    UnexpectedSeparator,
    UnexpectedEndMarker,
    UnclosedConflict,
}

/// Non-fatal parse error recorded when malformed or nested conflict markers are encountered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictParseError {
    pub line: usize,
    pub kind: ConflictErrorKind,
    pub message: String,
}

/// A parsed merge conflict hunk in a document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictRegion {
    /// Zero-based sequential conflict index in the file.
    pub id: usize,
    /// Full marker range `[header_line, end_marker_line + 1)`.
    pub range: ConflictLineRange,
    /// Line index of `<<<<<<<`.
    pub header_line: usize,
    /// Line index of `|||||||` if diff3/zdiff3 base section is present.
    pub base_marker_line: Option<usize>,
    /// Line index of `=======`.
    pub separator_line: usize,
    /// Line index of `>>>>>>>`.
    pub end_marker_line: usize,
    /// Content line range for current ("ours") side.
    pub current_range: ConflictLineRange,
    /// Content line range for base side (when `|||||||` is present).
    pub base_range: Option<ConflictLineRange>,
    /// Content line range for incoming ("theirs") side.
    pub incoming_range: ConflictLineRange,
    /// Branch/ref label after `<<<<<<<` (if any).
    pub current_label: String,
    /// Label after `|||||||` (if any).
    pub base_label: Option<String>,
    /// Branch/ref label after `>>>>>>>` (if any).
    pub incoming_label: String,
    /// Text of current side (lines joined by `\n`).
    pub current_text: String,
    /// Text of base side when `|||||||` is present (lines joined by `\n`).
    pub base_text: Option<String>,
    /// Text of incoming side (lines joined by `\n`).
    pub incoming_text: String,
    /// Exact content lines of current side (empty vec when empty).
    pub current_lines: Vec<String>,
    /// Exact content lines of base side when present.
    pub base_lines: Option<Vec<String>>,
    /// Exact content lines of incoming side.
    pub incoming_lines: Vec<String>,
}

/// Result of parsing conflict markers from a text document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictParseResult {
    /// Successfully balanced outer conflict regions in document order.
    pub regions: Vec<ConflictRegion>,
    /// Any malformed or nested marker diagnostics found.
    pub errors: Vec<ConflictParseError>,
    /// Dominant line ending of the source text (`"\r\n"` or `"\n"`).
    pub line_ending: String,
    /// Document lines normalized without line endings.
    pub lines: Vec<String>,
    /// Whether the source ended with a trailing newline (`\n` or `\r\n`).
    pub has_trailing_newline: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveSection {
    Current,
    Base,
    Incoming,
}

#[derive(Debug, Clone)]
struct OpenConflictFrame {
    header_line: usize,
    base_marker_line: Option<usize>,
    separator_line: Option<usize>,
    current_label: String,
    base_label: Option<String>,
    section: ActiveSection,
    current_lines: Vec<String>,
    base_lines: Vec<String>,
    incoming_lines: Vec<String>,
}

impl OpenConflictFrame {
    fn push_content_line(&mut self, line: String) {
        match self.section {
            ActiveSection::Current => self.current_lines.push(line),
            ActiveSection::Base => self.base_lines.push(line),
            ActiveSection::Incoming => self.incoming_lines.push(line),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkerKind<'a> {
    Start(&'a str),
    Base(&'a str),
    Separator,
    End(&'a str),
}

fn match_marker_line(line: &str) -> Option<MarkerKind<'_>> {
    // Git conflict markers must start at column 0 with at least 7 identical marker chars.
    if let Some(rest) = strip_repeated_prefix(line, '<', 7) {
        if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
            return Some(MarkerKind::Start(rest.trim()));
        }
    }
    if let Some(rest) = strip_repeated_prefix(line, '|', 7) {
        if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
            return Some(MarkerKind::Base(rest.trim()));
        }
    }
    if let Some(rest) = strip_repeated_prefix(line, '=', 7) {
        if rest.trim().is_empty() {
            return Some(MarkerKind::Separator);
        }
    }
    if let Some(rest) = strip_repeated_prefix(line, '>', 7) {
        if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
            return Some(MarkerKind::End(rest.trim()));
        }
    }
    None
}

fn strip_repeated_prefix(line: &str, ch: char, min_count: usize) -> Option<&str> {
    let mut count = 0usize;
    let mut byte_end = 0usize;
    for (idx, c) in line.char_indices() {
        if c == ch {
            count += 1;
            byte_end = idx + c.len_utf8();
        } else {
            break;
        }
    }
    if count >= min_count {
        Some(&line[byte_end..])
    } else {
        None
    }
}

fn split_normalized_lines(input: &str) -> (Vec<String>, String, bool) {
    let crlf_count = input.matches("\r\n").count();
    let lf_total = input.matches('\n').count();
    let line_ending = if crlf_count > 0 && crlf_count * 2 >= lf_total {
        "\r\n".to_string()
    } else {
        "\n".to_string()
    };
    let has_trailing_newline = input.ends_with('\n');

    let mut lines: Vec<String> = input
        .split('\n')
        .map(|s| s.strip_suffix('\r').unwrap_or(s).to_string())
        .collect();
    if has_trailing_newline && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    } else if input.is_empty() {
        lines.clear();
    }
    (lines, line_ending, has_trailing_newline)
}

/// Parses Git merge conflict markers in `input`.
///
/// Supports both standard markers and diff3/zdiff3 `|||||||` base sections,
/// normalizes CRLF, and never panics on malformed or nested conflict markers.
pub fn parse_merge_conflicts(input: &str) -> ConflictParseResult {
    let (lines, line_ending, has_trailing_newline) = split_normalized_lines(input);
    let mut regions = Vec::new();
    let mut errors = Vec::new();
    let mut stack: Vec<OpenConflictFrame> = Vec::new();

    for (line_idx, raw_line) in lines.iter().enumerate() {
        match match_marker_line(raw_line) {
            Some(MarkerKind::Start(label)) => {
                if !stack.is_empty() {
                    errors.push(ConflictParseError {
                        line: line_idx,
                        kind: ConflictErrorKind::NestedMarker,
                        message: format!(
                            "Nested conflict start marker `<<<<<<<` on line {}",
                            line_idx + 1
                        ),
                    });
                }
                stack.push(OpenConflictFrame {
                    header_line: line_idx,
                    base_marker_line: None,
                    separator_line: None,
                    current_label: label.to_string(),
                    base_label: None,
                    section: ActiveSection::Current,
                    current_lines: Vec::new(),
                    base_lines: Vec::new(),
                    incoming_lines: Vec::new(),
                });
            }
            Some(MarkerKind::Base(label)) => {
                if let Some(frame) = stack.last_mut() {
                    if frame.section == ActiveSection::Current && frame.base_marker_line.is_none()
                    {
                        frame.base_marker_line = Some(line_idx);
                        frame.base_label = if label.is_empty() {
                            None
                        } else {
                            Some(label.to_string())
                        };
                        frame.section = ActiveSection::Base;
                    } else {
                        errors.push(ConflictParseError {
                            line: line_idx,
                            kind: ConflictErrorKind::UnexpectedBaseMarker,
                            message: format!(
                                "Unexpected `|||||||` marker inside conflict section on line {}",
                                line_idx + 1
                            ),
                        });
                        frame.push_content_line(raw_line.clone());
                    }
                } else {
                    errors.push(ConflictParseError {
                        line: line_idx,
                        kind: ConflictErrorKind::UnexpectedBaseMarker,
                        message: format!(
                            "Stray `|||||||` marker without matching `<<<<<<<` on line {}",
                            line_idx + 1
                        ),
                    });
                }
            }
            Some(MarkerKind::Separator) => {
                if let Some(frame) = stack.last_mut() {
                    if frame.separator_line.is_none() {
                        frame.separator_line = Some(line_idx);
                        frame.section = ActiveSection::Incoming;
                    } else {
                        errors.push(ConflictParseError {
                            line: line_idx,
                            kind: ConflictErrorKind::UnexpectedSeparator,
                            message: format!(
                                "Duplicate `=======` separator inside conflict on line {}",
                                line_idx + 1
                            ),
                        });
                        frame.push_content_line(raw_line.clone());
                    }
                } else {
                    errors.push(ConflictParseError {
                        line: line_idx,
                        kind: ConflictErrorKind::UnexpectedSeparator,
                        message: format!(
                            "Stray `=======` marker without matching `<<<<<<<` on line {}",
                            line_idx + 1
                        ),
                    });
                }
            }
            Some(MarkerKind::End(label)) => {
                if let Some(frame) = stack.pop() {
                    if let Some(parent) = stack.last_mut() {
                        // Balanced nested conflict: replay raw slice into parent's active section
                        // so outer conflict boundaries remain intact.
                        for nested_line in &lines[frame.header_line..=line_idx] {
                            parent.push_content_line(nested_line.clone());
                        }
                    } else if let Some(sep_line) = frame.separator_line {
                        let current_end = frame.base_marker_line.unwrap_or(sep_line);
                        let current_range =
                            ConflictLineRange::new(frame.header_line + 1, current_end);
                        let base_range = frame
                            .base_marker_line
                            .map(|bl| ConflictLineRange::new(bl + 1, sep_line));
                        let incoming_range = ConflictLineRange::new(sep_line + 1, line_idx);

                        let current_text = frame.current_lines.join("\n");
                        let base_text = if frame.base_marker_line.is_some() {
                            Some(frame.base_lines.join("\n"))
                        } else {
                            None
                        };
                        let incoming_text = frame.incoming_lines.join("\n");
                        let base_lines = if frame.base_marker_line.is_some() {
                            Some(frame.base_lines)
                        } else {
                            None
                        };

                        regions.push(ConflictRegion {
                            id: regions.len(),
                            range: ConflictLineRange::new(frame.header_line, line_idx + 1),
                            header_line: frame.header_line,
                            base_marker_line: frame.base_marker_line,
                            separator_line: sep_line,
                            end_marker_line: line_idx,
                            current_range,
                            base_range,
                            incoming_range,
                            current_label: frame.current_label,
                            base_label: frame.base_label,
                            incoming_label: label.to_string(),
                            current_text,
                            base_text,
                            incoming_text,
                            current_lines: frame.current_lines,
                            base_lines,
                            incoming_lines: frame.incoming_lines,
                        });
                    } else {
                        errors.push(ConflictParseError {
                            line: line_idx,
                            kind: ConflictErrorKind::UnexpectedEndMarker,
                            message: format!(
                                "Conflict starting at line {} ended at line {} without `=======`",
                                frame.header_line + 1,
                                line_idx + 1
                            ),
                        });
                    }
                } else {
                    errors.push(ConflictParseError {
                        line: line_idx,
                        kind: ConflictErrorKind::UnexpectedEndMarker,
                        message: format!(
                            "Stray `>>>>>>>` marker without matching `<<<<<<<` on line {}",
                            line_idx + 1
                        ),
                    });
                }
            }
            None => {
                if let Some(frame) = stack.last_mut() {
                    frame.push_content_line(raw_line.clone());
                }
            }
        }
    }

    for unclosed in stack {
        errors.push(ConflictParseError {
            line: unclosed.header_line,
            kind: ConflictErrorKind::UnclosedConflict,
            message: format!(
                "Unclosed `<<<<<<<` marker starting at line {}",
                unclosed.header_line + 1
            ),
        });
    }

    ConflictParseResult {
        regions,
        errors,
        line_ending,
        lines,
        has_trailing_newline,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_two_way_conflict_lf() {
        let src = "fn main() {\n<<<<<<< HEAD\n    let x = 1;\n=======\n    let x = 2;\n>>>>>>> feature\n}\n";
        let res = parse_merge_conflicts(src);
        assert!(res.errors.is_empty());
        assert_eq!(res.line_ending, "\n");
        assert!(res.has_trailing_newline);
        assert_eq!(res.regions.len(), 1);
        let r = &res.regions[0];
        assert_eq!(r.current_label, "HEAD");
        assert_eq!(r.incoming_label, "feature");
        assert_eq!(r.base_label, None);
        assert_eq!(r.header_line, 1);
        assert_eq!(r.separator_line, 3);
        assert_eq!(r.end_marker_line, 5);
        assert_eq!(r.range, ConflictLineRange::new(1, 6));
        assert_eq!(r.current_range, ConflictLineRange::new(2, 3));
        assert_eq!(r.incoming_range, ConflictLineRange::new(4, 5));
        assert_eq!(r.current_text, "    let x = 1;");
        assert_eq!(r.incoming_text, "    let x = 2;");
        assert_eq!(r.base_text, None);
    }

    #[test]
    fn test_parse_diff3_conflict_crlf() {
        let src = "top\r\n<<<<<<< ours\r\na\r\nb\r\n||||||| base\r\nold\r\n=======\r\nc\r\n>>>>>>> theirs\r\nbottom\r\n";
        let res = parse_merge_conflicts(src);
        assert!(res.errors.is_empty());
        assert_eq!(res.line_ending, "\r\n");
        assert_eq!(res.regions.len(), 1);
        let r = &res.regions[0];
        assert_eq!(r.current_label, "ours");
        assert_eq!(r.base_label.as_deref(), Some("base"));
        assert_eq!(r.incoming_label, "theirs");
        assert_eq!(r.current_text, "a\nb");
        assert_eq!(r.base_text.as_deref(), Some("old"));
        assert_eq!(r.incoming_text, "c");
        assert_eq!(r.base_marker_line, Some(4));
        assert_eq!(r.base_range, Some(ConflictLineRange::new(5, 6)));
    }

    #[test]
    fn test_parse_empty_sides_and_multiple_conflicts() {
        let src = "<<<<<<< ours\n=======\nadded\n>>>>>>> theirs\nmid\n<<<<<<< a\nkept\n=======\n>>>>>>> b";
        let res = parse_merge_conflicts(src);
        assert!(res.errors.is_empty());
        assert!(!res.has_trailing_newline);
        assert_eq!(res.regions.len(), 2);
        assert!(res.regions[0].current_lines.is_empty());
        assert_eq!(res.regions[0].incoming_lines, vec!["added"]);
        assert_eq!(res.regions[1].current_lines, vec!["kept"]);
        assert!(res.regions[1].incoming_lines.is_empty());
    }

    #[test]
    fn test_parse_nested_and_malformed_markers_never_panic() {
        let nested = "\
<<<<<<< outer-a
<<<<<<< inner-a
x = 1
=======
x = 2
>>>>>>> inner-b
=======
x = 3
>>>>>>> outer-b
";
        let res = parse_merge_conflicts(nested);
        assert_eq!(res.regions.len(), 1);
        assert!(res
            .errors
            .iter()
            .any(|e| e.kind == ConflictErrorKind::NestedMarker));
        assert!(res.regions[0].current_text.contains("<<<<<<< inner-a"));
        assert_eq!(res.regions[0].incoming_text, "x = 3");

        let malformed = "\
=======
>>>>>>> orphan
<<<<<<< missing-sep
abc
>>>>>>> end
<<<<<<< unclosed
||||||| dup-base
||||||| second-base
=======
=======
";
        let bad = parse_merge_conflicts(malformed);
        assert!(bad.regions.is_empty());
        assert!(bad.errors.len() >= 5);
        assert!(bad
            .errors
            .iter()
            .any(|e| e.kind == ConflictErrorKind::UnclosedConflict));
        assert!(bad
            .errors
            .iter()
            .any(|e| e.kind == ConflictErrorKind::UnexpectedEndMarker));
    }
}
