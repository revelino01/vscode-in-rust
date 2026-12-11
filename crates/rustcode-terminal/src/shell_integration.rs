#![forbid(unsafe_code)]
//! Terminal shell integration parser, state tracking, command navigation/sticky-scroll helpers,
//! and automatic bootstrap script generation & injection for `bash`, `zsh`, `pwsh`, and `fish`.
//!
//! Recognizes VS Code OSC 633 sequences (`A`, `B`, `C`, `D;exitCode`, `E;commandLine;nonce`,
//! `F`, `G`, `H`, `I`, `P;Key=Value`) and OSC 8 hyperlinks (`ESC ] 8 ; params ; uri ST/BEL`),
//! supporting both `BEL` (`\x07`) and `ST` (`ESC \`) across arbitrary chunk boundaries.

use crate::osc633_engine::{
    parse_osc633_payload, parse_osc8_payload, Osc633Sequence, Osc8HyperlinkEvent,
};
use crate::quick_fix::{detect_quick_fixes, TerminalQuickFix};
use crate::session_store::now_unix_ms;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

/// Visual decoration status rendered in the terminal gutter for an OSC 633 command prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandDecorationState {
    #[default]
    Neutral,
    Running,
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ShellIntegrationEvent {
    PromptStart,
    CommandStart,
    CommandExecuted,
    CommandFinished { exit_code: Option<i32> },
    CommandLine { command_line: String },
    ContinuationStart,
    ContinuationEnd,
    RightPromptStart,
    RightPromptEnd,
    Property { name: String, value: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellExecutionRecord {
    pub command_line: String,
    pub cwd: Option<String>,
    pub exit_code: Option<i32>,
    pub output: String,
    pub in_progress: bool,
    #[serde(default)]
    pub nonce: Option<String>,
    /// Absolute buffer line index where `OSC 633;A` (PromptStart) occurred.
    #[serde(default)]
    pub prompt_start_line: Option<usize>,
    /// Absolute buffer line index where `OSC 633;B` (CommandStart) occurred.
    #[serde(default)]
    pub command_start_line: Option<usize>,
    /// Absolute buffer line index where `OSC 633;C` (CommandExecuted) occurred.
    #[serde(default)]
    pub executed_line: Option<usize>,
    /// Absolute buffer line index where `OSC 633;D` (CommandFinished) occurred.
    #[serde(default)]
    pub end_line: Option<usize>,
    #[serde(default)]
    pub decoration: CommandDecorationState,
    #[serde(default)]
    pub started_at_ms: Option<u64>,
    #[serde(default)]
    pub finished_at_ms: Option<u64>,
    #[serde(default)]
    pub quick_fixes: Vec<TerminalQuickFix>,
}

impl ShellExecutionRecord {
    /// Best anchor line for command gutter decoration, navigation, and sticky scroll.
    pub fn anchor_line(&self) -> Option<usize> {
        self.prompt_start_line
            .or(self.command_start_line)
            .or(self.executed_line)
    }

    /// Tooltip string for the gutter decoration dot.
    pub fn tooltip(&self) -> String {
        let cmd = if self.command_line.trim().is_empty() {
            "Command"
        } else {
            self.command_line.trim()
        };
        match self.decoration {
            CommandDecorationState::Running => format!("{cmd} — running"),
            CommandDecorationState::Success => format!("{cmd} — exited with code 0"),
            CommandDecorationState::Error => match self.exit_code {
                Some(code) => format!("{cmd} — failed with exit code {code}"),
                None => format!("{cmd} — failed"),
            },
            CommandDecorationState::Neutral => format!("{cmd} — completed"),
        }
    }
}

/// Summary of the pinned header command shown by Terminal Sticky Scroll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickyCommandInfo {
    pub prompt_start_line: usize,
    pub command_line: String,
    pub display_lines: Vec<String>,
    pub decoration: CommandDecorationState,
    pub exit_code: Option<i32>,
}

/// Gutter decoration descriptor for a single terminal buffer line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandDecorationInfo {
    pub abs_line: usize,
    pub state: CommandDecorationState,
    pub exit_code: Option<i32>,
    pub command_line: String,
    pub tooltip: String,
    pub quick_fixes: Vec<TerminalQuickFix>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalShellIntegrationState {
    pub active: bool,
    pub cwd: Option<String>,
    pub properties: BTreeMap<String, String>,
    pub current_command: Option<ShellExecutionRecord>,
    pub executions: Vec<ShellExecutionRecord>,
    #[serde(default)]
    pub expected_nonce: Option<String>,
    /// Absolute buffer line index of the latest idle prompt (`OSC 633;A`) not yet executed.
    #[serde(default)]
    pub active_prompt_line: Option<usize>,
    #[serde(skip)]
    pending_command_line: Option<String>,
    #[serde(skip)]
    pending_nonce: Option<String>,
    #[serde(skip)]
    pending_command_start_line: Option<usize>,
    #[serde(skip)]
    active_osc8: Option<(Option<String>, String)>,
    #[serde(skip)]
    recent_events: VecDeque<ShellIntegrationEvent>,
}

impl TerminalShellIntegrationState {
    const MAX_EXECUTIONS: usize = 500;

    pub fn apply_event(&mut self, event: ShellIntegrationEvent) {
        self.apply_event_at_line(event, None, None);
    }

    pub fn apply_event_at_line(
        &mut self,
        event: ShellIntegrationEvent,
        abs_line: Option<usize>,
        nonce: Option<String>,
    ) {
        self.active = true;
        match &event {
            ShellIntegrationEvent::PromptStart => {
                if let Some(line) = abs_line {
                    self.active_prompt_line = Some(line);
                }
                self.pending_command_start_line = None;
            }
            ShellIntegrationEvent::CommandStart => {
                if let Some(line) = abs_line {
                    self.pending_command_start_line = Some(line);
                    if self.active_prompt_line.is_none() {
                        self.active_prompt_line = Some(line);
                    }
                }
            }
            ShellIntegrationEvent::CommandLine { command_line } => {
                // If a nonce was configured, reject spoofed E sequences with a missing or mismatched nonce.
                if let Some(expected) = &self.expected_nonce {
                    if nonce.as_deref() != Some(expected.as_str()) {
                        return;
                    }
                }
                self.pending_command_line = Some(command_line.clone());
                self.pending_nonce = nonce.clone();
                if let Some(cur) = self.current_command.as_mut() {
                    if cur.command_line.is_empty() {
                        cur.command_line = command_line.clone();
                        cur.nonce = nonce;
                    }
                }
            }
            ShellIntegrationEvent::CommandExecuted => {
                let command_line = self.pending_command_line.take().unwrap_or_default();
                let rec_nonce = self.pending_nonce.take();
                if let Some(mut prev) = self.current_command.take() {
                    prev.in_progress = false;
                    if prev.decoration == CommandDecorationState::Running {
                        prev.decoration = CommandDecorationState::Neutral;
                    }
                    if prev.end_line.is_none() {
                        prev.end_line = abs_line.map(|l| l.saturating_sub(1));
                    }
                    self.push_execution(prev);
                }
                let prompt_line = self.active_prompt_line.take().or(self.pending_command_start_line).or(abs_line);
                let cmd_start = self.pending_command_start_line.take().or(prompt_line);
                self.current_command = Some(ShellExecutionRecord {
                    command_line,
                    cwd: self.cwd.clone(),
                    exit_code: None,
                    output: String::new(),
                    in_progress: true,
                    nonce: rec_nonce,
                    prompt_start_line: prompt_line,
                    command_start_line: cmd_start,
                    executed_line: abs_line,
                    end_line: None,
                    decoration: CommandDecorationState::Running,
                    started_at_ms: Some(now_unix_ms()),
                    finished_at_ms: None,
                    quick_fixes: Vec::new(),
                });
            }
            ShellIntegrationEvent::CommandFinished { exit_code } => {
                let decoration = match exit_code {
                    Some(0) => CommandDecorationState::Success,
                    Some(_) => CommandDecorationState::Error,
                    None => CommandDecorationState::Neutral,
                };
                if let Some(mut cur) = self.current_command.take() {
                    cur.exit_code = *exit_code;
                    cur.in_progress = false;
                    cur.end_line = abs_line;
                    cur.decoration = decoration;
                    cur.finished_at_ms = Some(now_unix_ms());
                    cur.quick_fixes = detect_quick_fixes(&cur.command_line, &cur.output, *exit_code);
                    self.push_execution(cur);
                } else if let Some(cmd) = self.pending_command_line.take() {
                    let rec_nonce = self.pending_nonce.take();
                    let prompt_line = self.active_prompt_line.take().or(abs_line);
                    let command_start_line = self.pending_command_start_line.take().or(prompt_line);
                    let cwd = self.cwd.clone();
                    let fixes = detect_quick_fixes(&cmd, "", *exit_code);
                    self.push_execution(ShellExecutionRecord {
                        command_line: cmd,
                        cwd,
                        exit_code: *exit_code,
                        output: String::new(),
                        in_progress: false,
                        nonce: rec_nonce,
                        prompt_start_line: prompt_line,
                        command_start_line,
                        executed_line: prompt_line,
                        end_line: abs_line,
                        decoration,
                        started_at_ms: None,
                        finished_at_ms: Some(now_unix_ms()),
                        quick_fixes: fixes,
                    });
                }
            }
            ShellIntegrationEvent::Property { name, value } => {
                self.properties.insert(name.clone(), value.clone());
                if name.eq_ignore_ascii_case("cwd") {
                    self.cwd = Some(value.clone());
                    if let Some(cur) = self.current_command.as_mut() {
                        if cur.cwd.is_none() {
                            cur.cwd = Some(value.clone());
                        }
                    }
                }
            }
            ShellIntegrationEvent::ContinuationStart
            | ShellIntegrationEvent::ContinuationEnd
            | ShellIntegrationEvent::RightPromptStart
            | ShellIntegrationEvent::RightPromptEnd => {}
        }
        self.recent_events.push_back(event);
    }

    fn push_execution(&mut self, rec: ShellExecutionRecord) {
        self.executions.push(rec);
        if self.executions.len() > Self::MAX_EXECUTIONS {
            let excess = self.executions.len() - Self::MAX_EXECUTIONS;
            self.executions.drain(0..excess);
        }
    }

    pub fn apply_osc8(&mut self, event: Osc8HyperlinkEvent) {
        match event {
            Osc8HyperlinkEvent::Open { id, uri, safe, .. } => {
                if safe {
                    self.active_osc8 = Some((id, uri));
                } else {
                    self.active_osc8 = None;
                }
            }
            Osc8HyperlinkEvent::Close => {
                self.active_osc8 = None;
            }
        }
    }

    pub fn active_osc8_hyperlink(&self) -> Option<(&Option<String>, &str)> {
        self.active_osc8.as_ref().map(|(id, uri)| (id, uri.as_str()))
    }

    pub fn append_output_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(cur) = self.current_command.as_mut() {
            if cur.in_progress {
                // Keep per-command captured output bounded to 256 KiB.
                const MAX_OUTPUT_BYTES: usize = 256 * 1024;
                if cur.output.len() < MAX_OUTPUT_BYTES {
                    let remaining = MAX_OUTPUT_BYTES - cur.output.len();
                    if text.len() <= remaining {
                        cur.output.push_str(text);
                    } else {
                        let mut cut = remaining;
                        while cut > 0 && !text.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        cur.output.push_str(&text[..cut]);
                    }
                }
            }
        }
    }

    pub fn drain_events(&mut self) -> Vec<ShellIntegrationEvent> {
        self.recent_events.drain(..).collect()
    }

    /// Shift stored absolute line indices downward when oldest scrollback lines are evicted.
    pub fn adjust_line_indices_for_trim(&mut self, trimmed_lines: usize) {
        if trimmed_lines == 0 {
            return;
        }
        let shift = |opt: &mut Option<usize>| {
            if let Some(v) = *opt {
                *opt = v.checked_sub(trimmed_lines);
            }
        };
        shift(&mut self.active_prompt_line);
        shift(&mut self.pending_command_start_line);
        if let Some(cur) = self.current_command.as_mut() {
            shift(&mut cur.prompt_start_line);
            shift(&mut cur.command_start_line);
            shift(&mut cur.executed_line);
            shift(&mut cur.end_line);
        }
        for rec in &mut self.executions {
            shift(&mut rec.prompt_start_line);
            shift(&mut rec.command_start_line);
            shift(&mut rec.executed_line);
            shift(&mut rec.end_line);
        }
    }

    /// Sorted, deduplicated absolute line numbers of all known command prompts.
    pub fn command_prompt_lines(&self) -> Vec<usize> {
        let mut lines: Vec<usize> = self
            .executions
            .iter()
            .filter_map(ShellExecutionRecord::anchor_line)
            .collect();
        if let Some(line) = self.current_command.as_ref().and_then(ShellExecutionRecord::anchor_line) {
            lines.push(line);
        }
        if let Some(line) = self.active_prompt_line {
            lines.push(line);
        }
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    /// Previous command prompt line strictly above `current_line` (`Ctrl+Up`).
    pub fn previous_command_line(&self, current_line: usize) -> Option<usize> {
        self.command_prompt_lines()
            .into_iter()
            .rev()
            .find(|&line| line < current_line)
    }

    /// Next command prompt line strictly below `current_line` (`Ctrl+Down`).
    pub fn next_command_line(&self, current_line: usize) -> Option<usize> {
        self.command_prompt_lines()
            .into_iter()
            .find(|&line| line > current_line)
    }

    /// Return all command gutter decorations indexed by absolute buffer line.
    pub fn all_decorations(&self) -> Vec<CommandDecorationInfo> {
        let mut out = Vec::new();
        for rec in &self.executions {
            if let Some(abs_line) = rec.anchor_line() {
                out.push(CommandDecorationInfo {
                    abs_line,
                    state: rec.decoration,
                    exit_code: rec.exit_code,
                    command_line: rec.command_line.clone(),
                    tooltip: rec.tooltip(),
                    quick_fixes: rec.quick_fixes.clone(),
                });
            }
        }
        if let Some(cur) = &self.current_command {
            if let Some(abs_line) = cur.anchor_line() {
                out.push(CommandDecorationInfo {
                    abs_line,
                    state: cur.decoration,
                    exit_code: cur.exit_code,
                    command_line: cur.command_line.clone(),
                    tooltip: cur.tooltip(),
                    quick_fixes: cur.quick_fixes.clone(),
                });
            }
        }
        if let Some(abs_line) = self.active_prompt_line {
            if !out.iter().any(|d| d.abs_line == abs_line) {
                out.push(CommandDecorationInfo {
                    abs_line,
                    state: CommandDecorationState::Neutral,
                    exit_code: None,
                    command_line: String::new(),
                    tooltip: "Prompt".to_string(),
                    quick_fixes: Vec::new(),
                });
            }
        }
        out
    }

    pub fn decoration_at_line(&self, abs_line: usize) -> Option<CommandDecorationInfo> {
        self.all_decorations()
            .into_iter()
            .rev()
            .find(|d| d.abs_line == abs_line)
    }

    /// Quick fixes from the most recent failed command (if any).
    pub fn last_failed_quick_fixes(&self) -> Option<(Option<usize>, &[TerminalQuickFix])> {
        self.executions
            .iter()
            .rev()
            .find(|r| !r.quick_fixes.is_empty())
            .map(|r| (r.anchor_line(), r.quick_fixes.as_slice()))
    }

    /// Compute the sticky scroll pinned command header when the viewport's top absolute line
    /// sits inside a command whose prompt has scrolled off above the viewport.
    pub fn sticky_command_for_viewport(
        &self,
        viewport_top_abs_line: usize,
        all_lines: &[String],
        max_lines: usize,
    ) -> Option<StickyCommandInfo> {
        if viewport_top_abs_line == 0 || max_lines == 0 {
            return None;
        }
        let max_lines = max_lines.min(5);

        let build = |rec: &ShellExecutionRecord, prompt_line: usize| -> Option<StickyCommandInfo> {
            let mut display_lines = Vec::new();
            if !rec.command_line.trim().is_empty() {
                for l in rec.command_line.lines().take(max_lines) {
                    display_lines.push(l.to_string());
                }
            } else if let Some(text) = all_lines.get(prompt_line) {
                let trimmed = text.trim_end();
                if !trimmed.is_empty() {
                    display_lines.push(trimmed.to_string());
                }
            }
            if display_lines.is_empty() {
                return None;
            }
            Some(StickyCommandInfo {
                prompt_start_line: prompt_line,
                command_line: if rec.command_line.is_empty() {
                    display_lines.join("\n")
                } else {
                    rec.command_line.clone()
                },
                display_lines,
                decoration: rec.decoration,
                exit_code: rec.exit_code,
            })
        };

        // Check active in-progress command first.
        if let Some(cur) = &self.current_command {
            if let Some(prompt_line) = cur.anchor_line() {
                if prompt_line < viewport_top_abs_line {
                    return build(cur, prompt_line);
                }
            }
        }

        // Otherwise check the latest completed command whose output spans past `viewport_top_abs_line`.
        for rec in self.executions.iter().rev() {
            let Some(prompt_line) = rec.anchor_line() else {
                continue;
            };
            let end_line = rec.end_line.unwrap_or(prompt_line);
            if prompt_line < viewport_top_abs_line && end_line >= viewport_top_abs_line {
                return build(rec, prompt_line);
            }
        }

        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Ground,
    Esc,
    OscPayload,
    OscEsc,
}

/// Incremental byte parser extracting `OSC 633` and `OSC 8` events while capturing plain text
/// segments between `CommandExecuted` and `CommandFinished`.
#[derive(Debug, Clone)]
pub struct Osc633Parser {
    state: ParserState,
    osc_buf: Vec<u8>,
}

impl Default for Osc633Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Osc633Parser {
    const MAX_OSC_LEN: usize = 16 * 1024;

    pub fn new() -> Self {
        Self {
            state: ParserState::Ground,
            osc_buf: Vec::new(),
        }
    }

    pub fn feed_bytes(
        &mut self,
        bytes: &[u8],
        state: &mut TerminalShellIntegrationState,
    ) {
        self.feed_bytes_with_line(bytes, state, None);
    }

    /// Feed bytes while tracking approximate absolute cursor line increments on `\n`,
    /// associating each OSC 633 marker with its exact buffer line index.
    pub fn feed_bytes_with_line(
        &mut self,
        bytes: &[u8],
        state: &mut TerminalShellIntegrationState,
        starting_abs_line: Option<usize>,
    ) {
        let mut cur_line = starting_abs_line;
        let mut plain_buf: Vec<u8> = Vec::new();
        for &b in bytes {
            match self.state {
                ParserState::Ground => {
                    if b == 0x1B {
                        self.state = ParserState::Esc;
                    } else {
                        if b == b'\n' {
                            if let Some(ref mut ln) = cur_line {
                                *ln = ln.saturating_add(1);
                            }
                        }
                        if state.current_command.is_some() {
                            plain_buf.push(b);
                        }
                    }
                }
                ParserState::Esc => {
                    if b == b']' {
                        if !plain_buf.is_empty() {
                            state.append_output_text(&String::from_utf8_lossy(&plain_buf));
                            plain_buf.clear();
                        }
                        self.osc_buf.clear();
                        self.state = ParserState::OscPayload;
                    } else {
                        if state.current_command.is_some() {
                            plain_buf.push(0x1B);
                            plain_buf.push(b);
                        }
                        self.state = ParserState::Ground;
                    }
                }
                ParserState::OscPayload => {
                    if b == 0x07 {
                        let raw = std::mem::take(&mut self.osc_buf);
                        self.state = ParserState::Ground;
                        dispatch_osc_raw(&raw, state, cur_line);
                    } else if b == 0x1B {
                        self.state = ParserState::OscEsc;
                    } else if self.osc_buf.len() < Self::MAX_OSC_LEN {
                        self.osc_buf.push(b);
                    }
                }
                ParserState::OscEsc => {
                    if b == b'\\' {
                        let raw = std::mem::take(&mut self.osc_buf);
                        self.state = ParserState::Ground;
                        dispatch_osc_raw(&raw, state, cur_line);
                    } else if b == b']' {
                        // Interrupted by a new OSC sequence.
                        self.osc_buf.clear();
                        self.state = ParserState::OscPayload;
                    } else {
                        self.state = ParserState::OscPayload;
                    }
                }
            }
        }
        if !plain_buf.is_empty() {
            state.append_output_text(&String::from_utf8_lossy(&plain_buf));
        }
    }
}

fn dispatch_osc_raw(
    raw: &[u8],
    state: &mut TerminalShellIntegrationState,
    abs_line: Option<usize>,
) {
    let Ok(payload) = std::str::from_utf8(raw) else {
        return;
    };
    if let Some(seq) = parse_osc633_payload(payload) {
        let (event, nonce) = match seq {
            Osc633Sequence::PromptStart => (ShellIntegrationEvent::PromptStart, None),
            Osc633Sequence::CommandStart => (ShellIntegrationEvent::CommandStart, None),
            Osc633Sequence::CommandExecuted => (ShellIntegrationEvent::CommandExecuted, None),
            Osc633Sequence::CommandFinished { exit_code } => {
                (ShellIntegrationEvent::CommandFinished { exit_code }, None)
            }
            Osc633Sequence::CommandLine {
                command_line,
                nonce,
            } => (ShellIntegrationEvent::CommandLine { command_line }, nonce),
            Osc633Sequence::ContinuationStart => (ShellIntegrationEvent::ContinuationStart, None),
            Osc633Sequence::ContinuationEnd => (ShellIntegrationEvent::ContinuationEnd, None),
            Osc633Sequence::RightPromptStart => (ShellIntegrationEvent::RightPromptStart, None),
            Osc633Sequence::RightPromptEnd => (ShellIntegrationEvent::RightPromptEnd, None),
            Osc633Sequence::Property { name, value } => {
                (ShellIntegrationEvent::Property { name, value }, None)
            }
        };
        state.apply_event_at_line(event, abs_line, nonce);
    } else if let Some(osc8) = parse_osc8_payload(payload) {
        state.apply_osc8(osc8);
    }
}

// -----------------------------------------------------------------------------
// Automatic Shell Integration Script Generation & Injection (bash/zsh/pwsh/fish)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IntegrationShell {
    Bash,
    Zsh,
    Pwsh,
    Fish,
}

impl IntegrationShell {
    /// Parse a CLI shell selector name (supports Phase 8 `--locate-shell-integration-path`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "pwsh" | "powershell" => Some(Self::Pwsh),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }

    /// Detect shell kind from an executable path or program name.
    pub fn from_shell_path(shell: &str) -> Option<Self> {
        let file_name = shell
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(shell)
            .to_ascii_lowercase();
        let stem = file_name.strip_suffix(".exe").unwrap_or(&file_name);
        match stem {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "pwsh" | "powershell" => Some(Self::Pwsh),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }

    pub const fn script_filename(self) -> &'static str {
        match self {
            Self::Bash => "shellIntegration-bash.sh",
            Self::Zsh => "shellIntegration-rc.zsh",
            Self::Pwsh => "shellIntegration.ps1",
            Self::Fish => "shellIntegration.fish",
        }
    }
}

/// Configuration for automatic OSC 633 shell integration injection
/// (`terminal.integrated.shellIntegration.enabled`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellIntegrationConfig {
    pub enabled: bool,
    #[serde(default)]
    pub script_dir: Option<PathBuf>,
    #[serde(default)]
    pub nonce: Option<String>,
}

