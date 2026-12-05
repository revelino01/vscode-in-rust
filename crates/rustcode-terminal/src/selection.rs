#![forbid(unsafe_code)]
//! Mouse & keyboard text selection (normal, word, line, rectangular) and plain-text Find helpers.

use serde::{Deserialize, Serialize};

/// Default VS Code `terminal.integrated.wordSeparators`.
pub const DEFAULT_WORD_SEPARATORS: &str = " ()[]{}',\"`─‘’“”|";

/// Absolute position in a terminal's full buffer (`0..history_size` scrollback,
/// `history_size..history_size+rows` screen). Columns are 0-based char indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TerminalGridPoint {
    pub abs_line: usize,
    pub col: usize,
}

impl TerminalGridPoint {
    pub const fn new(abs_line: usize, col: usize) -> Self {
        Self { abs_line, col }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalSelectionMode {
    #[default]
    Normal,
    Word,
    Line,
    Rectangular,
}

/// Active selection spanning `[anchor, focus)` (end-exclusive on the focus column for Normal/Word,
/// full rows for Line, and column box `[min_col, max_col)` for Rectangular).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSelection {
    pub anchor: TerminalGridPoint,
    pub focus: TerminalGridPoint,
    pub mode: TerminalSelectionMode,
}

impl TerminalSelection {
    pub const fn new(
        anchor: TerminalGridPoint,
        focus: TerminalGridPoint,
        mode: TerminalSelectionMode,
    ) -> Self {
        Self {
            anchor,
            focus,
            mode,
        }
    }

    pub fn word_at(abs_line: usize, line_text: &str, col: usize, separators: &str) -> Self {
        let (start, end) = word_bounds_at(line_text, col, separators);
        Self {
            anchor: TerminalGridPoint::new(abs_line, start),
            focus: TerminalGridPoint::new(abs_line, end),
            mode: TerminalSelectionMode::Word,
        }
    }

    pub fn full_line(abs_line: usize, line_char_len: usize) -> Self {
        Self {
            anchor: TerminalGridPoint::new(abs_line, 0),
            focus: TerminalGridPoint::new(abs_line, line_char_len),
            mode: TerminalSelectionMode::Line,
        }
    }

    pub fn line_range(start_line: usize, end_line: usize, end_line_len: usize) -> Self {
        let (a, b) = if start_line <= end_line {
            (start_line, end_line)
        } else {
            (end_line, start_line)
        };
        Self {
            anchor: TerminalGridPoint::new(a, 0),
            focus: TerminalGridPoint::new(b, end_line_len),
            mode: TerminalSelectionMode::Line,
        }
    }

    pub fn ordered(&self) -> (TerminalGridPoint, TerminalGridPoint) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    pub fn is_empty(&self) -> bool {
        match self.mode {
            TerminalSelectionMode::Line => false,
            TerminalSelectionMode::Rectangular => self.anchor.col == self.focus.col,
            TerminalSelectionMode::Normal | TerminalSelectionMode::Word => {
                self.anchor == self.focus
            }
        }
    }

    /// Return the selected 0-based `[start_col, end_col)` column span on `abs_line`, if any.
    pub fn row_col_range(&self, abs_line: usize, row_cols: usize) -> Option<(usize, usize)> {
        if self.is_empty() {
            return None;
        }
        let (start, end) = self.ordered();
        if abs_line < start.abs_line || abs_line > end.abs_line {
            return None;
        }
        match self.mode {
            TerminalSelectionMode::Line => Some((0, row_cols)),
            TerminalSelectionMode::Rectangular => {
                let c0 = self.anchor.col.min(self.focus.col).min(row_cols);
                let c1 = self.anchor.col.max(self.focus.col).min(row_cols);
                if c0 < c1 {
                    Some((c0, c1))
                } else {
                    None
                }
            }
            TerminalSelectionMode::Normal | TerminalSelectionMode::Word => {
                let c0 = if abs_line == start.abs_line {
                    start.col.min(row_cols)
                } else {
                    0
                };
                let c1 = if abs_line == end.abs_line {
                    end.col.min(row_cols)
                } else {
                    row_cols
                };
                if c0 < c1 {
                    Some((c0, c1))
                } else {
                    None
                }
            }
        }
    }

