#![forbid(unsafe_code)]
//! Inline Terminal Suggest (command, history, subcommand, and filesystem/workspace path completion).

use crate::shell_integration::ShellExecutionRecord;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalSuggestKind {
    RecentCommand,
    History,
    Builtin,
    Subcommand,
    Folder,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSuggestItem {
    pub label: String,
    pub insert_text: String,
    pub kind: TerminalSuggestKind,
    #[serde(default)]
    pub detail: Option<String>,
    pub score: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalSuggestState {
    pub visible: bool,
    pub items: Vec<TerminalSuggestItem>,
    pub selected_index: usize,
    /// Char index within the current line where `insert_text` replaces existing input.
    pub replace_start_char: usize,
    pub query: String,
}

impl TerminalSuggestState {
    pub fn close(&mut self) {
        self.visible = false;
        self.items.clear();
        self.selected_index = 0;
        self.query.clear();
    }

    pub fn open_with(
        &mut self,
        items: Vec<TerminalSuggestItem>,
        replace_start_char: usize,
        query: String,
    ) {
        self.items = items;
        self.visible = !self.items.is_empty();
        self.selected_index = 0;
        self.replace_start_char = replace_start_char;
        self.query = query;
    }

    pub fn select_next(&mut self) {
        if !self.items.is_empty() {
            self.selected_index = (self.selected_index + 1) % self.items.len();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.items.is_empty() {
            self.selected_index = if self.selected_index == 0 {
                self.items.len() - 1
            } else {
                self.selected_index - 1
            };
        }
    }

    pub fn selected(&self) -> Option<&TerminalSuggestItem> {
        self.items.get(self.selected_index)
    }

    /// Apply the currently selected suggestion onto `input_before_cursor`, returning the replacement text.
    pub fn accept_for_input(&mut self, input_before_cursor: &str) -> Option<(usize, String)> {
        let item = self.selected()?.clone();
        let start = self
            .replace_start_char
            .min(input_before_cursor.chars().count());
        self.close();
        Some((start, item.insert_text))
    }
}

const COMMON_COMMANDS: &[(&str, &str)] = &[
    ("cd", "Change working directory"),
    ("pwd", "Print working directory"),
    ("clear", "Clear terminal screen"),
    ("exit", "Exit current shell"),
    ("ls", "List directory contents"),
    ("dir", "List directory contents"),
    ("cat", "Print file contents"),
    ("echo", "Display text"),
    ("git", "Git version control"),
    ("cargo", "Rust package manager"),
    ("rustc", "Rust compiler"),
    ("rustup", "Rust toolchain manager"),
    ("npm", "Node package manager"),
    ("npx", "Execute npm package binary"),
    ("pnpm", "Performant npm"),
    ("yarn", "Yarn package manager"),
    ("node", "Node.js runtime"),
    ("python", "Python interpreter"),
    ("pytest", "Python test runner"),
    ("rg", "Ripgrep recursive search"),
    ("grep", "Search text patterns"),
    ("find", "Find files"),
    ("mkdir", "Create directory"),
    ("rm", "Remove files or directories"),
    ("cp", "Copy files"),
    ("mv", "Move or rename files"),
    ("docker", "Docker CLI"),
    ("kubectl", "Kubernetes CLI"),
    ("export", "Set environment variable"),
    ("unset", "Unset environment variable"),
];

fn subcommands_for(verb: &str) -> &'static [&'static str] {
    match verb {
        "git" => &[
            "status", "diff", "add", "commit", "push", "pull", "fetch", "checkout", "switch",
            "branch", "log", "stash", "rebase", "merge", "reset", "restore", "clone", "worktree",
            "cherry-pick", "tag",
        ],
        "cargo" => &[
            "build", "check", "test", "clippy", "run", "fmt", "doc", "add", "remove", "update",
            "clean", "bench", "publish", "tree", "metadata",
        ],
        "npm" | "pnpm" => &[
            "install", "run", "test", "start", "build", "ci", "exec", "init", "update", "audit",
            "outdated", "uninstall",
        ],
        "docker" => &[
            "ps", "images", "run", "exec", "build", "compose", "logs", "stop", "rm", "rmi", "pull",
        ],
        _ => &[],
    }
}

fn fuzzy_score(candidate: &str, query: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(10);
    }
    let cand_lower = candidate.to_ascii_lowercase();
    let query_lower = query.to_ascii_lowercase();
    if cand_lower == query_lower {
        return Some(1000);
    }
    if cand_lower.starts_with(&query_lower) {
        return Some(500 - (cand_lower.len() as i32 - query_lower.len() as i32).min(200));
    }
    if let Some(pos) = cand_lower.find(&query_lower) {
        return Some(250 - (pos as i32).min(150));
    }
    // Subsequence match
    let mut q_chars = query_lower.chars().peekable();
    let mut consecutive = 0i32;
    let mut bonus = 0i32;
    for ch in cand_lower.chars() {
        if q_chars.peek() == Some(&ch) {
            q_chars.next();
            consecutive += 1;
            bonus += consecutive * 4;
        } else {
            consecutive = 0;
        }
    }
    if q_chars.peek().is_none() {
        Some(50 + bonus - (cand_lower.len() as i32).min(40))
    } else {
        None
    }
}

/// Split `input_before_cursor` into `(replace_start_char, current_token, first_word_if_arg)`.
pub fn analyze_suggest_token(input_before_cursor: &str) -> (usize, &str, Option<&str>) {
    let trimmed_start = input_before_cursor.trim_start();
    if trimmed_start.is_empty() {
        return (input_before_cursor.chars().count(), "", None);
    }
    let trailing_ws = input_before_cursor
        .chars()
        .last()
        .is_some_and(char::is_whitespace);
    let first_word = trimmed_start.split_whitespace().next().unwrap_or("");
    if trailing_ws {
        return (input_before_cursor.chars().count(), "", Some(first_word));
    }
    let mut last_ws_byte = None;
    for (b_idx, ch) in input_before_cursor.char_indices() {
        if ch.is_whitespace() {
            last_ws_byte = Some(b_idx + ch.len_utf8());
        }
    }
    match last_ws_byte {
        None => (0, input_before_cursor, None),
        Some(start_b) => {
            let start_char = input_before_cursor[..start_b].chars().count();
            let token = &input_before_cursor[start_b..];
            let first_before = input_before_cursor[..start_b].trim_start();
            if first_before.is_empty() {
                (start_char, token, None)
            } else {
                (start_char, token, first_before.split_whitespace().next())
            }
        }
    }
}

/// Compute ranked inline suggestions from recent shell integration executions, command history,
/// built-in commands/subcommands, live `cwd` filesystem entries, and workspace paths.
pub fn compute_suggestions(
    input_before_cursor: &str,
    cwd: &Path,
    command_history: &[String],
    recent_executions: &[ShellExecutionRecord],
    workspace_paths: &[String],
    max_items: usize,
) -> (usize, String, Vec<TerminalSuggestItem>) {
    let (replace_start_char, token, first_word) = analyze_suggest_token(input_before_cursor);
    let mut items: Vec<TerminalSuggestItem> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let full_trimmed = input_before_cursor.trim_start();

    let mut add = |item: TerminalSuggestItem| {
        if seen.insert(item.insert_text.clone()) {
            items.push(item);
        }
    };

    if first_word.is_none() {
        // Full-line suggestions from recent OSC 633 commands & history (most recent first).
        for (idx, rec) in recent_executions.iter().rev().enumerate() {
            let cmd = rec.command_line.trim();
            if cmd.is_empty() {
                continue;
            }
            if let Some(base) = fuzzy_score(cmd, full_trimmed) {
                let recency = (100 - idx as i32 * 5).max(0);
                let status = match rec.exit_code {
                    Some(0) => "recent (ok)",
                    Some(_) => "recent (failed)",
                    None => "recent",
                };
                add(TerminalSuggestItem {
                    label: cmd.to_string(),
                    insert_text: cmd.to_string(),
                    kind: TerminalSuggestKind::RecentCommand,
                    detail: Some(status.to_string()),
                    score: base + 300 + recency,
                });
            }
        }
        for (idx, cmd) in command_history.iter().rev().enumerate() {
            let cmd = cmd.trim();
            if cmd.is_empty() {
                continue;
            }
            if let Some(base) = fuzzy_score(cmd, full_trimmed) {
                let recency = (80 - idx as i32 * 4).max(0);
                add(TerminalSuggestItem {
                    label: cmd.to_string(),
                    insert_text: cmd.to_string(),
                    kind: TerminalSuggestKind::History,
                    detail: Some("history".to_string()),
                    score: base + 220 + recency,
                });
            }
        }
        for &(cmd, desc) in COMMON_COMMANDS {
            if let Some(base) = fuzzy_score(cmd, token) {
                add(TerminalSuggestItem {
                    label: cmd.to_string(),
                    insert_text: cmd.to_string(),
                    kind: TerminalSuggestKind::Builtin,
                    detail: Some(desc.to_string()),
                    score: base + 100,
                });
            }
        }
    } else if let Some(verb) = first_word {
        // Only suggest subcommands when completing the 2nd token.
        let arg_count = full_trimmed.split_whitespace().count();
        let completing_second = (arg_count == 1 && token.is_empty()) || (arg_count == 2 && !token.is_empty());
        if completing_second {
            for &sub in subcommands_for(verb) {
                if let Some(base) = fuzzy_score(sub, token) {
                    add(TerminalSuggestItem {
                        label: sub.to_string(),
                        insert_text: sub.to_string(),
                        kind: TerminalSuggestKind::Subcommand,
                        detail: Some(format!("{verb} subcommand")),
                        score: base + 250,
                    });
                }
            }
        }
    }

    // Path completions from live `cwd` when completing an argument or explicit path prefix.
    let wants_paths = first_word.is_some()
        || token.starts_with("./")
        || token.starts_with(".\\")
        || token.starts_with("../")
        || token.starts_with("..\\")
        || token.starts_with('/');

    if wants_paths {
        let unquoted = token.trim_start_matches(['"', '\'']);
        let (dir_prefix, leaf_query) = match unquoted.rfind(['/', '\\']) {
            Some(pos) => (&unquoted[..=pos], &unquoted[pos + 1..]),
            None => ("", unquoted),
        };
        let search_dir = if dir_prefix.is_empty() {
            cwd.to_path_buf()
        } else {
            let p = Path::new(dir_prefix);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                cwd.join(p)
            }
        };
        if let Ok(entries) = std::fs::read_dir(&search_dir) {
            for entry in entries.flatten().take(128) {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') && !leaf_query.starts_with('.') {
                    continue;
                }
                if let Some(base) = fuzzy_score(&name, leaf_query) {
                    let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    let suffix = if is_dir { "/" } else { "" };
                    let insert = format!("{dir_prefix}{name}{suffix}");
                    let quoted_insert = if insert.contains(' ') {
                        format!("\"{insert}\"")
                    } else {
                        insert
                    };
                    add(TerminalSuggestItem {
                        label: format!("{name}{suffix}"),
                        insert_text: quoted_insert,
                        kind: if is_dir {
                            TerminalSuggestKind::Folder
                        } else {
                            TerminalSuggestKind::File
                        },
                        detail: Some(if is_dir { "folder" } else { "file" }.to_string()),
                        score: base + if is_dir { 160 } else { 140 },
                    });
                }
            }
        }

        // Also incorporate supplied workspace paths (especially valuable in remote/virtual/headless envs).
        for wp in workspace_paths {
            let norm = wp.replace('\\', "/");
            if let Some(base) = fuzzy_score(&norm, unquoted) {
                let is_dir = norm.ends_with('/');
                add(TerminalSuggestItem {
                    label: norm.clone(),
                    insert_text: if norm.contains(' ') {
                        format!("\"{norm}\"")
                    } else {
                        norm
                    },
                    kind: if is_dir {
                        TerminalSuggestKind::Folder
                    } else {
                        TerminalSuggestKind::File
                    },
                    detail: Some("workspace".to_string()),
                    score: base + 120,
                });
            }
        }
    }

    items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.cmp(&b.label)));
    if items.len() > max_items {
        items.truncate(max_items);
    }

    (replace_start_char, token.to_string(), items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_suggest_history_recent_subcommands_and_paths() {
        let history = vec!["cargo check".to_string(), "git log --oneline".to_string()];
        let recent = vec![ShellExecutionRecord {
            command_line: "cargo test -p rustcode-terminal".to_string(),
            cwd: None,
            exit_code: Some(0),
            output: String::new(),
            in_progress: false,
            ..ShellExecutionRecord::default()
        }];
        let ws = vec!["src/main.rs".to_string(), "src/lib.rs".to_string(), "docs/".to_string()];

        let (start, query, items) =
            compute_suggestions("car", Path::new("."), &history, &recent, &ws, 10);
        assert_eq!(start, 0);
        assert_eq!(query, "car");
        assert_eq!(items[0].insert_text, "cargo test -p rustcode-terminal");
        assert_eq!(items[0].kind, TerminalSuggestKind::RecentCommand);
        assert!(items.iter().any(|i| i.insert_text == "cargo check"));

        let (sub_start, sub_q, sub_items) =
            compute_suggestions("git st", Path::new("."), &history, &recent, &ws, 10);
        assert_eq!(sub_start, 4);
        assert_eq!(sub_q, "st");
        assert!(sub_items.iter().any(|i| i.label == "status"));
        assert!(sub_items.iter().any(|i| i.label == "stash"));

        let (p_start, _, path_items) =
            compute_suggestions("cat src/m", Path::new("."), &history, &recent, &ws, 10);
        assert_eq!(p_start, 4);
        assert!(path_items.iter().any(|i| i.insert_text == "src/main.rs"));
    }
}