impl Default for ShellIntegrationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            script_dir: None,
            nonce: None,
        }
    }
}

/// Resulting arguments & environment mutations for launching a shell with integration injected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellIntegrationLaunch {
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub injected_shell: Option<IntegrationShell>,
    pub script_path: Option<PathBuf>,
}

pub const BASH_INTEGRATION_SCRIPT: &str = r#"# RustCode bash shell integration (OSC 633)
if [ -n "$VSCODE_SHELL_INTEGRATION_LOADED" ]; then
  return 0 2>/dev/null || true
fi
export VSCODE_SHELL_INTEGRATION=1
export VSCODE_SHELL_INTEGRATION_LOADED=1

# Source user rc file when launched via --init-file
if [ -n "$RUSTCODE_SHELL_LOGIN" ]; then
  unset RUSTCODE_SHELL_LOGIN
  if [ -r /etc/profile ]; then . /etc/profile; fi
  if [ -r "$HOME/.bash_profile" ]; then . "$HOME/.bash_profile"
  elif [ -r "$HOME/.bash_login" ]; then . "$HOME/.bash_login"
  elif [ -r "$HOME/.profile" ]; then . "$HOME/.profile"
  fi
elif [ -r "$HOME/.bashrc" ]; then
  . "$HOME/.bashrc"