    pub fn contains_cell(&self, abs_line: usize, col: usize, row_cols: usize) -> bool {
        self.row_col_range(abs_line, row_cols)
            .is_some_and(|(s, e)| col >= s && col < e)
    }

    /// Shift absolute line numbers downward when `trimmed` oldest lines are evicted from scrollback.
    /// Returns `false` if the entire selection was evicted.
    pub fn adjust_for_scrollback_trim(&mut self, trimmed: usize) -> bool {
        if trimmed == 0 {
            return true;
        }
        let (_, end) = self.ordered();
        if end.abs_line < trimmed {
            return false;
        }
        self.anchor.abs_line = self.anchor.abs_line.saturating_sub(trimmed);
        self.focus.abs_line = self.focus.abs_line.saturating_sub(trimmed);
        true
    }

    /// Extract selected text from the terminal's absolute lines buffer.
    pub fn extract_text(&self, lines: &[String]) -> String {
        if self.is_empty() || lines.is_empty() {
            return String::new();
        }
        let (start, end) = self.ordered();
        let first_line = start.abs_line.min(lines.len().saturating_sub(1));
        let last_line = end.abs_line.min(lines.len().saturating_sub(1));
        let mut out_lines = Vec::with_capacity(last_line - first_line + 1);

        for (line_idx, line) in lines
            .iter()
            .enumerate()
            .take(last_line + 1)
            .skip(first_line)
        {
            let chars: Vec<char> = line.chars().collect();
            let char_len = chars.len();
            match self.mode {
                TerminalSelectionMode::Line => {
                    out_lines.push(line.trim_end_matches(' ').to_string());
                }
                TerminalSelectionMode::Rectangular => {
                    let c0 = self.anchor.col.min(self.focus.col).min(char_len);
                    let c1 = self.anchor.col.max(self.focus.col).min(char_len);
                    let slice: String = chars[c0..c1].iter().collect();
                    out_lines.push(slice.trim_end_matches(' ').to_string());
                }
                TerminalSelectionMode::Normal | TerminalSelectionMode::Word => {
                    let c0 = if line_idx == start.abs_line {
                        start.col.min(char_len)
                    } else {
                        0
                    };
                    let c1 = if line_idx == end.abs_line {
                        end.col.min(char_len)
                    } else {
                        char_len
                    };
                    if c0 <= c1 {
                        let slice: String = chars[c0..c1].iter().collect();
                        if line_idx < end.abs_line {
                            out_lines.push(slice.trim_end_matches(' ').to_string());
                        } else {
                            out_lines.push(slice);
                        }
                    } else {
                        out_lines.push(String::new());
                    }
                }
            }
        }
        out_lines.join("\n")
    }
}

/// Compute `(start_col, end_col)` 0-based char indices for double-click word selection at `col`.
pub fn word_bounds_at(line: &str, col: usize, separators: &str) -> (usize, usize) {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return (0, 0);
    }
    let idx = col.min(chars.len().saturating_sub(1));
    let is_sep = |c: char| c.is_whitespace() || separators.contains(c);
    let target_ws = chars[idx].is_whitespace();
    let target_sep = is_sep(chars[idx]);

    let mut start = idx;
    while start > 0 {
        let prev = chars[start - 1];
        let same = if target_ws {
            prev.is_whitespace()
        } else if target_sep {
            is_sep(prev) && !prev.is_whitespace()
        } else {
            !is_sep(prev)
        };
        if same {
            start -= 1;
        } else {
            break;
        }
    }

    let mut end = idx + 1;
    while end < chars.len() {
        let next = chars[end];
        let same = if target_ws {
            next.is_whitespace()
        } else if target_sep {
            is_sep(next) && !next.is_whitespace()
        } else {
            !is_sep(next)
        };
        if same {
            end += 1;
        } else {
            break;
        }
    }

    (start, end)
}

