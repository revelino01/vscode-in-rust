//! Test Explorer tags & filter bar query parser/evaluator.
//!
//! Supports `@failed`, `@passed`, `@skipped`, `@errored`, `@running`, `@doc` (current file),
//! `@executed`, `@unexecuted`, `@tag:<id>` and custom `@<tag>`, negated `-@...` / `!@...`,
//! quoted phrases, and case-insensitive free-text terms.

use rustcode_ext_host::testing::{ExtTestItemState, ExtTestResultRecord};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestFilterToken {
    StateFailed,
    StatePassed,
    StateSkipped,
    StateErrored,
    StateRunning,
    CurrentDoc,
    Executed,
    Unexecuted,
    Tag(String),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFilterClause {
    pub negated: bool,
    pub token: TestFilterToken,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedTestFilter {
    pub raw: String,
    pub clauses: Vec<TestFilterClause>,
}

impl ParsedTestFilter {
    pub fn is_empty(&self) -> bool {
        self.clauses.is_empty()
    }

    /// Parses a VS Code Testing filter bar query string.
    pub fn parse(raw: &str) -> Self {
        let mut clauses = Vec::new();
        let chars: Vec<char> = raw.chars().collect();
        let mut i = 0usize;

        while i < chars.len() {
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i >= chars.len() {
                break;
            }
            let mut negated = false;
            if (chars[i] == '!' || chars[i] == '-') && i + 1 < chars.len() && !chars[i + 1].is_whitespace() {
                negated = true;
                i += 1;
            }
            let mut buf = String::new();
            if chars[i] == '"' {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    buf.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() && chars[i] == '"' {
                    i += 1;
                }
                if !buf.is_empty() {
                    clauses.push(TestFilterClause {
                        negated,
                        token: TestFilterToken::Text(buf.to_lowercase()),
                    });
                }
                continue;
            }
            while i < chars.len() && !chars[i].is_whitespace() {
                buf.push(chars[i]);
                i += 1;
            }
            if buf.is_empty() {
                continue;
            }
            let token = if let Some(at_body) = buf.strip_prefix('@') {
                if at_body.is_empty() {
                    continue;
                }
                let lower = at_body.to_ascii_lowercase();
                match lower.as_str() {
                    "failed" | "fail" => TestFilterToken::StateFailed,
                    "passed" | "pass" => TestFilterToken::StatePassed,
                    "skipped" | "skip" => TestFilterToken::StateSkipped,
                    "errored" | "error" => TestFilterToken::StateErrored,
                    "running" | "queued" => TestFilterToken::StateRunning,
                    "doc" | "openedfiles" | "currentfile" => TestFilterToken::CurrentDoc,
                    "executed" => TestFilterToken::Executed,
                    "unexecuted" => TestFilterToken::Unexecuted,
                    _ => {
                        let tag_name = lower
                            .strip_prefix("tag:")
                            .unwrap_or(&lower)
                            .to_string();
                        if tag_name.is_empty() {
                            continue;
                        }
                        TestFilterToken::Tag(tag_name)
                    }
                }
            } else {
                TestFilterToken::Text(buf.to_lowercase())
            };
            clauses.push(TestFilterClause { negated, token });
        }

        Self {
            raw: raw.to_string(),
            clauses,
        }
    }

    /// Evaluates whether a single `ExtTestItemState` directly matches all filter clauses.
    pub fn matches_item(
        &self,
        item: &ExtTestItemState,
        result: Option<&ExtTestResultRecord>,
        active_doc_uri: Option<&str>,
    ) -> bool {
        if self.clauses.is_empty() {
            return true;
        }
        let state = result
            .map(|r| r.state.as_str())
            .or(item.busy.then_some("running"));
        let label_lower = item.label.to_lowercase();
        let desc_lower = item
            .description
            .as_deref()
            .map(str::to_lowercase)
            .unwrap_or_default();
        let id_lower = item.id.to_lowercase();

        for clause in &self.clauses {
            let hit = match &clause.token {
                TestFilterToken::StateFailed => matches!(state, Some("failed" | "errored")),
                TestFilterToken::StatePassed => state == Some("passed"),
                TestFilterToken::StateSkipped => state == Some("skipped"),
                TestFilterToken::StateErrored => state == Some("errored"),
                TestFilterToken::StateRunning => matches!(state, Some("running" | "enqueued")),
                TestFilterToken::Executed => matches!(
                    state,
                    Some("passed" | "failed" | "errored" | "skipped")
                ),
                TestFilterToken::Unexecuted => !matches!(
                    state,
                    Some("passed" | "failed" | "errored" | "skipped")
                ),
                TestFilterToken::CurrentDoc => match (item.uri.as_deref(), active_doc_uri) {
                    (Some(u), Some(doc)) => uris_refer_to_same_file(u, doc),
                    _ => false,
                },
                TestFilterToken::Tag(tag) => item
                    .tags
                    .iter()
                    .any(|t| t.to_ascii_lowercase() == *tag),
                TestFilterToken::Text(needle) => {
                    label_lower.contains(needle)
                        || desc_lower.contains(needle)
                        || id_lower.contains(needle)
                        || item
                            .tags
                            .iter()
                            .any(|t| t.to_lowercase().contains(needle))
                }
            };
            let ok = if clause.negated { !hit } else { hit };
            if !ok {
                return false;
            }
        }
        true
    }

    /// Returns `true` if `item` or any descendant matches the filter (used to keep parent suites
    /// visible when filtering deep test hierarchies).
    pub fn matches_subtree(
        &self,
        item: &ExtTestItemState,
        results: Option<&HashMap<String, ExtTestResultRecord>>,
        active_doc_uri: Option<&str>,
    ) -> bool {
        if self.clauses.is_empty() {
            return true;
        }
        let mut stack = vec![item];
        while let Some(node) = stack.pop() {
            let rec = results.and_then(|m| m.get(&node.id));
            if self.matches_item(node, rec, active_doc_uri) {
                return true;
            }
            for ch in &node.children {
                stack.push(ch);
            }
        }
        false
    }
}

/// Normalizes two `file://` URIs or OS paths for equality comparison (case-insensitive on Windows).
pub fn uris_refer_to_same_file(a: &str, b: &str) -> bool {
    let na = normalize_uri_key(a);
    let nb = normalize_uri_key(b);
    !na.is_empty() && na == nb
}

pub fn normalize_uri_key(uri_or_path: &str) -> String {
    let trimmed = uri_or_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let path = rustcode_platform::file_uri_to_path(trimmed);
    let mut norm = path.to_string_lossy().replace('\\', "/");
    // On non-Windows hosts, `file_uri_to_path("file:///C:/repo/file.rs")` retains the
    // leading slash (`/C:/repo/file.rs`). Strip it when it denotes a Windows drive root
    // so drive-letter URIs normalize identically across Windows, macOS, and Linux.
    let has_leading_slash_drive = {
        let b = norm.as_bytes();
        b.len() >= 3
            && b[0] == b'/'
            && b[1].is_ascii_alphabetic()
            && b[2] == b':'
            && (b.len() == 3 || b[3] == b'/')
    };
    if has_leading_slash_drive {
        norm.remove(0);
    }
    let is_windows_drive = {
        let b = norm.as_bytes();
        b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b.len() == 2 || b[2] == b'/')
    };
    if cfg!(windows) || is_windows_drive {
        norm.make_ascii_lowercase();
    }
    norm
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_item(id: &str, label: &str, uri: Option<&str>, tags: &[&str]) -> ExtTestItemState {
        ExtTestItemState {
            id: id.into(),
            label: label.into(),
            uri: uri.map(str::to_string),
            children: vec![],
            tags: tags.iter().map(|s| s.to_string()).collect(),
            can_resolve_children: false,
            busy: false,
            description: None,
            sort_text: None,
            range: None,
            error: None,
        }
    }

    #[test]
    fn test_filter_directives_tags_doc_executed_and_negation() {
        let item = mk_item(
            "t1",
            "auth_login_works",
            Some("file:///C:/repo/tests/auth.rs"),
            &["unit", "fast"],
        );
        let pass_rec = ExtTestResultRecord {
            test_id: "t1".into(),
            state: "passed".into(),
            duration: Some(8),
            messages: vec![],
        };
        let fail_rec = ExtTestResultRecord {
            test_id: "t1".into(),
            state: "failed".into(),
            duration: Some(12),
            messages: vec![],
        };

        assert!(ParsedTestFilter::parse("@passed @unit login").matches_item(
            &item,
            Some(&pass_rec),
            None
        ));
        assert!(ParsedTestFilter::parse("@tag:fast @executed -@slow").matches_item(
            &item,
            Some(&pass_rec),
            None
        ));
        assert!(!ParsedTestFilter::parse("@failed").matches_item(&item, Some(&pass_rec), None));
        assert!(ParsedTestFilter::parse("@failed").matches_item(&item, Some(&fail_rec), None));
        assert!(ParsedTestFilter::parse("@doc").matches_item(
            &item,
            None,
            Some("file:///c:/repo/tests/auth.rs")
        ));
        assert!(uris_refer_to_same_file(
            "file:///C:/repo/tests/auth.rs",
            r"c:\repo\tests\auth.rs"
        ));
        assert!(uris_refer_to_same_file(
            "file:///repo/tests/auth.rs",
            "/repo/tests/auth.rs"
        ));
        #[cfg(not(windows))]
        assert!(!uris_refer_to_same_file(
            "file:///repo/tests/Auth.rs",
            "file:///repo/tests/auth.rs"
        ));
        assert!(!ParsedTestFilter::parse("@executed").matches_item(&item, None, None));
        assert!(ParsedTestFilter::parse("@unexecuted").matches_item(&item, None, None));
    }
}