fi

__vsc_escape_value() {
  local LC_ALL=C str="$1" out="" i ch
  for (( i = 0; i < ${#str}; i++ )); do
    ch="${str:i:1}"
    case "$ch" in
      '\') out+='\\' ;;
      ';') out+='\x3b' ;;
      $'\n') out+='\x0a' ;;
      $'\r') out+='\x0d' ;;
      *) out+="$ch" ;;
    esac
  done
  printf '%s' "$out"
}

__vsc_in_command_execution="0"
__vsc_current_command=""

__vsc_preexec() {
  case "$BASH_COMMAND" in
    __vsc_prompt_cmd|__vsc_prompt_cmd\ *) return ;;
  esac
  if [ "$__vsc_in_command_execution" = "0" ]; then
    __vsc_in_command_execution="1"
    __vsc_current_command="$BASH_COMMAND"
    local escaped
    escaped="$(__vsc_escape_value "$__vsc_current_command")"
    if [ -n "$VSCODE_NONCE" ]; then
      printf '\033]633;E;%s;%s\007' "$escaped" "$VSCODE_NONCE"
    else
      printf '\033]633;E;%s\007' "$escaped"
    fi
    printf '\033]633;C\007'
  fi
}

__vsc_prompt_cmd() {
  local __vsc_status="$?"
  if [ "$__vsc_in_command_execution" = "1" ]; then
    printf '\033]633;D;%s\007' "$__vsc_status"
    __vsc_in_command_execution="0"
  else
    printf '\033]633;D\007'
  fi
  printf '\033]633;P;Cwd=%s\007' "$(__vsc_escape_value "$PWD")"
}