/// Options for Find in Terminal (`Ctrl+F`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalFindOptions {
    pub case_sensitive: bool,
    pub regex: bool,
    pub whole_word: bool,
}

/// A single search match across scrollback + viewport (0-based char column span, end-exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalFindMatch {
    pub abs_line: usize,
    pub start_col: usize,
    pub end_col: usize,
}

pub fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Literal search over terminal lines honoring `case_sensitive` and `whole_word`.
/// (Regex mode is evaluated in `rustcode-workbench` using `regex::RegexBuilder`.)
pub fn find_literal_matches(
    lines: &[String],
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Vec<TerminalFindMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let needle_chars: Vec<char> = if case_sensitive {
        query.chars().collect()
    } else {
        query.to_lowercase().chars().collect()
    };
    let n_len = needle_chars.len();
    if n_len == 0 {
        return Vec::new();
    }

    let mut matches = Vec::new();
    for (abs_line, line) in lines.iter().enumerate() {
        let orig_chars: Vec<char> = line.chars().collect();
        if orig_chars.len() < n_len {
            continue;
        }
        let hay_chars: Vec<char> = if case_sensitive {
            orig_chars.clone()
        } else {
            // Map 1:1 per char lowercase fallback so indices match `orig_chars` cleanly.
            orig_chars
                .iter()
                .map(|c| c.to_lowercase().next().unwrap_or(*c))
                .collect()
        };
        let mut col = 0usize;
        while col + n_len <= hay_chars.len() {
            if hay_chars[col..col + n_len] == needle_chars[..] {
                let boundary_ok = if whole_word {
                    let left_ok = col == 0 || !is_word_char(orig_chars[col - 1]);
                    let right_ok =
                        col + n_len == orig_chars.len() || !is_word_char(orig_chars[col + n_len]);
                    left_ok && right_ok
                } else {
                    true
                };
                if boundary_ok {
                    matches.push(TerminalFindMatch {
                        abs_line,
                        start_col: col,
                        end_col: col + n_len,
                    });
                    col += n_len;
                    continue;
                }
            }
            col += 1;
        }
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_selection_normal_word_line_and_rectangular() {
        let lines = vec![
            "alpha beta_1 gamma".to_string(),
            "delta epsilon zeta".to_string(),
            "eta theta iota".to_string(),
        ];

        // Normal multi-line (reversed anchor/focus)
        let norm = TerminalSelection::new(
            TerminalGridPoint::new(1, 5),
            TerminalGridPoint::new(0, 6),
            TerminalSelectionMode::Normal,
        );
        assert_eq!(norm.extract_text(&lines), "beta_1 gamma\ndelta");

        // Double-click word
        let word = TerminalSelection::word_at(0, &lines[0], 8, DEFAULT_WORD_SEPARATORS);
        assert_eq!(word.extract_text(&lines), "beta_1");

        // Triple-click line
        let line_sel = TerminalSelection::full_line(2, lines[2].chars().count());
        assert_eq!(line_sel.extract_text(&lines), "eta theta iota");

        // Rectangular block selection cols 0..4 across lines 0..=2
        let rect = TerminalSelection::new(
            TerminalGridPoint::new(0, 0),
            TerminalGridPoint::new(2, 4),
            TerminalSelectionMode::Rectangular,
        );
        assert_eq!(rect.extract_text(&lines), "alph\ndelt\neta");
        assert!(rect.contains_cell(1, 2, 20));
        assert!(!rect.contains_cell(1, 4, 20));
    }

    #[test]
    fn test_find_literal_case_and_whole_word() {
        let lines = vec![
            "Foo foo foobar _foo".to_string(),
            "another FOO line".to_string(),
        ];
        let all_ci = find_literal_matches(&lines, "foo", false, false);
        assert_eq!(all_ci.len(), 5);

        let cs_ww = find_literal_matches(&lines, "foo", true, true);
        assert_eq!(
            cs_ww,
            vec![TerminalFindMatch {
                abs_line: 0,
                start_col: 4,
                end_col: 7,
            }]
        );
    }
}
