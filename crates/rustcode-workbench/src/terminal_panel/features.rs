//! State models, settings adapter, events, Find-in-Terminal (regex/case/whole-word),
//! tabs sidebar metadata, stale-env badges, and editor-area terminal descriptors.

use regex::RegexBuilder;
use rustcode_ext_host::env::ExtHostEnvVarManager;
use rustcode_platform::render::{Point, Rgba, WorkbenchThemeStyles};
use rustcode_terminal::{
    find_literal_matches, CommandDecorationState, TerminalColorPalette, TerminalFindMatch,
    TerminalFindOptions, TerminalGridPoint, TerminalLinkTarget, TerminalQuickFix,
    TerminalSelectionMode, UserTerminalProfileOverride,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Built-in icon names exposed in the Terminal Tabs sidebar icon picker.
pub const BUILT_IN_TERMINAL_ICONS: &[(&str, &str)] = &[
    ("terminal", ">_"),
    ("terminal-powershell", "PS"),
    ("terminal-bash", "$"),
    ("terminal-cmd", "C:"),
    ("terminal-linux", "LNX"),
    ("beaker", "TST"),
    ("bug", "DBG"),
    ("rocket", "RUN"),
    ("gear", "CFG"),
    ("cloud", "CLD"),
];

/// Built-in theme color tokens exposed in the Terminal Tabs sidebar color picker.
pub const BUILT_IN_TERMINAL_COLORS: &[(&str, &str)] = &[
    ("terminal.ansiBlue", "Blue"),
    ("terminal.ansiGreen", "Green"),
    ("terminal.ansiYellow", "Yellow"),
    ("terminal.ansiRed", "Red"),
    ("terminal.ansiMagenta", "Magenta"),
    ("terminal.ansiCyan", "Cyan"),
];

/// Map a terminal color token id (e.g. `"terminal.ansiGreen"`) or `#RRGGBB` hex string to `Rgba`.
pub fn resolve_terminal_badge_color(color: &str, theme: &WorkbenchThemeStyles) -> Option<Rgba> {
    match color.trim() {
        "terminal.ansiBlack" => Some(theme.terminal.ansi_black),
        "terminal.ansiRed" => Some(theme.terminal.ansi_red),
        "terminal.ansiGreen" => Some(theme.terminal.ansi_green),
        "terminal.ansiYellow" => Some(theme.terminal.ansi_yellow),
        "terminal.ansiBlue" => Some(theme.terminal.ansi_blue),
        "terminal.ansiMagenta" => Some(theme.terminal.ansi_magenta),
        "terminal.ansiCyan" => Some(theme.terminal.ansi_cyan),
        "terminal.ansiWhite" => Some(theme.terminal.ansi_white),
        "terminal.ansiBrightBlack" => Some(theme.terminal.ansi_bright_black),
        "terminal.ansiBrightRed" => Some(theme.terminal.ansi_bright_red),
        "terminal.ansiBrightGreen" => Some(theme.terminal.ansi_bright_green),
        "terminal.ansiBrightYellow" => Some(theme.terminal.ansi_bright_yellow),
        "terminal.ansiBrightBlue" => Some(theme.terminal.ansi_bright_blue),
        "terminal.ansiBrightMagenta" => Some(theme.terminal.ansi_bright_magenta),
        "terminal.ansiBrightCyan" => Some(theme.terminal.ansi_bright_cyan),
        "terminal.ansiBrightWhite" => Some(theme.terminal.ansi_bright_white),
        hex if hex.starts_with('#') => Rgba::from_hex(hex),
        _ => None,
    }
}

/// Codicon label (`$(name)`) for a terminal icon id, as VS Code draws it in the tabs list and
/// toolbar. Unknown ids fall back to `$(terminal)`.
pub fn icon_codicon_label(icon: Option<&str>) -> String {
    let name = icon
        .map(|id| id.trim().trim_start_matches("$(").trim_end_matches(')'))
        .filter(|id| rustcode_platform::render::codicon(id).is_some())
        .unwrap_or("terminal");
    format!("$({name})")
}

/// Convert the short glyph label for a terminal icon id.
pub fn icon_short_glyph(icon: Option<&str>) -> &'static str {
    let Some(id) = icon else {
        return ">_";
    };
    BUILT_IN_TERMINAL_ICONS
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(id))
        .map(|(_, g)| *g)
        .unwrap_or(">_")
}