if [[ "$PS1" != *"633;B"* ]]; then
  PS1="\[$(printf '\033]633;A\007')\]${PS1}\[$(printf '\033]633;B\007')\]"
fi
if [ -n "$PROMPT_COMMAND" ]; then
  PROMPT_COMMAND="__vsc_prompt_cmd; $PROMPT_COMMAND"
else
  PROMPT_COMMAND="__vsc_prompt_cmd"
fi
trap '__vsc_preexec' DEBUG
"#;

pub const ZSH_INTEGRATION_SCRIPT: &str = r#"# RustCode zsh shell integration (OSC 633)
if [[ -n "$VSCODE_SHELL_INTEGRATION_LOADED" ]]; then
  return 0
fi
export VSCODE_SHELL_INTEGRATION=1
export VSCODE_SHELL_INTEGRATION_LOADED=1

autoload -Uz add-zsh-hook

__vsc_escape_value() {
  local str="$1"
  str="${str//\\/\\\\}"
  str="${str//;/\\x3b}"
  str="${str//$'\n'/\\x0a}"
  str="${str//$'\r'/\\x0d}"
  builtin printf '%s' "$str"
}

__vsc_in_command_execution="0"

__vsc_preexec() {
  __vsc_in_command_execution="1"
  local escaped="$(__vsc_escape_value "$1")"
  if [[ -n "$VSCODE_NONCE" ]]; then
    builtin printf '\e]633;E;%s;%s\a' "$escaped" "$VSCODE_NONCE"
  else
    builtin printf '\e]633;E;%s\a' "$escaped"
  fi
  builtin printf '\e]633;C\a'
}

