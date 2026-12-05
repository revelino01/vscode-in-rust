//! Supporting types for Explorer M5.2 parity: sort orders, `autoReveal`, diagnostic counts,
//! tree filter bar, TreeView checkbox state, `viewsWelcome` Markdown/button parser, and
//! extended Explorer events.

use super::local_history::LocalHistoryEntry;
use crate::text_input::TextInputState;
use rustcode_protocols::lsp::types::LspRange;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// `explorer.autoReveal` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AutoRevealMode {
    #[default]
    True,
    False,
    FocusNoScroll,
}

impl AutoRevealMode {
    pub fn from_config_value(v: &Value) -> Self {
        match v {
            Value::Bool(true) => Self::True,
            Value::Bool(false) => Self::False,
            Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "false" | "off" | "none" => Self::False,
                "focusnoscroll" => Self::FocusNoScroll,
                _ => Self::True,
            },
            _ => Self::True,
        }
    }
}

/// `explorer.sortOrder` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExplorerSortOrder {
    #[default]
    Default,
    Mixed,
    FilesFirst,
    Type,
    Modified,
    FoldersNestsFiles,
}

impl ExplorerSortOrder {
    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "mixed" => Self::Mixed,
            "filesfirst" => Self::FilesFirst,
            "type" => Self::Type,
            "modified" => Self::Modified,
            "foldersnestsfiles" => Self::FoldersNestsFiles,
            _ => Self::Default,
        }
    }
}

/// `workbench.tree.renderIndentGuides` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IndentGuidesMode {
    None,
    OnHover,
    #[default]
    Always,
}

impl IndentGuidesMode {
    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Self::None,
            "onhover" => Self::OnHover,
            _ => Self::Always,
        }
    }
}

/// Error/warning diagnostic totals for a file or aggregated across a folder subtree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiagnosticCounts {
    pub errors: usize,
    pub warnings: usize,
}

impl DiagnosticCounts {
    pub fn is_empty(self) -> bool {
        self.errors == 0 && self.warnings == 0
    }

    pub fn add(&mut self, other: DiagnosticCounts) {
        self.errors = self.errors.saturating_add(other.errors);
        self.warnings = self.warnings.saturating_add(other.warnings);
    }
}

/// Checkbox state for contributed TreeView items (`vscode.TreeItemCheckboxState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum TreeItemCheckboxState {
    Unchecked = 0,
    Checked = 1,
}

impl TreeItemCheckboxState {
    pub fn from_u8(val: u8) -> Self {
        if val == 0 {
            Self::Unchecked
        } else {
            Self::Checked
        }
    }

    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Unchecked => Self::Checked,
            Self::Checked => Self::Unchecked,
        }
    }
}

/// Interactive Explorer tree filter state (`Ctrl+F`).
#[derive(Debug, Clone)]
pub struct ExplorerFilterState {
    pub active: bool,
    pub query: String,
    pub input_state: TextInputState,
    /// When `true`, hides non-matching rows (keeping ancestors); when `false`, highlights matches in place.
    pub filter_only: bool,
}

impl Default for ExplorerFilterState {
    fn default() -> Self {
        Self {
            active: false,
            query: String::new(),
            input_state: TextInputState::new(),
            filter_only: true,
        }
    }
}

impl ExplorerFilterState {
    pub fn open(&mut self) {
        self.active = true;
        self.input_state.select_all(&self.query);
    }

    pub fn close(&mut self) {
        self.active = false;
        self.query.clear();
        self.input_state.reset_to_end(&self.query);
    }

    pub fn toggle_mode(&mut self) {
        self.filter_only = !self.filter_only;
    }

    pub fn matches_name(&self, name: &str) -> bool {
        let q = self.query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        let lower = name.to_ascii_lowercase();
        if lower.contains(&q) {
            return true;
        }
        let mut pat = q.chars().peekable();
        for ch in lower.chars() {
            if pat.peek() == Some(&ch) {
                pat.next();
            }
        }
        pat.peek().is_none()
    }
}

/// Pending fallback confirmation shown when moving entries to OS Trash fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermanentDeleteFallback {
    pub paths: Vec<PathBuf>,
    pub error: String,
}

/// Parsed line of a VS Code `viewsWelcome` Markdown content block.
#[derive(Debug, Clone, PartialEq)]
pub enum WelcomeLine {
    Text(String),
    Button {
        label: String,
        command: String,
        arguments: Vec<Value>,
    },
}

/// Parse VS Code `viewsWelcome` Markdown (`[Button Label](command:some.cmd?args)` on its own line
/// becomes a clickable action button; other non-empty lines render as welcome text).
pub fn parse_welcome_markdown(contents: &str) -> Vec<WelcomeLine> {
    let mut lines = Vec::new();
    for raw_line in contents.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(btn) = parse_welcome_button_line(trimmed) {
            lines.push(btn);
        } else {
            lines.push(WelcomeLine::Text(trimmed.to_string()));
        }
    }
    lines
}

fn parse_welcome_button_line(line: &str) -> Option<WelcomeLine> {
    let rest = line.strip_prefix('[')?;
    let close_bracket = rest.find("](")?;
    let label = rest[..close_bracket].trim();
    let after = &rest[close_bracket + 2..];
    let target = after.strip_suffix(')')?.trim();
    let cmd_part = target.strip_prefix("command:")?;
    let (command, arguments) = match cmd_part.split_once('?') {
        Some((cmd, raw_args)) => {
            let decoded = percent_decode_simple(raw_args);
            let args = match serde_json::from_str::<Value>(&decoded) {
                Ok(Value::Array(arr)) => arr,
                Ok(other) => vec![other],
                Err(_) => Vec::new(),
            };
            (cmd.trim().to_string(), args)
        }
        None => (cmd_part.trim().to_string(), Vec::new()),
    };
    if label.is_empty() || command.is_empty() {
        return None;
    }
    Some(WelcomeLine::Button {
        label: label.to_string(),
        command,
        arguments,
    })
}

fn percent_decode_simple(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(d1), Some(d2)) = (h1, h2) {
                out.push(((d1 << 4) | d2) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extended typed events emitted by `FileExplorerView` alongside the legacy `ExplorerAction`.
#[derive(Debug, Clone, PartialEq)]
pub enum ExplorerExtendedAction {
    BulkDeleted(Vec<PathBuf>),
    TrashDeleteFailed {
        paths: Vec<PathBuf>,
        error: String,
    },
    ContributedCheckboxChanged {
        view_id: String,
        element_id: String,
        state: TreeItemCheckboxState,
    },
    WelcomeActionClicked {
        view_id: String,
        command: String,
        arguments: Vec<Value>,
    },
    OutlineSelectSymbol {
        name: String,
        range: LspRange,
        selection_range: LspRange,
    },
    LocalHistoryOpenDiff {
        file_path: PathBuf,
        entry: LocalHistoryEntry,
    },
    LocalHistoryRestored {
        file_path: PathBuf,
        entry: LocalHistoryEntry,
        content: String,
    },
}