fn rgba_to_u8(c: Rgba) -> [u8; 4] {
    [
        (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.a.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Build a [`TerminalColorPalette`] directly from the active workbench theme's `terminal.*` tokens.
pub fn terminal_color_palette_from_theme(theme: &WorkbenchThemeStyles) -> TerminalColorPalette {
    let p = theme.terminal.ansi_palette();
    TerminalColorPalette {
        foreground: rgba_to_u8(theme.terminal.foreground),
        background: rgba_to_u8(theme.terminal.background),
        cursor_foreground: rgba_to_u8(theme.terminal.cursor_foreground),
        cursor_background: rgba_to_u8(theme.terminal.cursor_background),
        selection_background: rgba_to_u8(theme.terminal.selection_background),
        ansi: [
            rgba_to_u8(p[0]),
            rgba_to_u8(p[1]),
            rgba_to_u8(p[2]),
            rgba_to_u8(p[3]),
            rgba_to_u8(p[4]),
            rgba_to_u8(p[5]),
            rgba_to_u8(p[6]),
            rgba_to_u8(p[7]),
            rgba_to_u8(p[8]),
            rgba_to_u8(p[9]),
            rgba_to_u8(p[10]),
            rgba_to_u8(p[11]),
            rgba_to_u8(p[12]),
            rgba_to_u8(p[13]),
            rgba_to_u8(p[14]),
            rgba_to_u8(p[15]),
        ],
    }
}

/// Outbound panel events for desktop/workbench wiring (kept separate from [`super::TerminalAction`]
/// so existing exhaustive `match TerminalAction` arms stay untouched).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalPanelEvent {
    CopyToClipboard {
        terminal_id: String,
        text: String,
    },
    RequestPaste {
        terminal_id: String,
    },
    OpenUrl {
        url: String,
    },
    OpenFileLink {
        path: String,
        line: Option<usize>,
        column: Option<usize>,
    },
    MoveToEditorArea {
        terminal_id: String,
        title: String,
    },
    MoveToPanel {
        terminal_id: String,
    },
    ProfileSelected {
        profile_id: String,
        terminal_id: String,
    },
    QuickFixApplied {
        terminal_id: String,
        fix_id: String,
        command: String,
    },
    RelaunchForEnv {
        terminal_id: String,
    },
    TerminalRenamed {
        terminal_id: String,
        title: String,
    },
    TerminalAppearanceChanged {
        terminal_id: String,
        icon: Option<String>,
        color: Option<String>,
    },
    SessionSaved {
        path: PathBuf,
        session_count: usize,
    },
    SessionRestored {
        restored_count: usize,
        reattached_live_count: usize,
    },
}

/// Controls automatic visibility of the right-side Terminal Tabs sidebar
/// (mirrors `terminal.integrated.tabs.hideCondition`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TerminalTabsHideCondition {
    Never,
    #[default]
    SingleTerminal,
    SingleGroup,
}

impl TerminalTabsHideCondition {
    pub fn from_setting(val: &str) -> Self {
        match val.trim().to_ascii_lowercase().as_str() {
            "never" => Self::Never,
            "singlegroup" => Self::SingleGroup,
            _ => Self::SingleTerminal,
        }
    }
}

/// State of the right-side Terminal Tabs sidebar.
#[derive(Debug, Clone)]
pub struct TerminalTabsSidebarState {
    pub enabled: bool,
    pub hide_condition: TerminalTabsHideCondition,
    pub width: f32,
    pub inline_rename_id: Option<String>,
    pub inline_rename_buffer: String,
    pub appearance_picker_id: Option<String>,
}

impl Default for TerminalTabsSidebarState {
    fn default() -> Self {
        Self {
            enabled: true,
            hide_condition: TerminalTabsHideCondition::SingleTerminal,
            width: 172.0,
            inline_rename_id: None,
            inline_rename_buffer: String::new(),
            appearance_picker_id: None,
        }
    }
}

impl TerminalTabsSidebarState {
    pub fn should_show(&self, tab_count: usize, total_pane_count: usize, editor_count: usize) -> bool {
        if !self.enabled {
            return false;
        }
        if self.appearance_picker_id.is_some() {
            return true;
        }
        match self.hide_condition {
            TerminalTabsHideCondition::Never => true,
            TerminalTabsHideCondition::SingleTerminal => {
                total_pane_count > 1 || editor_count > 0
            }
            TerminalTabsHideCondition::SingleGroup => tab_count > 1 || editor_count > 0,
        }
    }

    pub fn begin_rename(&mut self, terminal_id: String, current_title: String) {
        self.appearance_picker_id = None;
        self.inline_rename_id = Some(terminal_id);
        self.inline_rename_buffer = current_title;
    }

    pub fn cancel_rename(&mut self) {
        self.inline_rename_id = None;
        self.inline_rename_buffer.clear();
    }

    pub fn toggle_appearance_picker(&mut self, terminal_id: &str) {
        self.cancel_rename();
        if self.appearance_picker_id.as_deref() == Some(terminal_id) {
            self.appearance_picker_id = None;
        } else {
            self.appearance_picker_id = Some(terminal_id.to_string());
        }
    }
}

/// Find in Terminal (`Ctrl+F`) state with case-sensitive, regex, and whole-word matching.
#[derive(Debug, Clone, Default)]
pub struct TerminalFindState {
    pub open: bool,
    pub query: String,
    pub options: TerminalFindOptions,
    pub matches: Vec<TerminalFindMatch>,
    pub active_index: Option<usize>,
    pub regex_error: Option<String>,
}

impl TerminalFindState {
    pub fn open_bar(&mut self, initial_query: Option<String>) {
        self.open = true;
        if let Some(q) = initial_query {
            if !q.is_empty() && !q.contains('\n') {
                self.query = q;
            }
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.matches.clear();
        self.active_index = None;
        self.regex_error = None;
    }

    pub fn recompute(&mut self, lines: &[String]) {
        self.matches.clear();
        self.regex_error = None;
        if !self.open || self.query.is_empty() {
            self.active_index = None;
            return;
        }

        if self.options.regex {
            let pattern = if self.options.whole_word {
                format!(r"\b(?:{})\b", self.query)
            } else {
                self.query.clone()
            };
            let built = RegexBuilder::new(&pattern)
                .case_insensitive(!self.options.case_sensitive)
                .build();
            match built {
                Ok(re) => {
                    for (abs_line, line) in lines.iter().enumerate() {
                        for m in re.find_iter(line) {
                            if m.start() == m.end() {
                                continue;
                            }
                            let start_col = line[..m.start()].chars().count();
                            let end_col = start_col + line[m.start()..m.end()].chars().count();
                            self.matches.push(TerminalFindMatch {
                                abs_line,
                                start_col,
                                end_col,
                            });
                            if self.matches.len() >= 10_000 {
                                break;
                            }
                        }
                        if self.matches.len() >= 10_000 {
                            break;
                        }
                    }
                }
                Err(err) => {
                    self.regex_error = Some(err.to_string());
                    self.active_index = None;
                    return;
                }
            }
        } else {
            self.matches = find_literal_matches(
                lines,
                &self.query,
                self.options.case_sensitive,
                self.options.whole_word,
            );
        }

        if self.matches.is_empty() {
            self.active_index = None;
        } else {
            self.active_index = Some(
                self.active_index
                    .map(|i| i.min(self.matches.len() - 1))
                    .unwrap_or(0),
            );
        }
    }

    pub fn next_match(&mut self) -> Option<TerminalFindMatch> {
        if self.matches.is_empty() {
            self.active_index = None;
            return None;
        }
        let next = match self.active_index {
            Some(i) => (i + 1) % self.matches.len(),
            None => 0,
        };
        self.active_index = Some(next);
        self.matches.get(next).copied()
    }

    pub fn prev_match(&mut self) -> Option<TerminalFindMatch> {
        if self.matches.is_empty() {
            self.active_index = None;
            return None;
        }
        let prev = match self.active_index {
            Some(0) | None => self.matches.len() - 1,
            Some(i) => i - 1,
        };
        self.active_index = Some(prev);
        self.matches.get(prev).copied()
    }

    pub fn active_match(&self) -> Option<TerminalFindMatch> {
        self.active_index.and_then(|i| self.matches.get(i).copied())
    }

    pub fn counter_label(&self) -> String {
        if self.regex_error.is_some() {
            "Regex err".to_string()
        } else if self.query.is_empty() {
            String::new()
        } else if self.matches.is_empty() {
            "No results".to_string()
        } else {
            let cur = self.active_index.map(|i| i + 1).unwrap_or(1);
            format!("{cur}/{}", self.matches.len())
        }
    }
}

/// Active quick-fix suggestion popup menu.
#[derive(Debug, Clone, Default)]
pub struct TerminalQuickFixMenuState {
    pub open: bool,
    pub terminal_id: Option<String>,
    pub anchor_abs_line: Option<usize>,
    pub items: Vec<TerminalQuickFix>,
    pub selected_index: usize,
}

impl TerminalQuickFixMenuState {
    pub fn open_for(
        &mut self,
        terminal_id: String,
        anchor_abs_line: Option<usize>,
        items: Vec<TerminalQuickFix>,
    ) {
        self.terminal_id = Some(terminal_id);
        self.anchor_abs_line = anchor_abs_line;
        self.items = items;
        self.selected_index = 0;
        self.open = !self.items.is_empty();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.items.clear();
        self.selected_index = 0;
        self.terminal_id = None;
        self.anchor_abs_line = None;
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
}

/// Profile selector dropdown menu opened from the header chevron next to `+`.
#[derive(Debug, Clone, Default)]
pub struct TerminalProfileDropdownState {
    pub open: bool,
    pub selected_index: usize,
}

/// Hovered hyperlink metadata rendered with an underline and opened on Ctrl/Cmd+Click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalHoveredLink {
    pub terminal_id: String,
    pub viewport_row: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub text: String,
    pub target: TerminalLinkTarget,
}

/// Active pointer drag resizing a split-pane divider.
#[derive(Debug, Clone, Copy)]
pub struct TerminalDividerDragState {
    pub tab_index: usize,
    pub divider_index: usize,
    pub last_pos: Point,
}

/// Active pointer drag selecting text cells in a pane.
#[derive(Debug, Clone)]
pub struct TerminalSelectionDragState {
    pub terminal_id: String,
    pub anchor: TerminalGridPoint,
    pub mode: TerminalSelectionMode,
}

/// Tooltip & hit metadata for a rendered command decoration gutter dot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandDecorationHit {
    pub terminal_id: String,
    pub viewport_row: usize,
    pub abs_line: usize,
    pub state: CommandDecorationState,
    pub exit_code: Option<i32>,
    pub command_line: String,
    pub tooltip: String,
    pub has_quick_fixes: bool,
}

/// Stale extension environment variable badge info displayed on existing terminals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleEnvBadge {
    pub terminal_id: String,
    pub spawn_revision: u64,
    pub current_revision: u64,
    pub affected_extensions: Vec<String>,
    pub affected_variables: Vec<String>,
    pub tooltip: String,
}