__vsc_precmd() {
  local __vsc_status="$?"
  if [[ "$__vsc_in_command_execution" == "1" ]]; then
    builtin printf '\e]633;D;%s\a' "$__vsc_status"
    __vsc_in_command_execution="0"
  else
    builtin printf '\e]633;D\a'
  fi
  builtin printf '\e]633;P;Cwd=%s\a' "$(__vsc_escape_value "$PWD")"
}

if [[ "$PROMPT" != *"633;B"* ]]; then
  PROMPT=$'%{\e]633;A\a%}'"${PROMPT}"$'%{\e]633;B\a%}'
fi
add-zsh-hook precmd __vsc_precmd
add-zsh-hook preexec __vsc_preexec
"#;

const ZSH_ZDOTDIR_ZSHENV: &str = r#"if [[ -n "$USER_ZDOTDIR" && -r "$USER_ZDOTDIR/.zshenv" ]]; then
  ZDOTDIR="$USER_ZDOTDIR" source "$USER_ZDOTDIR/.zshenv"
fi
"#;

const ZSH_ZDOTDIR_ZPROFILE: &str = r#"if [[ -n "$USER_ZDOTDIR" && -r "$USER_ZDOTDIR/.zprofile" ]]; then
  ZDOTDIR="$USER_ZDOTDIR" source "$USER_ZDOTDIR/.zprofile"
fi
"#;

const ZSH_ZDOTDIR_ZSHRC: &str = r#"if [[ -n "$USER_ZDOTDIR" ]]; then
  ZDOTDIR="$USER_ZDOTDIR"
  if [[ -r "$USER_ZDOTDIR/.zshrc" ]]; then
    source "$USER_ZDOTDIR/.zshrc"
  fi
fi
if [[ -n "$RUSTCODE_ZSH_INTEGRATION_SCRIPT" && -r "$RUSTCODE_ZSH_INTEGRATION_SCRIPT" ]]; then
  source "$RUSTCODE_ZSH_INTEGRATION_SCRIPT"
fi
"#;

const ZSH_ZDOTDIR_ZLOGIN: &str = r#"if [[ -n "$USER_ZDOTDIR" && -r "$USER_ZDOTDIR/.zlogin" ]]; then
  ZDOTDIR="$USER_ZDOTDIR" source "$USER_ZDOTDIR/.zlogin"
fi
"#;

pub const PWSH_INTEGRATION_SCRIPT: &str = r#"# RustCode PowerShell shell integration (OSC 633)
if ($Global:__RustCodeShellIntegrationLoaded) { return }
$Global:__RustCodeShellIntegrationLoaded = $true
$env:VSCODE_SHELL_INTEGRATION = "1"

function Global:__VSCode-Escape-Value([string]$value) {
    if ($null -eq $value) { return "" }
    $sb = [System.Text.StringBuilder]::new($value.Length)
    foreach ($ch in $value.ToCharArray()) {
        switch ($ch) {
            '\'  { [void]$sb.Append('\\') }
            ';'  { [void]$sb.Append('\x3b') }
            "`n" { [void]$sb.Append('\x0a') }
            "`r" { [void]$sb.Append('\x0d') }
            default { [void]$sb.Append($ch) }
        }
    }
    return $sb.ToString()
}

$Global:__RustCodeOrigPrompt = $function:prompt
$Global:__RustCodeLastHistoryId = -1

function Global:prompt {
    $lastSuccess = $?
    $lastExit = $global:LASTEXITCODE
    $esc = [char]0x1b
    $bel = [char]0x07
    $out = ""

    $hist = Get-History -Count 1 -ErrorAction SilentlyContinue
    if ($null -ne $hist -and $hist.Id -ne $Global:__RustCodeLastHistoryId) {
        $Global:__RustCodeLastHistoryId = $hist.Id
        $code = if ($lastSuccess) { 0 } elseif ($null -ne $lastExit -and $lastExit -ne 0) { $lastExit } else { 1 }
        $out += "${esc}]633;D;${code}${bel}"
    } else {
        $out += "${esc}]633;D${bel}"
    }

    $cwd = __VSCode-Escape-Value $ExecutionContext.SessionState.Path.CurrentLocation.ProviderPath
    $out += "${esc}]633;P;Cwd=${cwd}${bel}"
    $out += "${esc}]633;A${bel}"
    if ($null -ne $Global:__RustCodeOrigPrompt) {
        $out += (& $Global:__RustCodeOrigPrompt)
    } else {
        $out += "PS $($executionContext.SessionState.Path.CurrentLocation)> "
    }
    $out += "${esc}]633;B${bel}"
    return $out
}

if (Get-Command PSConsoleHostReadLine -ErrorAction SilentlyContinue) {
    $Global:__RustCodeOrigReadLine = $function:PSConsoleHostReadLine
    function Global:PSConsoleHostReadLine {
        $line = & $Global:__RustCodeOrigReadLine
        $esc = [char]0x1b
        $bel = [char]0x07
        $escaped = __VSCode-Escape-Value $line
        if ($env:VSCODE_NONCE) {
            [Console]::Write("${esc}]633;E;${escaped};$($env:VSCODE_NONCE)${bel}")
        } else {
            [Console]::Write("${esc}]633;E;${escaped}${bel}")
        }
        [Console]::Write("${esc}]633;C${bel}")
        return $line
    }
}
"#;

pub const FISH_INTEGRATION_SCRIPT: &str = r#"# RustCode fish shell integration (OSC 633)
status --is-interactive; or return
if set -q VSCODE_SHELL_INTEGRATION_LOADED
    return
end
set -gx VSCODE_SHELL_INTEGRATION 1
set -g VSCODE_SHELL_INTEGRATION_LOADED 1

function __vsc_escape_value
    string replace -a '\\' '\\\\' -- $argv[1] | string replace -a ';' '\\x3b' | string replace -a \n '\\x0a' | string replace -a \r '\\x0d'
end

function __vsc_cmd_preexec --on-event fish_preexec
    set -g __vsc_in_command_execution 1
    set -l escaped (__vsc_escape_value "$argv[1]")
    if set -q VSCODE_NONCE; and test -n "$VSCODE_NONCE"
        printf '\e]633;E;%s;%s\a' "$escaped" "$VSCODE_NONCE"
    else
        printf '\e]633;E;%s\a' "$escaped"
    end
    printf '\e]633;C\a'
end

function __vsc_cmd_postexec --on-event fish_postexec
    set -l last_status $status
    if set -q __vsc_in_command_execution
        printf '\e]633;D;%s\a' "$last_status"
        set -e __vsc_in_command_execution
    end
end

function __vsc_prompt_hook --on-event fish_prompt
    if set -q __vsc_in_command_execution
        printf '\e]633;D\a'
        set -e __vsc_in_command_execution
    end
    printf '\e]633;P;Cwd=%s\a' (__vsc_escape_value "$PWD")
    printf '\e]633;A\a'
    printf '\e]633;B\a'
end
"#;

/// Return the embedded OSC 633 shell integration script text for `shell`.
pub const fn shell_integration_script_content(shell: IntegrationShell) -> &'static str {
    match shell {
        IntegrationShell::Bash => BASH_INTEGRATION_SCRIPT,
        IntegrationShell::Zsh => ZSH_INTEGRATION_SCRIPT,
        IntegrationShell::Pwsh => PWSH_INTEGRATION_SCRIPT,
        IntegrationShell::Fish => FISH_INTEGRATION_SCRIPT,
    }
}

fn default_integration_dir() -> PathBuf {
    std::env::temp_dir().join("rustcode-shell-integration")
}

fn write_if_changed(path: &Path, content: &str) -> Result<(), String> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == content {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create shell integration dir: {e}"))?;
    }
    std::fs::write(path, content.as_bytes())
        .map_err(|e| format!("Failed to write shell integration script '{}': {e}", path.display()))
}

/// Materialize (idempotently) and return the path to the shell integration script for `shell`.
/// Used both by automatic PTY shell injection and by Phase 8 `--locate-shell-integration-path`.
pub fn locate_shell_integration_path(
    shell: IntegrationShell,
    base_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let dir = base_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(default_integration_dir);
    let path = dir.join(shell.script_filename());
    write_if_changed(&path, shell_integration_script_content(shell))?;
    Ok(path)
}

/// Convenience helper for CLI `--locate-shell-integration-path <shell>`.
pub fn locate_shell_integration_path_by_name(
    shell_name: &str,
    base_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let shell = IntegrationShell::from_name(shell_name).ok_or_else(|| {
        format!(
            "Unsupported shell '{shell_name}' (supported: bash, zsh, pwsh, fish)"
        )
    })?;
    locate_shell_integration_path(shell, base_dir)
}

fn args_prevent_injection(shell: IntegrationShell, args: &[String]) -> bool {
    for arg in args {
        let low = arg.to_ascii_lowercase();
        match shell {
            IntegrationShell::Bash => {
                if matches!(
                    low.as_str(),
                    "-c" | "--init-file" | "--rcfile" | "--norc" | "--noprofile" | "--version" | "--help"
                ) {
                    return true;
                }
            }
            IntegrationShell::Zsh => {
                if matches!(low.as_str(), "-c" | "-f" | "--no-rcs" | "--version" | "--help") {
                    return true;
                }
            }
            IntegrationShell::Pwsh => {
                if matches!(
                    low.as_str(),
                    "-c" | "-command" | "-file" | "-f" | "-encodedcommand" | "-noninteractive" | "-version" | "-help"
                ) {
                    return true;
                }
            }
            IntegrationShell::Fish => {
                if matches!(
                    low.as_str(),
                    "-c" | "--command" | "--no-config" | "--version" | "--help"
                ) {
                    return true;
                }
            }
        }
    }
    false
}