pub fn compute_stale_env_badge(
    terminal_id: &str,
    spawn_revision: u64,
    exited: bool,
    env_mgr: Option<&ExtHostEnvVarManager>,
    workspace_scope: Option<&str>,
) -> Option<StaleEnvBadge> {
    if exited {
        return None;
    }
    let mgr = env_mgr?;
    let current = mgr.revision();
    if current == spawn_revision {
        return None;
    }
    let scope_norm = workspace_scope.map(str::trim).filter(|s| !s.is_empty());
    let mut exts = Vec::new();
    let mut vars = Vec::new();
    for coll in mgr.collections() {
        let matches = coll.scope.is_none() || coll.scope.as_deref() == scope_norm;
        if !matches || coll.mutators.is_empty() {
            continue;
        }
        if !exts.contains(&coll.extension_id) {
            exts.push(coll.extension_id.clone());
        }
        for m in coll.mutators {
            if !vars.contains(&m.variable) {
                vars.push(m.variable);
            }
        }
    }
    let tooltip = if exts.is_empty() {
        "Extension environment changed — relaunch terminal to apply".to_string()
    } else {
        format!(
            "Relaunch terminal to apply environment changes ({}) from {}",
            vars.join(", "),
            exts.join(", ")
        )
    };
    Some(StaleEnvBadge {
        terminal_id: terminal_id.to_string(),
        spawn_revision,
        current_revision: current,
        affected_extensions: exts,
        affected_variables: vars,
        tooltip,
    })
}