/// Prepare shell invocation arguments and environment variables to automatically inject OSC 633
/// shell integration scripts when `config.enabled` is `true` and the shell is interactive and supported.
pub fn prepare_shell_integration_launch(
    shell: &str,
    existing_args: &[String],
    base_env: &BTreeMap<String, String>,
    config: &ShellIntegrationConfig,
) -> ShellIntegrationLaunch {
    let mut env = base_env.clone();
    let args = existing_args.to_vec();

    if !config.enabled {
        return ShellIntegrationLaunch {
            args,
            env,
            injected_shell: None,
            script_path: None,
        };
    }

    let Some(kind) = IntegrationShell::from_shell_path(shell) else {
        return ShellIntegrationLaunch {
            args,
            env,
            injected_shell: None,
            script_path: None,
        };
    };

    if args_prevent_injection(kind, existing_args) {
        return ShellIntegrationLaunch {
            args,
            env,
            injected_shell: None,
            script_path: None,
        };
    }

    let base_dir = config.script_dir.as_deref();
    let Ok(script_path) = locate_shell_integration_path(kind, base_dir) else {
        return ShellIntegrationLaunch {
            args,
            env,
            injected_shell: None,
            script_path: None,
        };
    };

    env.insert("TERM_PROGRAM".to_string(), "rustcode".to_string());
    env.insert("VSCODE_INJECTION".to_string(), "1".to_string());
    env.insert("RUSTCODE_SHELL_INTEGRATION".to_string(), "1".to_string());
    if let Some(ref nonce) = config.nonce {
        if !nonce.is_empty() {
            env.insert("VSCODE_NONCE".to_string(), nonce.clone());
        }
    }

    let mut new_args = Vec::new();
    match kind {
        IntegrationShell::Bash => {
            let mut is_login = false;
            for a in existing_args {
                if a == "-l" || a == "--login" {
                    is_login = true;
                } else {
                    new_args.push(a.clone());
                }
            }
            if is_login {
                env.insert("RUSTCODE_SHELL_LOGIN".to_string(), "1".to_string());
            }
            let init_path = script_path.to_string_lossy().replace('\\', "/");
            new_args.insert(0, init_path);
            new_args.insert(0, "--init-file".to_string());
        }
        IntegrationShell::Zsh => {
            let zdotdir = script_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("zsh-zdotdir");
            let write_ok = write_if_changed(&zdotdir.join(".zshenv"), ZSH_ZDOTDIR_ZSHENV).is_ok()
                && write_if_changed(&zdotdir.join(".zprofile"), ZSH_ZDOTDIR_ZPROFILE).is_ok()
                && write_if_changed(&zdotdir.join(".zshrc"), ZSH_ZDOTDIR_ZSHRC).is_ok()
                && write_if_changed(&zdotdir.join(".zlogin"), ZSH_ZDOTDIR_ZLOGIN).is_ok();
            if write_ok {
                if let Some(user_zdot) = env
                    .get("ZDOTDIR")
                    .cloned()
                    .or_else(|| std::env::var("ZDOTDIR").ok())
                    .or_else(|| std::env::var("HOME").ok())
                {
                    env.insert("USER_ZDOTDIR".to_string(), user_zdot);
                }
                env.insert(
                    "ZDOTDIR".to_string(),
                    zdotdir.to_string_lossy().into_owned(),
                );
                env.insert(
                    "RUSTCODE_ZSH_INTEGRATION_SCRIPT".to_string(),
                    script_path.to_string_lossy().into_owned(),
                );
            }
            new_args.extend(existing_args.iter().cloned());
        }
        IntegrationShell::Pwsh => {
            let escaped_ps = script_path.to_string_lossy().replace('\'', "''");
            new_args.extend(existing_args.iter().cloned());
            if !new_args.iter().any(|a| a.eq_ignore_ascii_case("-NoExit")) {
                new_args.push("-NoExit".to_string());
            }
            new_args.push("-Command".to_string());
            new_args.push(format!("try {{ . '{escaped_ps}' }} catch {{}}"));
        }
        IntegrationShell::Fish => {
            let fish_data = script_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("fish-xdg");
            let vendor_file = fish_data
                .join("fish")
                .join("vendor_conf.d")
                .join("shellIntegration.fish");
            if write_if_changed(&vendor_file, FISH_INTEGRATION_SCRIPT).is_ok() {
                let prev = env
                    .get("XDG_DATA_DIRS")
                    .cloned()
                    .or_else(|| std::env::var("XDG_DATA_DIRS").ok())
                    .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
                let fish_root = fish_data.to_string_lossy();
                env.insert("XDG_DATA_DIRS".to_string(), format!("{fish_root}:{prev}"));
            }
            new_args.extend(existing_args.iter().cloned());
        }
    }

    ShellIntegrationLaunch {
        args: new_args,
        env,
        injected_shell: Some(kind),
        script_path: Some(script_path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(1);

    fn fresh_temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "rustcode_si_{label}_{}_{id}",
            std::process::id()
        ))
    }

    #[test]
    fn test_osc633_chunked_sequences_and_execution_history() {
        let mut parser = Osc633Parser::new();
        let mut state = TerminalShellIntegrationState::default();

        // Feed across arbitrary chunk boundaries using both BEL and ST terminators
        let stream = concat!(
            "\x1b]633;A\x07",
            "user@host$ ",
            "\x1b]633;P;Cwd=/workspace/app\x1b\\",
            "\x1b]633;B\x07",
            "\x1b]633;E;cargo test\\x3b echo ok\x07",
            "\x1b]633;C\x07",
            "running 12 tests\n",
            "\x1b]633;D;0\x1b\\",
        );

        for chunk in stream.as_bytes().chunks(5) {
            parser.feed_bytes(chunk, &mut state);
        }

        assert!(state.active);
        assert_eq!(state.cwd.as_deref(), Some("/workspace/app"));
        assert!(state.current_command.is_none());
        assert_eq!(state.executions.len(), 1);
        let rec = &state.executions[0];
        assert_eq!(rec.command_line, "cargo test; echo ok");
        assert_eq!(rec.cwd.as_deref(), Some("/workspace/app"));
        assert_eq!(rec.exit_code, Some(0));
        assert_eq!(rec.decoration, CommandDecorationState::Success);
        assert!(!rec.in_progress);
        assert!(rec.output.contains("running 12 tests"));

        let events = state.drain_events();
        assert_eq!(events.len(), 6);
        assert!(matches!(
            events.last(),
            Some(ShellIntegrationEvent::CommandFinished { exit_code: Some(0) })
        ));
    }

    #[test]
    fn test_command_navigation_sticky_scroll_and_quick_fixes() {
        let mut parser = Osc633Parser::new();
        let mut state = TerminalShellIntegrationState::default();

        let stream = concat!(
            "\x1b]633;A\x07$ \x1b]633;B\x07\x1b]633;E;echo one\x07\x1b]633;C\x07one\n\x1b]633;D;0\x07",
            "\x1b]633;A\x07$ \x1b]633;B\x07\x1b]633;E;git push\x07\x1b]633;C\x07line1\nline2\nline3\n",
            "fatal: The current branch main has no upstream branch.\n",
            "    git push --set-upstream origin main\n",
            "\x1b]633;D;128\x07",
            "\x1b]633;A\x07$ \x1b]633;B\x07",
        );
        parser.feed_bytes_with_line(stream.as_bytes(), &mut state, Some(0));

        let prompts = state.command_prompt_lines();
        assert_eq!(prompts, vec![0, 1, 6]);
        assert_eq!(state.previous_command_line(6), Some(1));
        assert_eq!(state.previous_command_line(1), Some(0));
        assert_eq!(state.previous_command_line(0), None);
        assert_eq!(state.next_command_line(0), Some(1));
        assert_eq!(state.next_command_line(1), Some(6));

        let sticky = state
            .sticky_command_for_viewport(3, &[], 2)
            .expect("sticky command active while viewing line 3 of git push output");
        assert_eq!(sticky.prompt_start_line, 1);
        assert_eq!(sticky.command_line, "git push");
        assert_eq!(sticky.decoration, CommandDecorationState::Error);
        assert_eq!(sticky.exit_code, Some(128));

        let (_, fixes) = state.last_failed_quick_fixes().expect("quick fixes attached");
        assert_eq!(fixes[0].command, "git push --set-upstream origin main");
    }

    #[test]
    fn test_shell_integration_script_generation_injection_and_opt_out() {
        let dir = fresh_temp_dir("inject");
        let cfg = ShellIntegrationConfig {
            enabled: true,
            script_dir: Some(dir.clone()),
            nonce: Some("abc123".to_string()),
        };

        for (shell_name, shell_path, marker) in [
            ("bash", "/bin/bash", "--init-file"),
            ("zsh", "/bin/zsh", "633;A"),
            ("pwsh", r"C:\Program Files\PowerShell\7\pwsh.exe", "-NoExit"),
            ("fish", "/usr/bin/fish", "fish_preexec"),
        ] {
            let located = locate_shell_integration_path_by_name(shell_name, Some(&dir)).unwrap();
            assert!(located.is_file(), "script for {shell_name} should exist");
            let text = std::fs::read_to_string(&located).unwrap();
            assert!(text.contains("633;A") && text.contains("633;B") && text.contains("633;C") && text.contains("633;D"));

            let launch = prepare_shell_integration_launch(shell_path, &[], &BTreeMap::new(), &cfg);
            assert!(launch.injected_shell.is_some());
            assert_eq!(launch.env.get("VSCODE_NONCE").map(String::as_str), Some("abc123"));
            match shell_name {
                "bash" | "pwsh" => assert!(launch.args.iter().any(|a| a == marker)),
                "zsh" => assert!(launch.env.contains_key("ZDOTDIR")),
                "fish" => assert!(launch.env.contains_key("XDG_DATA_DIRS")),
                _ => unreachable!(),
            }
        }

        // Opt-out disables injection completely
        let disabled = ShellIntegrationConfig {
            enabled: false,
            script_dir: Some(dir.clone()),
            nonce: None,
        };
        let noop = prepare_shell_integration_launch("/bin/bash", &[], &BTreeMap::new(), &disabled);
        assert!(noop.injected_shell.is_none());
        assert!(noop.args.is_empty());
        assert!(noop.env.is_empty());

        // Non-interactive invocation (-c) skips injection
        let non_interactive = prepare_shell_integration_launch(
            "/bin/bash",
            &["-c".to_string(), "echo hi".to_string()],
            &BTreeMap::new(),
            &cfg,
        );
        assert!(non_interactive.injected_shell.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_osc633_nonce_rejects_omitted_and_mismatched_and_scripts_syntax() {
        let mut parser = Osc633Parser::new();
        let mut state = TerminalShellIntegrationState {
            expected_nonce: Some("secret-nonce".to_string()),
            ..Default::default()
        };

        // Omitted nonce must be rejected when expected_nonce is set
        parser.feed_bytes(b"\x1b]633;E;spoofed_no_nonce\x07\x1b]633;C\x07\x1b]633;D;0\x07", &mut state);
        assert_eq!(state.executions.len(), 1);
        assert_eq!(state.executions[0].command_line, "");

        // Mismatched nonce must also be rejected
        parser.feed_bytes(b"\x1b]633;E;spoofed_bad;wrong\x07\x1b]633;C\x07\x1b]633;D;0\x07", &mut state);
        assert_eq!(state.executions.len(), 2);
        assert_eq!(state.executions[1].command_line, "");

        // Exact matching nonce is accepted
        parser.feed_bytes(b"\x1b]633;E;real cmd;secret-nonce\x07\x1b]633;C\x07\x1b]633;D;0\x07", &mut state);
        assert_eq!(state.executions.len(), 3);
        assert_eq!(state.executions[2].command_line, "real cmd");

        // Bash single-quote escaping, DEBUG trap prompt-cmd guard, and single 633;A emission
        assert!(BASH_INTEGRATION_SCRIPT.contains(r#"'\') out+='\\'"#));
        assert!(BASH_INTEGRATION_SCRIPT.contains(r#"';') out+='\x3b'"#));
        assert!(BASH_INTEGRATION_SCRIPT.contains("__vsc_prompt_cmd|__vsc_prompt_cmd"));
        assert_eq!(BASH_INTEGRATION_SCRIPT.matches("633;A").count(), 1);

        // Zsh must not assign read-only `local status` and emits single 633;A via PROMPT
        assert!(!ZSH_INTEGRATION_SCRIPT.contains("local status="));
        assert!(ZSH_INTEGRATION_SCRIPT.contains("local __vsc_status="));
        assert_eq!(ZSH_INTEGRATION_SCRIPT.matches("633;A").count(), 1);
    }
}