/// Metadata descriptor for a terminal hosted as an editor tab (Deliverable #15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorTerminalTabDescriptor {
    pub terminal_id: String,
    pub title: String,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub cwd: PathBuf,
    pub exited: bool,
    pub has_pty: bool,
    pub last_exit_code: Option<i32>,
    pub env_stale: bool,
}

/// Snapshot of `terminal.integrated.*` settings applied to [`super::TerminalPanelView`].
#[derive(Debug, Clone, Default)]
pub struct TerminalSettingsSnapshot {
    pub shell_integration_enabled: Option<bool>,
    pub scrollback: Option<usize>,
    pub sticky_scroll_enabled: Option<bool>,
    pub sticky_scroll_max_line_count: Option<usize>,
    pub tabs_enabled: Option<bool>,
    pub tabs_hide_condition: Option<TerminalTabsHideCondition>,
    pub copy_on_selection: Option<bool>,
    pub word_separators: Option<String>,
    pub suggest_enabled: Option<bool>,
    pub enable_persistent_sessions: Option<bool>,
    pub default_profile: Option<String>,
    pub profiles_json: Option<Value>,
}

/// Parse a VS Code `terminal.integrated.profiles.<os>` JSON object into typed profile overrides.
pub fn parse_user_profiles_json(value: &Value) -> BTreeMap<String, UserTerminalProfileOverride> {
    let mut out = BTreeMap::new();
    let Some(obj) = value.as_object() else {
        return out;
    };
    for (name, entry) in obj {
        if entry.is_null() {
            out.insert(
                name.clone(),
                UserTerminalProfileOverride {
                    disabled: true,
                    ..Default::default()
                },
            );
            continue;
        }
        let Some(eo) = entry.as_object() else {
            continue;
        };
        let mut paths = Vec::new();
        if let Some(p) = eo.get("path") {
            if let Some(s) = p.as_str() {
                paths.push(s.to_string());
            } else if let Some(arr) = p.as_array() {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        paths.push(s.to_string());
                    }
                }
            }
        }
        let args = eo.get("args").and_then(|v| {
            if let Some(arr) = v.as_array() {
                Some(
                    arr.iter()
                        .filter_map(|i| i.as_str().map(str::to_string))
                        .collect(),
                )
            } else {
                v.as_str().map(|s| vec![s.to_string()])
            }
        });
        let mut env = BTreeMap::new();
        if let Some(env_obj) = eo.get("env").and_then(|v| v.as_object()) {
            for (k, v) in env_obj {
                let mapped = if v.is_null() {
                    None
                } else {
                    v.as_str().map(str::to_string)
                };
                env.insert(k.clone(), mapped);
            }
        }
        out.insert(
            name.clone(),
            UserTerminalProfileOverride {
                disabled: false,
                paths,
                source: eo.get("source").and_then(|v| v.as_str()).map(str::to_string),
                args,
                env,
                icon: eo.get("icon").and_then(|v| v.as_str()).map(str::to_string),
                color: eo.get("color").and_then(|v| v.as_str()).map(str::to_string),
                override_name: eo.get("overrideName").and_then(|v| v.as_bool()),
            },
        );
    }
    out
}
