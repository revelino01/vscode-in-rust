//! `rustcode-terminal` — Integrated Terminal Management.
//!
//! Manages terminal sessions, PTY backends (`HeadlessPtyBackend`, `PortablePtyBackend`),
//! `alacritty_terminal` VT100/xterm grid emulation, and split/tab views.

pub mod grid;
pub mod osc633_engine;
pub mod osc633_terminal;
pub mod profiles;
pub mod pty;
pub mod quick_fix;
pub mod selection;
pub mod session_store;
pub mod shell_integration;
pub mod suggest;

pub use grid::{
    TerminalCell, TerminalCellGrid, TerminalColorPalette, TerminalGridSnapshot, TerminalOsc8Span,
};
pub use osc633_engine::{
    detect_terminal_links, encode_bracketed_paste, encode_vt_key, encode_vt_mouse,
    is_safe_osc8_uri, parse_osc633_payload, parse_osc8_payload, unescape_osc633,
    DetectedTerminalLink, Osc633Sequence, Osc8HyperlinkEvent, TerminalInputModes, TerminalKey,
    TerminalKeyModifiers, TerminalLinkTarget, TerminalMouseAction, TerminalMouseButton,
    TerminalMouseProtocol,
};
pub use profiles::{
    TerminalProfile, TerminalProfilePlatform, TerminalProfileRegistry, UserTerminalProfileOverride,
};
pub use pty::{
    HeadlessPtyBackend, PortablePtyBackend, PtyBackend, PtySpawnConfig, TerminalSignal,
};
pub use quick_fix::{detect_quick_fixes, QuickFixKind, TerminalQuickFix};
pub use selection::{
    find_literal_matches, word_bounds_at, TerminalFindMatch, TerminalFindOptions,
    TerminalGridPoint, TerminalSelection, TerminalSelectionMode, DEFAULT_WORD_SEPARATORS,
};
pub use session_store::{
    LivePtySession, LiveSessionRegistry, PersistedTerminalSession, PersistedTerminalStore,
    PersistedTerminalTab, SessionRestoreReport, TerminalAppearance, TerminalLocation,
    TerminalSessionStore, DEFAULT_PERSISTED_SCROLLBACK, HISTORY_RESTORED_MARKER, SESSION_STORE_VERSION,
};
pub use shell_integration::{
    locate_shell_integration_path, locate_shell_integration_path_by_name,
    prepare_shell_integration_launch, shell_integration_script_content, CommandDecorationInfo,
    CommandDecorationState, IntegrationShell, Osc633Parser, ShellExecutionRecord,
    ShellIntegrationConfig, ShellIntegrationEvent, ShellIntegrationLaunch, StickyCommandInfo,
    TerminalShellIntegrationState,
};
pub use suggest::{
    analyze_suggest_token, compute_suggestions, TerminalSuggestItem, TerminalSuggestKind,
    TerminalSuggestState,
};

use parking_lot::Mutex as FastMutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub const DEFAULT_MAX_SCROLLBACK: usize = 2000;
pub const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 5000;
pub const DEFAULT_TERMINAL_ROWS: u16 = 24;
pub const DEFAULT_TERMINAL_COLS: u16 = 80;

fn default_max_scrollback() -> usize {
    DEFAULT_MAX_SCROLLBACK
}

fn default_command_timeout_ms() -> u64 {
    DEFAULT_COMMAND_TIMEOUT_MS
}

fn default_rows() -> u16 {
    DEFAULT_TERMINAL_ROWS
}

fn default_cols() -> u16 {
    DEFAULT_TERMINAL_COLS
}

/// Returns the default interactive shell executable for the current operating system.
pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMSPEC")
            .ok()
            .filter(|s| !s.trim().is_empty() && Path::new(s).is_file())
            .unwrap_or_else(|| "cmd.exe".to_string())
    }
    #[cfg(not(windows))]
    {
        if let Ok(env_shell) = std::env::var("SHELL") {
            let trimmed = env_shell.trim();
            if !trimmed.is_empty() && Path::new(trimmed).is_file() {
                return trimmed.to_string();
            }
        }
        // GUI-launched macOS apps may not inherit $SHELL; zsh is the system default there.
        #[cfg(target_os = "macos")]
        if Path::new("/bin/zsh").is_file() {
            return "/bin/zsh".to_string();
        }
        "/bin/sh".to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellKind {
    Cmd,
    PowerShell,
    Posix,
}

fn shell_kind(shell_prog: &str) -> ShellKind {
    let file_name = shell_prog
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(shell_prog)
        .to_ascii_lowercase();
    match file_name.as_str() {
        "cmd" | "cmd.exe" => ShellKind::Cmd,
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => ShellKind::PowerShell,
        _ => ShellKind::Posix,
    }
}

fn find_in_path(prog: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    #[cfg(windows)]
    {
        let has_ext = Path::new(prog).extension().is_some();
        let pathext_raw =
            std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        let exts: Vec<&str> = pathext_raw
            .split(';')
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .collect();
        for dir in std::env::split_paths(&path_var) {
            if dir.join(prog).is_file() {
                return true;
            }
            if !has_ext {
                for ext in &exts {
                    if dir.join(format!("{}{}", prog, ext)).is_file() {
                        return true;
                    }
                }
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(prog).is_file() {
                return true;
            }
        }
        false
    }
}

/// Resolve a user-configured shell (or the platform default when empty) to an executable.
pub fn resolve_shell_program(shell: &str) -> String {
    #[cfg(windows)]
    {
        if !shell.is_empty() {
            if shell.contains('/') || shell.contains('\\') {
                if Path::new(shell).is_file() {
                    return shell.to_string();
                }
            } else if find_in_path(shell) {
                return shell.to_string();
            }
        }
        default_shell()
    }
    #[cfg(not(windows))]
    {
        if !shell.is_empty() {
            if shell.contains('/') {
                if Path::new(shell).is_file() {
                    return shell.to_string();
                }
            } else if find_in_path(shell) {
                return shell.to_string();
            }
        } else if let Ok(env_shell) = std::env::var("SHELL") {
            let trimmed = env_shell.trim();
            if !trimmed.is_empty() && Path::new(trimmed).is_file() {
                return trimmed.to_string();
            }
        }
        if Path::new("/bin/sh").exists() {
            "/bin/sh".to_string()
        } else if Path::new("/system/bin/sh").exists() {
            "/system/bin/sh".to_string()
        } else {
            "sh".to_string()
        }
    }
}

#[cfg(windows)]
pub(crate) fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    use std::path::Prefix;
    let mut comps = path.components();
    let Some(Component::Prefix(prefix_comp)) = comps.next() else {
        return path;
    };
    let rest: PathBuf = comps.collect();
    match prefix_comp.kind() {
        Prefix::VerbatimDisk(drive) => {
            let mut out =
                std::ffi::OsString::from(format!("{}:", (drive as char).to_ascii_uppercase()));
            out.push(rest.as_os_str());
            PathBuf::from(out)
        }
        Prefix::VerbatimUNC(server, share) => {
            let mut out = std::ffi::OsString::from(r"\\");
            out.push(server);
            out.push(r"\");
            out.push(share);
            out.push(rest.as_os_str());
            PathBuf::from(out)
        }
        _ => path,
    }
}

#[cfg(not(windows))]
pub(crate) fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

fn build_shell_command(shell_prog: &str, trimmed: &str) -> Command {
    let mut command = Command::new(shell_prog);
    match shell_kind(shell_prog) {
        ShellKind::Cmd => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                // cmd.exe stops parsing /C at the first CR/LF, so join multiline commands with ` & `.
                let cmd_line = if trimmed.contains('\n') || trimmed.contains('\r') {
                    trimmed
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .collect::<Vec<_>>()
                        .join(" & ")
                } else {
                    trimmed.to_string()
                };
                // /D disables AutoRun registry commands; /S strips exactly the single
                // outermost quote pair we wrap around `cmd_line`, preserving internal quotes.
                command
                    .arg("/D")
                    .arg("/S")
                    .arg("/C")
                    .raw_arg(format!("\"{}\"", cmd_line));
            }
            #[cfg(not(windows))]
            {
                command.arg("/C").arg(trimmed);
            }
        }
        ShellKind::PowerShell => {
            command
                .arg("-NoProfile")
                .arg("-NonInteractive")
                .arg("-Command")
                .arg(trimmed);
        }
        ShellKind::Posix => {
            command.arg("-c").arg(trimmed);
        }
    }
    // The app has no console of its own on Windows; keep the shell from opening one.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .or_else(|| {
            let drive = std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty())?;
            let path = std::env::var_os("HOMEPATH").filter(|v| !v.is_empty())?;
            let mut combined = drive;
            combined.push(path);
            Some(PathBuf::from(combined))
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandExecutionResult {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub exited: bool,
}

/// Orientation of split panes within a single [`TerminalTab`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitOrientation {
    /// Panes laid out side-by-side (left to right), matching VS Code bottom-panel splits.
    #[default]
    Horizontal,
    /// Panes stacked top-to-bottom.
    Vertical,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalTab {
    pub id: String,
    pub pane_ids: Vec<String>,
    pub active_pane_index: usize,
    #[serde(default)]
    pub split_orientation: SplitOrientation,
    /// Fractional size of each pane in `pane_ids` (normalized to sum to `1.0`).
    #[serde(default)]
    pub split_ratios: Vec<f32>,
}

impl TerminalTab {
    pub const MIN_PANE_RATIO: f32 = 0.1;

    pub fn active_pane_id(&self) -> Option<&str> {
        self.pane_ids.get(self.active_pane_index).map(|s| s.as_str())
    }

    /// Return normalized pane ratios matching `pane_ids.len()` and summing to `1.0`.
    pub fn normalized_ratios(&self) -> Vec<f32> {
        let n = self.pane_ids.len();
        if n == 0 {
            return Vec::new();
        }
        if self.split_ratios.len() != n {
            return vec![1.0 / n as f32; n];
        }
        let cleaned: Vec<f32> = self
            .split_ratios
            .iter()
            .map(|&r| if r.is_finite() && r > 0.0 { r } else { 1.0 / n as f32 })
            .collect();
        let sum: f32 = cleaned.iter().sum();
        if sum <= 0.0 || !sum.is_finite() {
            vec![1.0 / n as f32; n]
        } else {
            cleaned.into_iter().map(|r| r / sum).collect()
        }
    }

    pub fn sync_equal_ratios(&mut self) {
        let n = self.pane_ids.len();
        self.split_ratios = if n == 0 {
            Vec::new()
        } else {
            vec![1.0 / n as f32; n]
        };
    }

    /// Adjust the divider between pane `divider_index` and `divider_index + 1` by `delta_fraction`
    /// (positive grows pane `divider_index` and shrinks `divider_index + 1`).
    pub fn resize_divider_by(&mut self, divider_index: usize, delta_fraction: f32) -> bool {
        if !delta_fraction.is_finite() || divider_index + 1 >= self.pane_ids.len() {
            return false;
        }
        let mut ratios = self.normalized_ratios();
        let pair_sum = ratios[divider_index] + ratios[divider_index + 1];
        let min_r = Self::MIN_PANE_RATIO.min(pair_sum * 0.45);
        let new_left = (ratios[divider_index] + delta_fraction).clamp(min_r, pair_sum - min_r);
        let new_right = (pair_sum - new_left).max(min_r);
        ratios[divider_index] = new_left;
        ratios[divider_index + 1] = new_right;
        self.split_ratios = ratios;
        true
    }

    /// Set the exact cumulative position (`0.0..1.0`) of the divider between `divider_index` and `divider_index + 1`.
    pub fn set_divider_position(&mut self, divider_index: usize, position_fraction: f32) -> bool {
        if !position_fraction.is_finite() || divider_index + 1 >= self.pane_ids.len() {
            return false;
        }
        let ratios = self.normalized_ratios();
        let prefix: f32 = ratios[..=divider_index].iter().sum();
        self.resize_divider_by(divider_index, position_fraction - prefix)
    }
}

#[derive(Serialize, Deserialize)]
pub struct TerminalInstance {
    pub id: String,
    pub title: String,
    pub shell: String,
    pub cwd: PathBuf,
    pub lines: Vec<String>,
    #[serde(default)]
    pub input_buffer: String,
    /// UTF-8 character offset within `input_buffer` (`0..=input_buffer.chars().count()`).
    #[serde(default)]
    pub cursor_pos: usize,
    #[serde(default)]
    pub command_history: Vec<String>,
    #[serde(default)]
    pub history_index: Option<usize>,
    #[serde(default)]
    draft_buffer: String,
    #[serde(default = "default_max_scrollback")]
    pub max_scrollback: usize,
    #[serde(default)]
    pub last_exit_code: Option<i32>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub exited: bool,
    #[serde(default = "default_command_timeout_ms")]
    pub command_timeout_ms: u64,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    #[serde(default = "default_rows")]
    pub rows: u16,
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default)]
    pub shell_args: Vec<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub custom_title: Option<String>,
    #[serde(default)]
    pub location: TerminalLocation,
    #[serde(default)]
    pub is_transient: bool,
    /// `ExtHostEnvVarManager::revision()` observed when this terminal was spawned.
    #[serde(default)]
    pub env_revision_at_spawn: u64,
    #[serde(default)]
    pub shell_integration_script_path: Option<PathBuf>,
    #[serde(skip)]
    grid: TerminalCellGrid,
    #[serde(skip)]
    last_evicted_lines: usize,
    #[serde(skip)]
    pty: Option<Arc<FastMutex<Box<dyn PtyBackend>>>>,
    #[serde(default)]
    shell_integration: TerminalShellIntegrationState,
    #[serde(skip)]
    osc633_parser: Osc633Parser,
}

impl std::fmt::Debug for TerminalInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalInstance")
            .field("id", &self.id)
            .field("title", &self.title)
            .field("shell", &self.shell)
            .field("cwd", &self.cwd)
            .field("lines_len", &self.lines.len())
            .field("exited", &self.exited)
            .field("exit_code", &self.exit_code)
            .field("rows", &self.rows)
            .field("cols", &self.cols)
            .field("has_pty", &self.pty.is_some())
            .finish()
    }
}

impl Clone for TerminalInstance {
    fn clone(&self) -> Self {
        let mut grid = TerminalCellGrid::new(self.rows, self.cols, self.max_scrollback);
        if !self.lines.is_empty() {
            let joined = self.lines.join("\r\n");
            grid.feed_bytes(joined.as_bytes());
        }
        Self {
            id: self.id.clone(),
            title: self.title.clone(),
            shell: self.shell.clone(),
            cwd: self.cwd.clone(),
            lines: self.lines.clone(),
            input_buffer: self.input_buffer.clone(),
            cursor_pos: self.cursor_pos,
            command_history: self.command_history.clone(),
            history_index: self.history_index,
            draft_buffer: self.draft_buffer.clone(),
            max_scrollback: self.max_scrollback,
            last_exit_code: self.last_exit_code,
            exit_code: self.exit_code,
            exited: self.exited,
            command_timeout_ms: self.command_timeout_ms,
            env_vars: self.env_vars.clone(),
            rows: self.rows,
            cols: self.cols,
            shell_args: self.shell_args.clone(),
            profile_id: self.profile_id.clone(),
            icon: self.icon.clone(),
            color: self.color.clone(),
            custom_title: self.custom_title.clone(),
            location: self.location,
            is_transient: self.is_transient,
            env_revision_at_spawn: self.env_revision_at_spawn,
            shell_integration_script_path: self.shell_integration_script_path.clone(),
            grid,
            last_evicted_lines: self.last_evicted_lines,
            pty: self.pty.clone(),
            shell_integration: self.shell_integration.clone(),
            osc633_parser: Osc633Parser::new(),
        }
    }
}

fn byte_index_at_char(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn strip_matching_quotes(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn has_shell_meta(cmd: &str) -> bool {
    cmd.contains('&')
        || cmd.contains("||")
        || cmd.contains(';')
        || cmd.contains('|')
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains('`')
        || cmd.contains('$')
        || cmd.contains('\n')
}

/// Windows consoles title themselves with the full executable path
/// (`C:\WINDOWS\system32\cmd.exe`, `Administrator: ...\pwsh.exe`). VS Code names such tabs by
/// the process (`cmd`, `pwsh`), so keep only the executable's name.
fn short_process_title(title: &str) -> String {
    let trimmed = title.trim();
    if !trimmed.to_ascii_lowercase().ends_with(".exe") {
        return title.to_string();
    }
    let file = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .rsplit(": ")
        .next()
        .unwrap_or(trimmed);
    let name = &file[..file.len() - 4];
    if name.is_empty() {
        title.to_string()
    } else {
        name.to_string()
    }
}

impl TerminalInstance {
    pub fn new(id: &str, title: &str, shell: &str, cwd: PathBuf) -> Self {
        Self {
            id: id.to_string(),
            title: title.to_string(),
            shell: shell.to_string(),
            cwd,
            lines: Vec::new(),
            input_buffer: String::new(),
            cursor_pos: 0,
            command_history: Vec::new(),
            history_index: None,
            draft_buffer: String::new(),
            max_scrollback: DEFAULT_MAX_SCROLLBACK,
            last_exit_code: None,
            exit_code: None,
            exited: false,
            command_timeout_ms: DEFAULT_COMMAND_TIMEOUT_MS,
            env_vars: BTreeMap::new(),
            rows: DEFAULT_TERMINAL_ROWS,
            cols: DEFAULT_TERMINAL_COLS,
            shell_args: Vec::new(),
            profile_id: None,
            icon: None,
            color: None,
            custom_title: None,
            location: TerminalLocation::Panel,
            is_transient: false,
            env_revision_at_spawn: 0,
            shell_integration_script_path: None,
            grid: TerminalCellGrid::new(
                DEFAULT_TERMINAL_ROWS,
                DEFAULT_TERMINAL_COLS,
                DEFAULT_MAX_SCROLLBACK,
            ),
            last_evicted_lines: 0,
            pty: None,
            shell_integration: TerminalShellIntegrationState::default(),
            osc633_parser: Osc633Parser::new(),
        }
    }

    pub fn display_title(&self) -> &str {
        self.custom_title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(self.title.as_str())
    }

    pub fn rename(&mut self, custom_title: Option<String>) {
        self.custom_title = custom_title.and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
    }

    pub fn set_icon(&mut self, icon: Option<String>) {
        self.icon = icon.and_then(|s| (!s.trim().is_empty()).then_some(s));
    }

    pub fn set_color(&mut self, color: Option<String>) {
        self.color = color.and_then(|s| (!s.trim().is_empty()).then_some(s));
    }

    /// Replace the attached PTY handle directly (used when reattaching from [`LiveSessionRegistry`]).
    pub fn set_pty_handle(&mut self, pty: Arc<FastMutex<Box<dyn PtyBackend>>>) {
        let _ = pty.lock().resize(self.rows.max(1), self.cols.max(1));
        self.exited = !pty.lock().is_alive();
        self.pty = Some(pty);
    }

    /// Detach and return the underlying PTY handle without dropping/killing the child process.
    pub fn detach_pty_handle(&mut self) -> Option<Arc<FastMutex<Box<dyn PtyBackend>>>> {
        self.pty.take()
    }

    /// Replay a persisted scrollback snapshot into `lines` and the VT cell grid.
    pub fn restore_scrollback_snapshot(&mut self, snapshot_lines: &[String]) {
        self.lines = snapshot_lines.to_vec();
        self.trim_scrollback();
        if !self.lines.is_empty() {
            let payload = self.lines.join("\r\n");
            self.grid.feed_bytes(payload.as_bytes());
            self.grid.feed_bytes(b"\r\n");
            self.last_evicted_lines = self.grid.evicted_lines();
        }
    }

    /// Return the full line buffer (scrollback + viewport rows) for selection, find, and sticky scroll.
    pub fn all_text_lines(&self) -> Vec<String> {
        if self.has_pty() {
            self.grid.all_lines()
        } else {
            self.lines.clone()
        }
    }

    /// Tail-trimmed full line buffer suitable for persistence snapshots.
    pub fn all_text_lines_trimmed(&self) -> Vec<String> {
        if self.has_pty() {
            self.grid.all_non_empty_tail_trimmed_lines()
        } else {
            self.lines.clone()
        }
    }

    pub fn input_modes(&self) -> TerminalInputModes {
        self.grid.input_modes()
    }

    /// Send pasted clipboard text, wrapping in `\x1b[200~`..`\x1b[201~` when `DECSET 2004` is active.
    pub fn send_paste(&mut self, text: &str) -> Result<(), String> {
        if self.exited {
            return Err("Terminal process has exited".to_string());
        }
        if self.has_pty() {
            let encoded = encode_bracketed_paste(text, self.grid.is_bracketed_paste());
            self.send_pty_input(&encoded)
        } else {
            self.insert_str(text);
            Ok(())
        }
    }

    /// Encode and forward a logical key event honoring DECCKM application cursor mode.
    pub fn send_encoded_key(
        &mut self,
        key: TerminalKey,
        modifiers: TerminalKeyModifiers,
    ) -> Result<Option<Vec<u8>>, String> {
        if self.exited {
            return Err("Terminal process has exited".to_string());
        }
        let app_cursor = self.grid.is_app_cursor();
        let Some(bytes) = encode_vt_key(key, modifiers, app_cursor) else {
            return Ok(None);
        };
        if self.has_pty() {
            self.send_pty_input(&bytes)?;
        }
        Ok(Some(bytes))
    }

    /// Encode and forward a mouse event if X10 or SGR (`1006`) mouse reporting is active.
    pub fn send_mouse_event(
        &mut self,
        button: TerminalMouseButton,
        action: TerminalMouseAction,
        col_0: u16,
        row_0: u16,
        modifiers: TerminalKeyModifiers,
    ) -> Result<Option<Vec<u8>>, String> {
        if self.exited || !self.has_pty() {
            return Ok(None);
        }
        let modes = self.grid.input_modes();
        let Some(bytes) = encode_vt_mouse(
            modes.mouse_protocol,
            modes.sgr_mouse,
            button,
            action,
            col_0,
            row_0,
            modifiers,
        ) else {
            return Ok(None);
        };
        self.send_pty_input(&bytes)?;
        Ok(Some(bytes))
    }

    pub fn is_env_stale(&self, current_env_revision: u64) -> bool {
        current_env_revision != self.env_revision_at_spawn
    }

    pub fn new_pty(
        id: &str,
        title: &str,
        shell: &str,
        cwd: PathBuf,
        rows: u16,
        cols: u16,
    ) -> Result<Self, String> {
        let mut inst = Self::new(id, title, shell, cwd);
        inst.spawn_pty_shell(rows, cols)?;
        Ok(inst)
    }

    pub fn with_pty(mut self, backend: Box<dyn PtyBackend>) -> Self {
        self.attach_pty(backend);
        self
    }

    pub fn attach_pty(&mut self, mut backend: Box<dyn PtyBackend>) {
        let _ = backend.resize(self.rows.max(1), self.cols.max(1));
        self.pty = Some(Arc::new(FastMutex::new(backend)));
        self.exited = false;
        self.exit_code = None;
        self.last_exit_code = None;
    }

    pub fn spawn_pty_shell(&mut self, rows: u16, cols: u16) -> Result<(), String> {
        self.spawn_pty_shell_with_integration(rows, cols, None)
    }

    pub fn spawn_pty_shell_with_integration(
        &mut self,
        rows: u16,
        cols: u16,
        integration: Option<&ShellIntegrationConfig>,
    ) -> Result<(), String> {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let shell_opt = if self.shell.trim().is_empty() {
            None
        } else {
            Some(self.shell.as_str())
        };
        if let Some(cfg) = integration {
            let resolved = resolve_shell_program(shell_opt.unwrap_or(""));
            let launch = prepare_shell_integration_launch(&resolved, &self.shell_args, &self.env_vars, cfg);
            self.shell_integration_script_path = launch.script_path;
            if let Some(ref nonce) = cfg.nonce {
                self.shell_integration.expected_nonce = Some(nonce.clone());
            }
            let mut spawn_cfg = PtySpawnConfig::new(resolved)
                .with_args(launch.args)
                .with_env(launch.env)
                .with_size(rows, cols);
            spawn_cfg.cwd = Some(self.cwd.clone());
            let backend = PortablePtyBackend::spawn_command(spawn_cfg)?;
            self.rows = rows;
            self.cols = cols;
            self.grid.resize(rows, cols);
            self.attach_pty(Box::new(backend));
            return Ok(());
        }
        let backend = PortablePtyBackend::spawn_shell_with_integration(
            shell_opt,
            &self.shell_args,
            Some(&self.cwd),
            &self.env_vars,
            rows,
            cols,
            None,
        )?;
        self.rows = rows;
        self.cols = cols;
        self.grid.resize(rows, cols);
        self.attach_pty(Box::new(backend));
        Ok(())
    }

    pub fn spawn_pty_command(&mut self, config: PtySpawnConfig) -> Result<(), String> {
        let rows = config.rows.max(1);
        let cols = config.cols.max(1);
        let backend = PortablePtyBackend::spawn_command(config)?;
        self.rows = rows;
        self.cols = cols;
        self.grid.resize(rows, cols);
        self.attach_pty(Box::new(backend));
        Ok(())
    }

    pub fn has_pty(&self) -> bool {
        self.pty.is_some()
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    pub fn grid(&self) -> &TerminalCellGrid {
        &self.grid
    }

    pub fn grid_mut(&mut self) -> &mut TerminalCellGrid {
        &mut self.grid
    }

    pub fn grid_snapshot(&self) -> TerminalGridSnapshot {
        self.grid.snapshot()
    }

    pub fn scroll_display(&mut self, delta: i32) {
        self.grid.scroll_display(delta);
    }

    fn ingest_vt_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let start_line = self.grid.cursor_abs_line();
        let prev_exec_count = self.shell_integration.executions.len();
        self.osc633_parser
            .feed_bytes_with_line(bytes, &mut self.shell_integration, Some(start_line));
        self.grid.feed_bytes(bytes);

        let now_evicted = self.grid.evicted_lines();
        if now_evicted > self.last_evicted_lines {
            let delta = now_evicted - self.last_evicted_lines;
            self.last_evicted_lines = now_evicted;
            self.shell_integration.adjust_line_indices_for_trim(delta);
        }

        // Sync cwd, history, title, and last_exit_code from live shell integration & OSC 0/2.
        if let Some(ref si_cwd) = self.shell_integration.cwd {
            let p = PathBuf::from(si_cwd);
            if !si_cwd.is_empty() && p != self.cwd {
                self.cwd = p;
            }
        }
        if self.shell_integration.executions.len() > prev_exec_count {
            for rec in &self.shell_integration.executions[prev_exec_count..] {
                let cmd = rec.command_line.trim();
                if !cmd.is_empty()
                    && self.command_history.last().map(String::as_str) != Some(cmd)
                {
                    self.command_history.push(cmd.to_string());
                }
                if rec.exit_code.is_some() {
                    self.last_exit_code = rec.exit_code;
                }
            }
        }
        if let Some(vt_title) = self.grid.title() {
            if !vt_title.trim().is_empty() && self.custom_title.is_none() {
                self.title = short_process_title(&vt_title);
            }
        }
    }

    pub fn feed_vt_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.ingest_vt_bytes(bytes);
        self.sync_lines_from_grid();
    }

    pub fn shell_integration(&self) -> &TerminalShellIntegrationState {
        &self.shell_integration
    }

    pub fn shell_integration_mut(&mut self) -> &mut TerminalShellIntegrationState {
        &mut self.shell_integration
    }

    pub fn drain_shell_integration_events(&mut self) -> Vec<ShellIntegrationEvent> {
        self.shell_integration.drain_events()
    }

    pub fn send_pty_input(&mut self, data: &[u8]) -> Result<(), String> {
        if self.exited {
            return Err("Terminal process has exited".to_string());
        }
        let Some(pty) = &self.pty else {
            return Err("No PTY backend attached".to_string());
        };
        pty.lock().write_input(data)
    }

    pub fn send_pty_str(&mut self, text: &str) -> Result<(), String> {
        self.send_pty_input(text.as_bytes())
    }

    pub fn poll_pty(&mut self) -> bool {
        let Some(pty_arc) = self.pty.clone() else {
            return false;
        };

        let mut changed = false;
        let bytes = {
            let mut guard = pty_arc.lock();
            guard.read_output()
        };
        if !bytes.is_empty() {
            self.ingest_vt_bytes(&bytes);
            let pty_writes = self.grid.drain_pty_writes();
            if !pty_writes.is_empty() {
                let mut guard = pty_arc.lock();
                for reply in pty_writes {
                    let _ = guard.write_input(reply.as_bytes());
                }
            }
            self.sync_lines_from_grid();
            changed = true;
        }

        let exit = {
            let mut guard = pty_arc.lock();
            guard.try_wait()
        };
        if let Some(code) = exit {
            let tail_bytes = {
                let mut guard = pty_arc.lock();
                guard.read_output()
            };
            if !tail_bytes.is_empty() {
                self.ingest_vt_bytes(&tail_bytes);
                self.sync_lines_from_grid();
                changed = true;
            }
            if !self.exited || self.exit_code != Some(code) {
                self.exited = true;
                self.exit_code = Some(code);
                self.last_exit_code = Some(code);
                changed = true;
            }
        }

        changed
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<(), String> {
        let rows = rows.max(1);
        let cols = cols.max(1);
        self.rows = rows;
        self.cols = cols;
        self.grid.resize(rows, cols);
        if let Some(pty) = &self.pty {
            pty.lock().resize(rows, cols)?;
        }
        Ok(())
    }

    pub fn send_ctrl_c(&mut self) -> Result<(), String> {
        if self.exited {
            return Err("Terminal process has exited".to_string());
        }
        if let Some(pty) = &self.pty {
            pty.lock().send_signal(TerminalSignal::Interrupt)
        } else {
            let line = format!("{}{}^C", self.prompt_prefix(), self.input_buffer);
            self.lines.push(line);
            self.trim_scrollback();
            self.clear_input();
            Ok(())
        }
    }

    pub fn send_signal(&mut self, sig: TerminalSignal) -> Result<(), String> {
        if let Some(pty) = &self.pty {
            let res = {
                let mut guard = pty.lock();
                guard.send_signal(sig)
            };
            if sig == TerminalSignal::Kill {
                let code = pty.lock().try_wait().unwrap_or(-1);
                self.exited = true;
                self.exit_code = Some(code);
                self.last_exit_code = Some(code);
            }
            res
        } else {
            match sig {
                TerminalSignal::Interrupt => self.send_ctrl_c(),
                TerminalSignal::Kill => {
                    self.exited = true;
                    self.exit_code = Some(-1);
                    self.last_exit_code = Some(-1);
                    Ok(())
                }
            }
        }
    }

    fn sync_lines_from_grid(&mut self) {
        self.lines = self.grid.all_non_empty_tail_trimmed_lines();
        self.trim_scrollback();
    }

    pub fn write_output(&mut self, text: &str) {
        for line in text.split('\n') {
            self.lines.push(line.to_string());
        }
        self.trim_scrollback();
        if self.pty.is_none() {
            let normalized = text.replace("\r\n", "\n").replace('\n', "\r\n");
            self.grid.feed_bytes(normalized.as_bytes());
            self.grid.feed_bytes(b"\r\n");
        }
    }

    pub fn append_output_block(&mut self, text: &str) {
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return;
        }
        for line in trimmed.split('\n') {
            self.lines.push(line.trim_end_matches('\r').to_string());
        }
        self.trim_scrollback();
        if self.pty.is_none() {
            let normalized = trimmed.replace("\r\n", "\n").replace('\n', "\r\n");
            self.grid.feed_bytes(normalized.as_bytes());
            self.grid.feed_bytes(b"\r\n");
        }
    }

    pub fn trim_scrollback(&mut self) {
        if self.max_scrollback > 0 && self.lines.len() > self.max_scrollback {
            let excess = self.lines.len() - self.max_scrollback;
            self.lines.drain(0..excess);
        }
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.grid.clear();
    }

    pub fn set_max_scrollback(&mut self, max_lines: usize) {
        self.max_scrollback = max_lines;
        let before_evicted = self.grid.evicted_lines();
        self.grid.set_max_scrollback(max_lines);
        let after_evicted = self.grid.evicted_lines();
        if after_evicted > before_evicted {
            self.last_evicted_lines = after_evicted;
            self.shell_integration
                .adjust_line_indices_for_trim(after_evicted - before_evicted);
        }
        self.trim_scrollback();
    }

    pub fn set_command_timeout(&mut self, timeout: Duration) {
        self.command_timeout_ms = timeout.as_millis().max(1) as u64;
    }

    pub fn char_len(&self) -> usize {
        self.input_buffer.chars().count()
    }

    pub fn input_before_cursor(&self) -> &str {
        let byte_idx = byte_index_at_char(&self.input_buffer, self.cursor_pos);
        &self.input_buffer[..byte_idx]
    }

    pub fn insert_char(&mut self, ch: char) {
        if self.exited || ch == '\0' || ch == '\r' || ch == '\n' {
            return;
        }
        let byte_idx = byte_index_at_char(&self.input_buffer, self.cursor_pos);
        self.input_buffer.insert(byte_idx, ch);
        self.cursor_pos += 1;
        self.history_index = None;
    }

    pub fn insert_str(&mut self, s: &str) {
        if self.exited {
            return;
        }
        let filtered: String = s
            .chars()
            .filter(|&c| c != '\0' && c != '\r' && c != '\n')
            .collect();
        if filtered.is_empty() {
            return;
        }
        let count = filtered.chars().count();
        let byte_idx = byte_index_at_char(&self.input_buffer, self.cursor_pos);
        self.input_buffer.insert_str(byte_idx, &filtered);
        self.cursor_pos += count;
        self.history_index = None;
    }

    pub fn backspace(&mut self) -> bool {
        if self.exited || self.cursor_pos == 0 {
            return false;
        }
        let start = byte_index_at_char(&self.input_buffer, self.cursor_pos - 1);
        let end = byte_index_at_char(&self.input_buffer, self.cursor_pos);
        self.input_buffer.replace_range(start..end, "");
        self.cursor_pos -= 1;
        self.history_index = None;
        true
    }

    pub fn delete(&mut self) -> bool {
        let len = self.char_len();
        if self.exited || self.cursor_pos >= len {
            return false;
        }
        let start = byte_index_at_char(&self.input_buffer, self.cursor_pos);
        let end = byte_index_at_char(&self.input_buffer, self.cursor_pos + 1);
        self.input_buffer.replace_range(start..end, "");
        self.history_index = None;
        true
    }

    pub fn move_cursor_left(&mut self) -> bool {
        if self.cursor_pos > 0 {
            self.cursor_pos -= 1;
            true
        } else {
            false
        }
    }

    pub fn move_cursor_right(&mut self) -> bool {
        if self.cursor_pos < self.char_len() {
            self.cursor_pos += 1;
            true
        } else {
            false
        }
    }

    pub fn move_cursor_home(&mut self) {
        self.cursor_pos = 0;
    }

    pub fn move_cursor_end(&mut self) {
        self.cursor_pos = self.char_len();
    }

    pub fn clear_input(&mut self) {
        self.input_buffer.clear();
        self.cursor_pos = 0;
        self.history_index = None;
        self.draft_buffer.clear();
    }

    pub fn history_up(&mut self) -> bool {
        if self.command_history.is_empty() {
            return false;
        }
        let new_idx = match self.history_index {
            None => {
                self.draft_buffer = self.input_buffer.clone();
                self.command_history.len() - 1
            }
            Some(0) => return false,
            Some(idx) => idx - 1,
        };
        self.history_index = Some(new_idx);
        self.input_buffer = self.command_history[new_idx].clone();
        self.cursor_pos = self.char_len();
        true
    }

    pub fn history_down(&mut self) -> bool {
        match self.history_index {
            None => false,
            Some(idx) => {
                if idx + 1 < self.command_history.len() {
                    let new_idx = idx + 1;
                    self.history_index = Some(new_idx);
                    self.input_buffer = self.command_history[new_idx].clone();
                } else {
                    self.history_index = None;
                    self.input_buffer = std::mem::take(&mut self.draft_buffer);
                }
                self.cursor_pos = self.char_len();
                true
            }
        }
    }

    pub fn prompt_prefix(&self) -> String {
        format!("{}$ ", self.cwd.display())
    }

    pub fn submit_input(&mut self) -> CommandExecutionResult {
        if self.exited {
            self.clear_input();
            return CommandExecutionResult {
                exit_code: self.last_exit_code,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                exited: true,
            };
        }

        let cmd = std::mem::take(&mut self.input_buffer);
        self.cursor_pos = 0;
        self.history_index = None;
        self.draft_buffer.clear();

        let trimmed = cmd.trim();
        if !trimmed.is_empty()
            && self.command_history.last().map(|s| s.as_str()) != Some(trimmed)
        {
            self.command_history.push(trimmed.to_string());
        }

        if self.pty.is_some() {
            let line_to_send = format!("{}\r", cmd);
            let _ = self.send_pty_input(line_to_send.as_bytes());
            let _ = self.poll_pty();
            return CommandExecutionResult {
                exit_code: self.exit_code,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                exited: self.exited,
            };
        }

        let prompt_line = format!("{}{}", self.prompt_prefix(), cmd);
        self.lines.push(prompt_line.clone());
        self.trim_scrollback();
        self.grid.feed_bytes(prompt_line.as_bytes());
        self.grid.feed_bytes(b"\r\n");

        self.execute_command(trimmed)
    }

    fn effective_cwd(&self) -> PathBuf {
        if self.cwd.is_dir() {
            self.cwd.clone()
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        }
    }

    fn resolve_shell(&self) -> String {
        resolve_shell_program(&self.shell)
    }

    fn set_exit_code_fields(&mut self, code: Option<i32>) {
        self.last_exit_code = code;
        self.exit_code = code;
    }

    pub fn execute_command(&mut self, cmd: &str) -> CommandExecutionResult {
        let trimmed = cmd.trim();
        if self.exited {
            return CommandExecutionResult {
                exit_code: self.last_exit_code,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                exited: true,
            };
        }

        if self.pty.is_some() {
            let line_to_send = format!("{}\r", cmd);
            if let Err(err) = self.send_pty_input(line_to_send.as_bytes()) {
                return CommandExecutionResult {
                    exit_code: self.exit_code,
                    stdout: String::new(),
                    stderr: err,
                    timed_out: false,
                    exited: self.exited,
                };
            }
            let _ = self.poll_pty();
            return CommandExecutionResult {
                exit_code: self.exit_code,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                exited: self.exited,
            };
        }

        if trimmed.is_empty() {
            self.set_exit_code_fields(Some(0));
            return CommandExecutionResult {
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
                timed_out: false,
                exited: false,
            };
        }

        if !has_shell_meta(trimmed) {
            if let Some(res) = self.try_execute_builtin(trimmed) {
                return res;
            }
        }

        let shell_prog = self.resolve_shell();
        let cwd = strip_windows_verbatim_prefix(self.effective_cwd());
        let mut command = build_shell_command(&shell_prog, trimmed);
        command
            .current_dir(&cwd)
            .envs(&self.env_vars)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(err) => {
                let msg = format!("Failed to spawn '{}': {}", shell_prog, err);
                self.append_output_block(&msg);
                self.set_exit_code_fields(Some(127));
                return CommandExecutionResult {
                    exit_code: Some(127),
                    stdout: String::new(),
                    stderr: msg,
                    timed_out: false,
                    exited: false,
                };
            }
        };

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let (stdout_done_tx, stdout_done_rx) = mpsc::channel();
        let stdout_buf_clone = Arc::clone(&stdout_buf);
        std::thread::spawn(move || {
            if let Some(mut out) = stdout_pipe {
                let mut chunk = [0u8; 4096];
                loop {
                    match out.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = stdout_buf_clone.lock() {
                                guard.extend_from_slice(&chunk[..n]);
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }
            let _ = stdout_done_tx.send(());
        });

        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let (stderr_done_tx, stderr_done_rx) = mpsc::channel();
        let stderr_buf_clone = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            if let Some(mut err) = stderr_pipe {
                let mut chunk = [0u8; 4096];
                loop {
                    match err.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = stderr_buf_clone.lock() {
                                guard.extend_from_slice(&chunk[..n]);
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }
            let _ = stderr_done_tx.send(());
        });

        let timeout = Duration::from_millis(self.command_timeout_ms.max(1));
        let start = Instant::now();
        let mut exit_status = None;
        let mut timed_out = false;

        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    break;
                }
                Ok(None) => {
                    if start.elapsed() >= timeout {
                        timed_out = true;
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }

        // Wait a bounded grace period for pipe EOF so normal output finishes completely,
        // while detaching immediately if a forked grandchild still holds the pipe open.
        let grace_ms = if timed_out { 25 } else { 200 };
        let grace_deadline = Instant::now() + Duration::from_millis(grace_ms);
        let _ = stdout_done_rx.recv_timeout(grace_deadline.saturating_duration_since(Instant::now()));
        let _ = stderr_done_rx.recv_timeout(grace_deadline.saturating_duration_since(Instant::now()));

        let stdout_bytes = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
        let stderr_bytes = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();
        let stdout = String::from_utf8_lossy(&stdout_bytes).to_string();
        let stderr = String::from_utf8_lossy(&stderr_bytes).to_string();

        self.append_output_block(&stdout);
        self.append_output_block(&stderr);

        if timed_out {
            let msg = format!("[Command timed out after {}ms]", self.command_timeout_ms);
            self.append_output_block(&msg);
            self.set_exit_code_fields(None);
            return CommandExecutionResult {
                exit_code: None,
                stdout,
                stderr,
                timed_out: true,
                exited: false,
            };
        }

        let code = exit_status.and_then(|s| s.code());
        self.set_exit_code_fields(code);
        CommandExecutionResult {
            exit_code: code,
            stdout,
            stderr,
            timed_out: false,
            exited: false,
        }
    }

    fn try_execute_builtin(&mut self, trimmed: &str) -> Option<CommandExecutionResult> {
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let verb = parts.next()?;
        let rest = parts.next().map(|s| s.trim()).unwrap_or("");

        match verb {
            "pwd" => {
                let resolved = if self.cwd == Path::new(".") {
                    std::env::current_dir().unwrap_or_else(|_| self.cwd.clone())
                } else {
                    self.cwd.clone()
                };
                let display = resolved.display().to_string();
                self.append_output_block(&display);
                self.set_exit_code_fields(Some(0));
                Some(CommandExecutionResult {
                    exit_code: Some(0),
                    stdout: format!("{}\n", display),
                    stderr: String::new(),
                    timed_out: false,
                    exited: false,
                })
            }
            "clear" => {
                self.clear();
                self.set_exit_code_fields(Some(0));
                Some(CommandExecutionResult {
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                    exited: false,
                })
            }
            "exit" => {
                let code = if rest.is_empty() {
                    0
                } else {
                    rest.parse::<i32>().unwrap_or(0)
                };
                self.exited = true;
                self.set_exit_code_fields(Some(code));
                self.write_output("[Process exited]");
                Some(CommandExecutionResult {
                    exit_code: Some(code),
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                    exited: true,
                })
            }
            "cd" => {
                let target_raw = strip_matching_quotes(rest);
                let target_path = if target_raw.is_empty() || target_raw == "~" {
                    user_home_dir().unwrap_or_else(|| self.effective_cwd())
                } else if let Some(sub) = target_raw
                    .strip_prefix("~/")
                    .or_else(|| target_raw.strip_prefix("~\\"))
                {
                    user_home_dir()
                        .map(|h| h.join(sub))
                        .unwrap_or_else(|| PathBuf::from(target_raw))
                } else {
                    let candidate = Path::new(target_raw);
                    if candidate.is_absolute() {
                        candidate.to_path_buf()
                    } else {
                        self.effective_cwd().join(candidate)
                    }
                };

                let normalized = std::fs::canonicalize(&target_path)
                    .unwrap_or_else(|_| lexical_normalize_path(&target_path));
                if normalized.is_dir() {
                    self.cwd = normalized;
                    self.set_exit_code_fields(Some(0));
                    Some(CommandExecutionResult {
                        exit_code: Some(0),
                        stdout: String::new(),
                        stderr: String::new(),
                        timed_out: false,
                        exited: false,
                    })
                } else {
                    let msg = format!("cd: {}: No such file or directory", target_raw);
                    self.append_output_block(&msg);
                    self.set_exit_code_fields(Some(1));
                    Some(CommandExecutionResult {
                        exit_code: Some(1),
                        stdout: String::new(),
                        stderr: msg,
                        timed_out: false,
                        exited: false,
                    })
                }
            }
            "export" => {
                if let Some((k, v)) = rest.split_once('=') {
                    let key = k.trim();
                    let val = strip_matching_quotes(v.trim());
                    if !key.is_empty() {
                        self.env_vars.insert(key.to_string(), val.to_string());
                    }
                }
                self.set_exit_code_fields(Some(0));
                Some(CommandExecutionResult {
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                    exited: false,
                })
            }
            "unset" => {
                for key in rest.split_whitespace() {
                    self.env_vars.remove(key);
                }
                self.set_exit_code_fields(Some(0));
                Some(CommandExecutionResult {
                    exit_code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                    exited: false,
                })
            }
            _ => None,
        }
    }
}

/// Creates PTY backends for new terminals. The default spawns a local OS PTY; remote
/// windows install a spawner that opens the shell on the remote host instead.
pub trait PtySpawner: Send + Sync {
    fn spawn_pty(
        &self,
        shell: Option<&str>,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> Result<Box<dyn PtyBackend>, String>;

    /// Spawn a PTY forwarding explicit `args` and optional runtime [`ShellIntegrationConfig`].
    /// Defaults to [`Self::spawn_pty`] so existing spawner implementations remain compatible.
    #[allow(clippy::too_many_arguments)]
    fn spawn_pty_with_options(
        &self,
        shell: Option<&str>,
        _args: &[String],
        cwd: &Path,
        env: &BTreeMap<String, String>,
        rows: u16,
        cols: u16,
        _integration: Option<&ShellIntegrationConfig>,
    ) -> Result<Box<dyn PtyBackend>, String> {
        self.spawn_pty(shell, cwd, env, rows, cols)
    }

    /// Label for terminals created by this spawner (e.g. `SSH: build-box`), if any.
    fn label(&self) -> Option<String> {
        None
    }
}

/// Production local PTY spawner backed by [`PortablePtyBackend`].
///
/// Leaves [`PtySpawner::label`] as `None` so remote-terminal detection (`pty_spawner_label().is_some()`)
/// remains reserved for remote spawners such as `RemotePtySpawner`.
#[derive(Debug, Clone)]
pub struct LocalPtySpawner {
    shell_integration: Option<ShellIntegrationConfig>,
}

impl Default for LocalPtySpawner {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalPtySpawner {
    pub const fn new() -> Self {
        Self {
            shell_integration: None,
        }
    }

    pub fn with_shell_integration(mut self, config: ShellIntegrationConfig) -> Self {
        self.shell_integration = Some(config);
        self
    }

    pub fn shell_integration(&self) -> Option<&ShellIntegrationConfig> {
        self.shell_integration.as_ref()
    }
}

impl PtySpawner for LocalPtySpawner {
    fn spawn_pty(
        &self,
        shell: Option<&str>,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> Result<Box<dyn PtyBackend>, String> {
        self.spawn_pty_with_options(
            shell,
            &[],
            cwd,
            env,
            rows,
            cols,
            self.shell_integration.as_ref(),
        )
    }

    fn spawn_pty_with_options(
        &self,
        shell: Option<&str>,
        args: &[String],
        cwd: &Path,
        env: &BTreeMap<String, String>,
        rows: u16,
        cols: u16,
        integration: Option<&ShellIntegrationConfig>,
    ) -> Result<Box<dyn PtyBackend>, String> {
        let effective_integration = integration.or(self.shell_integration.as_ref());
        let backend = PortablePtyBackend::spawn_shell_with_integration(
            shell,
            args,
            Some(cwd),
            env,
            rows,
            cols,
            effective_integration,
        )?;
        Ok(Box::new(backend))
    }
}

/// Deterministic in-memory PTY spawner backed by [`HeadlessPtyBackend`] for tests/headless CI.
#[derive(Debug, Clone, Copy)]
pub struct HeadlessPtySpawner {
    echo: bool,
}

impl Default for HeadlessPtySpawner {
    fn default() -> Self {
        Self::new()
    }
}

impl HeadlessPtySpawner {
    pub const fn new() -> Self {
        Self { echo: false }
    }

    pub const fn with_echo(mut self, echo: bool) -> Self {
        self.echo = echo;
        self
    }
}

impl PtySpawner for HeadlessPtySpawner {
    fn spawn_pty(
        &self,
        _shell: Option<&str>,
        _cwd: &Path,
        _env: &BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> Result<Box<dyn PtyBackend>, String> {
        Ok(Box::new(
            HeadlessPtyBackend::new(rows, cols).with_echo(self.echo),
        ))
    }
}

pub struct TerminalManager {
    terminals: Vec<TerminalInstance>,
    active_index: Option<usize>,
    next_id: u32,
    tabs: Vec<TerminalTab>,
    active_tab_index: Option<usize>,
    next_tab_id: u32,
    default_pty_spawner: Option<Arc<dyn PtySpawner>>,
    pty_spawner: Option<Arc<dyn PtySpawner>>,
    default_max_scrollback: usize,
    shell_integration_config: ShellIntegrationConfig,
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalManager {
    pub fn new() -> Self {
        Self {
            terminals: Vec::new(),
            active_index: None,
            next_id: 1,
            tabs: Vec::new(),
            active_tab_index: None,
            next_tab_id: 1,
            default_pty_spawner: None,
            pty_spawner: None,
            default_max_scrollback: DEFAULT_MAX_SCROLLBACK,
            shell_integration_config: ShellIntegrationConfig::default(),
        }
    }

    /// Return the configured default scrollback limit (`terminal.integrated.scrollback`).
    pub fn default_max_scrollback(&self) -> usize {
        self.default_max_scrollback
    }

    /// Configure the scrollback limit applied to new terminals, and optionally update all existing ones.
    pub fn set_default_max_scrollback(&mut self, max_lines: usize, apply_to_existing: bool) {
        self.default_max_scrollback = max_lines;
        if apply_to_existing {
            for term in &mut self.terminals {
                term.set_max_scrollback(max_lines);
            }
        }
    }

    /// Return the active shell integration configuration (`terminal.integrated.shellIntegration.enabled`).
    pub fn shell_integration_config(&self) -> &ShellIntegrationConfig {
        &self.shell_integration_config
    }

    pub fn set_shell_integration_config(&mut self, config: ShellIntegrationConfig) {
        self.shell_integration_config = config;
    }

    pub fn set_shell_integration_enabled(&mut self, enabled: bool) {
        self.shell_integration_config.enabled = enabled;
    }

    /// Install (or clear) the default PTY spawner used when no override spawner (such as
    /// `RemotePtySpawner`) is active. Desktop windows install [`LocalPtySpawner`] here so
    /// disconnecting a remote session cleanly restores local OS PTYs.
    pub fn set_default_pty_spawner(&mut self, spawner: Option<Arc<dyn PtySpawner>>) {
        self.default_pty_spawner = spawner;
    }

    /// Returns `true` when a default PTY spawner (e.g. [`LocalPtySpawner`]) is installed.
    pub fn has_default_pty_spawner(&self) -> bool {
        self.default_pty_spawner.is_some()
    }

    /// Install (or clear) the override PTY spawner used for new PTY terminals (e.g. remote).
    pub fn set_pty_spawner(&mut self, spawner: Option<Arc<dyn PtySpawner>>) {
        self.pty_spawner = spawner;
    }

    /// Returns the effective PTY spawner (`pty_spawner` override taking precedence over
    /// `default_pty_spawner`).
    pub fn active_pty_spawner(&self) -> Option<&Arc<dyn PtySpawner>> {
        self.pty_spawner
            .as_ref()
            .or(self.default_pty_spawner.as_ref())
    }

    /// Returns `true` when either an override or default PTY spawner is installed.
    pub fn has_pty_spawner(&self) -> bool {
        self.active_pty_spawner().is_some()
    }

    /// Label of the active PTY spawner (e.g. the remote authority), if any.
    pub fn pty_spawner_label(&self) -> Option<String> {
        self.active_pty_spawner().and_then(|s| s.label())
    }

    /// Spawn a shell PTY for an existing terminal, honoring the active spawner and shell integration config.
    pub fn spawn_pty_for_terminal(&mut self, id: &str, rows: u16, cols: u16) -> Result<(), String> {
        let spawner = self.active_pty_spawner().cloned();
        let si_cfg = self.shell_integration_config.clone();
        let inst = self
            .terminal_mut(id)
            .ok_or_else(|| format!("Terminal '{id}' missing"))?;
        match spawner {
            None => inst.spawn_pty_shell_with_integration(rows, cols, Some(&si_cfg)),
            Some(spawner) => {
                let rows = rows.max(1);
                let cols = cols.max(1);
                let shell = (!inst.shell.trim().is_empty()).then(|| inst.shell.clone());
                let backend = spawner.spawn_pty_with_options(
                    shell.as_deref(),
                    &inst.shell_args,
                    &inst.cwd,
                    &inst.env_vars,
                    rows,
                    cols,
                    Some(&si_cfg),
                )?;
                if let Some(ref nonce) = si_cfg.nonce {
                    inst.shell_integration.expected_nonce = Some(nonce.clone());
                }
                let _ = inst.resize(rows, cols);
                inst.attach_pty(backend);
                Ok(())
            }
        }
    }

    /// Upgrade an existing non-PTY terminal to a live PTY if a spawner is configured.
    /// Returns `Ok(true)` if a PTY was spawned, `Ok(false)` if already attached or no spawner.
    pub fn ensure_pty_for_terminal(
        &mut self,
        id: &str,
        rows: u16,
        cols: u16,
    ) -> Result<bool, String> {
        if !self.has_pty_spawner() {
            return Ok(false);
        }
        let Some(inst) = self.terminal(id) else {
            return Err(format!("Terminal '{id}' missing"));
        };
        if inst.has_pty() || inst.exited {
            return Ok(false);
        }
        self.spawn_pty_for_terminal(id, rows, cols)?;
        Ok(true)
    }

    pub fn create_terminal(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
    ) -> &TerminalInstance {
        let id = format!("term-{}", self.next_id);
        self.next_id += 1;

        let title = title.unwrap_or("Terminal");
        let default_sh = default_shell();
        let shell = shell.unwrap_or(&default_sh);
        let cwd = cwd.unwrap_or_else(|| PathBuf::from("."));

        let mut inst = TerminalInstance::new(&id, title, shell, cwd);
        if self.default_max_scrollback != DEFAULT_MAX_SCROLLBACK {
            inst.set_max_scrollback(self.default_max_scrollback);
        }
        self.terminals.push(inst);
        self.active_index = Some(self.terminals.len() - 1);

        let tab_id = format!("tab-{}", self.next_tab_id);
        self.next_tab_id += 1;
        self.tabs.push(TerminalTab {
            id: tab_id,
            pane_ids: vec![id],
            active_pane_index: 0,
            split_orientation: SplitOrientation::Horizontal,
            split_ratios: vec![1.0],
        });
        self.active_tab_index = Some(self.tabs.len() - 1);

        self.terminals.last().unwrap()
    }

    pub fn create_pty_terminal(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
        rows: u16,
        cols: u16,
    ) -> Result<&TerminalInstance, String> {
        self.create_pty_terminal_with_env(title, shell, cwd, BTreeMap::new(), rows, cols)
    }

    pub fn create_pty_terminal_with_env(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
        env: BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> Result<&TerminalInstance, String> {
        self.create_pty_terminal_with_options(title, shell, &[], cwd, env, rows, cols)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_pty_terminal_with_options(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        shell_args: &[String],
        cwd: Option<PathBuf>,
        env: BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> Result<&TerminalInstance, String> {
        let resolved_cwd = cwd.unwrap_or_else(|| PathBuf::from("."));
        let mut injected_script_path = None;
        let backend: Box<dyn PtyBackend> = match self.active_pty_spawner() {
            Some(spawner) => spawner.spawn_pty_with_options(
                shell,
                shell_args,
                &resolved_cwd,
                &env,
                rows,
                cols,
                Some(&self.shell_integration_config),
            )?,
            None => {
                let resolved_prog = resolve_shell_program(shell.unwrap_or(""));
                let launch = prepare_shell_integration_launch(
                    &resolved_prog,
                    shell_args,
                    &env,
                    &self.shell_integration_config,
                );
                injected_script_path = launch.script_path;
                let mut spawn_cfg = PtySpawnConfig::new(resolved_prog)
                    .with_args(launch.args)
                    .with_env(launch.env)
                    .with_size(rows, cols);
                spawn_cfg.cwd = Some(resolved_cwd.clone());
                Box::new(PortablePtyBackend::spawn_command(spawn_cfg)?)
            }
        };
        let rows = rows.max(1);
        let cols = cols.max(1);

        let id = format!("term-{}", self.next_id);
        self.next_id += 1;

        let title = title.unwrap_or("Terminal");
        let default_sh = default_shell();
        let shell_str = shell.unwrap_or(&default_sh);

        let mut inst = TerminalInstance::new(&id, title, shell_str, resolved_cwd);
        inst.shell_args = shell_args.to_vec();
        inst.shell_integration_script_path = injected_script_path;
        if let Some(ref nonce) = self.shell_integration_config.nonce {
            inst.shell_integration.expected_nonce = Some(nonce.clone());
        }
        if self.default_max_scrollback != DEFAULT_MAX_SCROLLBACK {
            inst.set_max_scrollback(self.default_max_scrollback);
        }
        inst.env_vars = env;
        let _ = inst.resize(rows, cols);
        inst.attach_pty(backend);

        self.terminals.push(inst);
        self.active_index = Some(self.terminals.len() - 1);

        let tab_id = format!("tab-{}", self.next_tab_id);
        self.next_tab_id += 1;
        self.tabs.push(TerminalTab {
            id: tab_id,
            pane_ids: vec![id],
            active_pane_index: 0,
            split_orientation: SplitOrientation::Horizontal,
            split_ratios: vec![1.0],
        });
        self.active_tab_index = Some(self.tabs.len() - 1);

        Ok(self.terminals.last().unwrap())
    }

    /// Create a terminal using the active PTY spawner when configured; falls back cleanly to a
    /// non-PTY terminal (preserving error diagnostics) if no spawner is installed or spawning fails.
    pub fn create_configured_terminal(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
        rows: u16,
        cols: u16,
    ) -> &TerminalInstance {
        if self.has_pty_spawner() {
            match self.create_pty_terminal(title, shell, cwd.clone(), rows, cols) {
                Ok(_) => return self.terminals.last().unwrap(),
                Err(err) => {
                    let id = self.create_terminal(title, shell, cwd).id.clone();
                    if let Some(term) = self.terminal_mut(&id) {
                        term.write_output(&format!("[PTY unavailable: {err}]"));
                    }
                    return self.terminals.last().unwrap();
                }
            }
        }
        self.create_terminal(title, shell, cwd)
    }

    /// Split the active terminal, spawning a real PTY for the new pane when a PTY spawner is configured.
    pub fn split_configured_terminal(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
        rows: u16,
        cols: u16,
    ) -> &TerminalInstance {
        let id = self.split_active_terminal(title, shell, cwd).id.clone();
        if self.has_pty_spawner() {
            if let Err(err) = self.spawn_pty_for_terminal(&id, rows, cols) {
                if let Some(term) = self.terminal_mut(&id) {
                    term.write_output(&format!("[PTY unavailable: {err}]"));
                }
            }
        }
        self.terminals.last().unwrap()
    }

    pub fn poll_all_ptys(&mut self) -> Vec<String> {
        let mut updated = Vec::new();
        for term in &mut self.terminals {
            if term.poll_pty() {
                updated.push(term.id.clone());
            }
        }
        updated
    }

    fn sync_active_index_from_active_tab(&mut self) {
        self.active_index = self
            .active_tab_index
            .and_then(|ti| self.tabs.get(ti))
            .and_then(|tab| tab.active_pane_id())
            .and_then(|pid| self.terminals.iter().position(|t| t.id == pid));
    }

    pub fn close_terminal(&mut self, id: &str) -> bool {
        if let Some(pos) = self.terminals.iter().position(|t| t.id == id) {
            self.terminals.remove(pos);

            let mut removed_tab_idx = None;
            for (ti, tab) in self.tabs.iter_mut().enumerate() {
                if let Some(pane_pos) = tab.pane_ids.iter().position(|pid| pid == id) {
                    tab.pane_ids.remove(pane_pos);
                    if pane_pos < tab.split_ratios.len() {
                        tab.split_ratios.remove(pane_pos);
                    }
                    if tab.pane_ids.is_empty() {
                        removed_tab_idx = Some(ti);
                    } else {
                        tab.split_ratios = tab.normalized_ratios();
                        if tab.active_pane_index >= tab.pane_ids.len() {
                            tab.active_pane_index = tab.pane_ids.len() - 1;
                        } else if tab.active_pane_index > pane_pos {
                            tab.active_pane_index -= 1;
                        }
                    }
                    break;
                }
            }

            if let Some(ti) = removed_tab_idx {
                self.tabs.remove(ti);
                if self.tabs.is_empty() {
                    self.active_tab_index = None;
                } else if let Some(active_ti) = self.active_tab_index {
                    if active_ti >= self.tabs.len() {
                        self.active_tab_index = Some(self.tabs.len() - 1);
                    } else if active_ti > ti {
                        self.active_tab_index = Some(active_ti - 1);
                    }
                }
            }

            self.sync_active_index_from_active_tab();
            if self.active_index.is_none() && !self.terminals.is_empty() {
                self.active_index = Some(self.terminals.len() - 1);
            }
            true
        } else {
            false
        }
    }

    pub fn active_terminal(&self) -> Option<&TerminalInstance> {
        self.active_index.and_then(|idx| self.terminals.get(idx))
    }

    pub fn active_terminal_mut(&mut self) -> Option<&mut TerminalInstance> {
        self.active_index.and_then(|idx| self.terminals.get_mut(idx))
    }

    pub fn terminal(&self, id: &str) -> Option<&TerminalInstance> {
        self.terminals.iter().find(|t| t.id == id)
    }

    pub fn terminal_mut(&mut self, id: &str) -> Option<&mut TerminalInstance> {
        self.terminals.iter_mut().find(|t| t.id == id)
    }

    pub fn set_active_terminal(&mut self, id: &str) -> bool {
        let Some(pos) = self.terminals.iter().position(|t| t.id == id) else {
            return false;
        };
        self.active_index = Some(pos);
        for (ti, tab) in self.tabs.iter_mut().enumerate() {
            if let Some(pane_pos) = tab.pane_ids.iter().position(|pid| pid == id) {
                tab.active_pane_index = pane_pos;
                self.active_tab_index = Some(ti);
                break;
            }
        }
        true
    }

    pub fn terminals(&self) -> &[TerminalInstance] {
        &self.terminals
    }

    pub fn tabs(&self) -> &[TerminalTab] {
        &self.tabs
    }

    /// Return the number of active terminal instances managed by this registry.
    pub fn terminal_count(&self) -> usize {
        self.terminals.len()
    }

    /// Return the number of open terminal tabs tracked by this manager.
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub fn active_tab(&self) -> Option<&TerminalTab> {
        self.active_tab_index.and_then(|idx| self.tabs.get(idx))
    }

    pub fn active_tab_index(&self) -> Option<usize> {
        self.active_tab_index
    }

    pub fn set_active_tab(&mut self, tab_index: usize) -> bool {
        if tab_index >= self.tabs.len() {
            return false;
        }
        self.active_tab_index = Some(tab_index);
        self.sync_active_index_from_active_tab();
        true
    }

    pub fn close_tab(&mut self, tab_index: usize) -> bool {
        if tab_index >= self.tabs.len() {
            return false;
        }
        let pane_ids = self.tabs.remove(tab_index).pane_ids;
        self.terminals
            .retain(|t| !pane_ids.iter().any(|pid| pid == &t.id));

        if self.tabs.is_empty() {
            self.active_tab_index = None;
        } else if let Some(active_ti) = self.active_tab_index {
            if active_ti >= self.tabs.len() {
                self.active_tab_index = Some(self.tabs.len() - 1);
            } else if active_ti > tab_index {
                self.active_tab_index = Some(active_ti - 1);
            }
        }
        self.sync_active_index_from_active_tab();
        true
    }

    pub fn split_active_terminal(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
    ) -> &TerminalInstance {
        let orientation = self
            .active_tab()
            .map(|t| t.split_orientation)
            .unwrap_or(SplitOrientation::Horizontal);
        self.split_active_terminal_with_orientation(title, shell, cwd, orientation)
    }

    pub fn split_active_terminal_with_orientation(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
        orientation: SplitOrientation,
    ) -> &TerminalInstance {
        let Some(tab_idx) = self.active_tab_index.filter(|&i| i < self.tabs.len()) else {
            return self.create_terminal(title, shell, cwd);
        };

        let inherited_shell = self
            .active_terminal()
            .map(|t| t.shell.clone())
            .unwrap_or_else(default_shell);
        let inherited_cwd = self
            .active_terminal()
            .map(|t| t.cwd.clone())
            .unwrap_or_else(|| PathBuf::from("."));

        let id = format!("term-{}", self.next_id);
        self.next_id += 1;

        let final_title = title.unwrap_or("Terminal");
        let final_shell = shell.unwrap_or(&inherited_shell);
        let final_cwd = cwd.unwrap_or(inherited_cwd);

        let mut inst = TerminalInstance::new(&id, final_title, final_shell, final_cwd);
        if self.default_max_scrollback != DEFAULT_MAX_SCROLLBACK {
            inst.set_max_scrollback(self.default_max_scrollback);
        }
        self.terminals.push(inst);
        self.active_index = Some(self.terminals.len() - 1);

        let tab = &mut self.tabs[tab_idx];
        tab.split_orientation = orientation;
        let insert_idx = (tab.active_pane_index + 1).min(tab.pane_ids.len());
        let mut ratios = tab.normalized_ratios();
        let active_ratio = ratios.get(tab.active_pane_index).copied().unwrap_or(1.0);
        let half = active_ratio * 0.5;
        if let Some(slot) = ratios.get_mut(tab.active_pane_index) {
            *slot = half;
        }
        tab.pane_ids.insert(insert_idx, id);
        ratios.insert(insert_idx, half);
        tab.split_ratios = ratios;
        tab.split_ratios = tab.normalized_ratios();
        tab.active_pane_index = insert_idx;

        self.terminals.last().unwrap()
    }

    pub fn resize_tab_divider(
        &mut self,
        tab_index: usize,
        divider_index: usize,
        delta_fraction: f32,
    ) -> bool {
        let Some(tab) = self.tabs.get_mut(tab_index) else {
            return false;
        };
        tab.resize_divider_by(divider_index, delta_fraction)
    }

    pub fn set_tab_divider_position(
        &mut self,
        tab_index: usize,
        divider_index: usize,
        position_fraction: f32,
    ) -> bool {
        let Some(tab) = self.tabs.get_mut(tab_index) else {
            return false;
        };
        tab.set_divider_position(divider_index, position_fraction)
    }

    pub fn set_tab_split_orientation(
        &mut self,
        tab_index: usize,
        orientation: SplitOrientation,
    ) -> bool {
        let Some(tab) = self.tabs.get_mut(tab_index) else {
            return false;
        };
        tab.split_orientation = orientation;
        true
    }

    pub fn rename_terminal(&mut self, id: &str, name: Option<String>) -> bool {
        let Some(term) = self.terminal_mut(id) else {
            return false;
        };
        term.rename(name);
        true
    }

    pub fn set_terminal_icon(&mut self, id: &str, icon: Option<String>) -> bool {
        let Some(term) = self.terminal_mut(id) else {
            return false;
        };
        term.set_icon(icon);
        true
    }

    pub fn set_terminal_color(&mut self, id: &str, color: Option<String>) -> bool {
        let Some(term) = self.terminal_mut(id) else {
            return false;
        };
        term.set_color(color);
        true
    }

    /// Move a terminal session into the editor area (removing it from bottom-panel tab groups
    /// without killing its PTY).
    pub fn move_terminal_to_editor(&mut self, id: &str) -> bool {
        let Some(term) = self.terminal_mut(id) else {
            return false;
        };
        if term.location == TerminalLocation::Editor {
            return true;
        }
        term.location = TerminalLocation::Editor;

        let mut removed_tab_idx = None;
        for (ti, tab) in self.tabs.iter_mut().enumerate() {
            if let Some(pos) = tab.pane_ids.iter().position(|pid| pid == id) {
                tab.pane_ids.remove(pos);
                if pos < tab.split_ratios.len() {
                    tab.split_ratios.remove(pos);
                }
                if tab.pane_ids.is_empty() {
                    removed_tab_idx = Some(ti);
                } else {
                    tab.split_ratios = tab.normalized_ratios();
                    if tab.active_pane_index >= tab.pane_ids.len() {
                        tab.active_pane_index = tab.pane_ids.len() - 1;
                    } else if tab.active_pane_index > pos {
                        tab.active_pane_index -= 1;
                    }
                }
                break;
            }
        }
        if let Some(ti) = removed_tab_idx {
            self.tabs.remove(ti);
            if self.tabs.is_empty() {
                self.active_tab_index = None;
            } else if let Some(active_ti) = self.active_tab_index {
                if active_ti >= self.tabs.len() {
                    self.active_tab_index = Some(self.tabs.len() - 1);
                } else if active_ti > ti {
                    self.active_tab_index = Some(active_ti - 1);
                }
            }
        }
        self.sync_active_index_from_active_tab();
        true
    }

    /// Move an editor-area terminal back into the bottom panel as its own active tab.
    pub fn move_terminal_to_panel(&mut self, id: &str) -> bool {
        let Some(pos) = self.terminals.iter().position(|t| t.id == id) else {
            return false;
        };
        self.terminals[pos].location = TerminalLocation::Panel;
        let already_in_tab = self
            .tabs
            .iter()
            .any(|tab| tab.pane_ids.iter().any(|pid| pid == id));
        if !already_in_tab {
            let tab_id = format!("tab-{}", self.next_tab_id);
            self.next_tab_id += 1;
            self.tabs.push(TerminalTab {
                id: tab_id,
                pane_ids: vec![id.to_string()],
                active_pane_index: 0,
                split_orientation: SplitOrientation::Horizontal,
                split_ratios: vec![1.0],
            });
            self.active_tab_index = Some(self.tabs.len() - 1);
        }
        self.set_active_terminal(id)
    }

    /// List all terminals currently hosted in the editor area.
    pub fn editor_terminals(&self) -> Vec<&TerminalInstance> {
        self.terminals
            .iter()
            .filter(|t| t.location == TerminalLocation::Editor)
            .collect()
    }

    /// Return IDs of terminals spawned before `current_env_revision` (for stale-env badges).
    pub fn stale_env_terminal_ids(&self, current_env_revision: u64) -> Vec<String> {
        self.terminals
            .iter()
            .filter(|t| !t.exited && t.is_env_stale(current_env_revision))
            .map(|t| t.id.clone())
            .collect()
    }

    /// Replace managed sessions and tabs from a [`TerminalSessionStore`] snapshot, advancing
    /// internal ID counters past any restored numeric suffixes to prevent collisions.
    pub fn replace_with_restored_state(
        &mut self,
        terminals: Vec<TerminalInstance>,
        mut tabs: Vec<TerminalTab>,
        active_terminal_id: Option<&str>,
        active_tab_index: Option<usize>,
    ) {
        let mut max_term_num = self.next_id.saturating_sub(1);
        for t in &terminals {
            if let Some(n) = t.id.strip_prefix("term-").and_then(|s| s.parse::<u32>().ok()) {
                max_term_num = max_term_num.max(n);
            }
        }
        let mut max_tab_num = self.next_tab_id.saturating_sub(1);
        for tab in &mut tabs {
            if let Some(n) = tab.id.strip_prefix("tab-").and_then(|s| s.parse::<u32>().ok()) {
                max_tab_num = max_tab_num.max(n);
            }
            tab.split_ratios = tab.normalized_ratios();
        }
        self.next_id = max_term_num.saturating_add(1);
        self.next_tab_id = max_tab_num.saturating_add(1);
        self.terminals = terminals;
        self.tabs = tabs;
        self.active_tab_index = active_tab_index
            .filter(|&i| i < self.tabs.len())
            .or_else(|| (!self.tabs.is_empty()).then_some(0));
        self.active_index = active_terminal_id
            .and_then(|id| self.terminals.iter().position(|t| t.id == id))
            .or_else(|| {
                self.active_tab_index
                    .and_then(|ti| self.tabs.get(ti))
                    .and_then(|t| t.active_pane_id())
                    .and_then(|pid| self.terminals.iter().position(|t| t.id == pid))
            })
            .or_else(|| (!self.terminals.is_empty()).then_some(0));
    }

    pub fn set_active_pane(&mut self, pane_index: usize) -> bool {
        let Some(tab_idx) = self.active_tab_index else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return false;
        };
        if pane_index >= tab.pane_ids.len() {
            return false;
        }
        tab.active_pane_index = pane_index;
        self.sync_active_index_from_active_tab();
        true
    }

    pub fn focus_next_pane(&mut self) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        if tab.pane_ids.is_empty() {
            return false;
        }
        let next = (tab.active_pane_index + 1) % tab.pane_ids.len();
        self.set_active_pane(next)
    }

    pub fn focus_prev_pane(&mut self) -> bool {
        let Some(tab) = self.active_tab() else {
            return false;
        };
        if tab.pane_ids.is_empty() {
            return false;
        }
        let prev = if tab.active_pane_index == 0 {
            tab.pane_ids.len() - 1
        } else {
            tab.active_pane_index - 1
        };
        self.set_active_pane(prev)
    }

    pub fn active_tab_terminals(&self) -> Vec<&TerminalInstance> {
        let Some(tab) = self.active_tab() else {
            return Vec::new();
        };
        tab.pane_ids
            .iter()
            .filter_map(|pid| self.terminal(pid))
            .collect()
    }

    pub fn active_pane_index(&self) -> Option<usize> {
        self.active_tab().map(|t| t.active_pane_index)
    }

    pub fn close_active_terminal(&mut self) -> Option<String> {
        let id = self.active_terminal()?.id.clone();
        if self.close_terminal(&id) {
            Some(id)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_terminal_manager() {
        let mut mgr = TerminalManager::new();
        let _t1 = mgr.create_terminal(Some("bash"), Some("/bin/bash"), None);
        assert_eq!(mgr.terminals().len(), 1);

        let t2_id = {
            let t2 = mgr.create_terminal(Some("zsh"), Some("/bin/zsh"), None);
            assert_eq!(t2.title, "zsh");
            t2.id.clone()
        };
        assert_eq!(mgr.terminals().len(), 2);

        mgr.close_terminal(&t2_id);
        assert_eq!(mgr.terminals().len(), 1);
        assert_eq!(mgr.active_terminal().unwrap().title, "bash");

        // Test closing preceding terminal preserves active terminal
        let t1_id = mgr.terminals()[0].id.clone();
        let _t3 = mgr.create_terminal(Some("fish"), Some("/bin/fish"), None);
        assert_eq!(mgr.active_terminal().unwrap().title, "fish");
        assert_eq!(mgr.terminals().len(), 2);

        // Close preceding terminal (t1)
        mgr.close_terminal(&t1_id);
        assert_eq!(mgr.terminals().len(), 1);
        assert_eq!(mgr.active_terminal().unwrap().title, "fish");
    }

    #[test]
    fn test_terminal_input_editing_and_utf8() {
        let mut term = TerminalInstance::new("t1", "sh", "/bin/sh", PathBuf::from("."));
        term.insert_str("echo 🚀");
        assert_eq!(term.input_buffer, "echo 🚀");
        assert_eq!(term.cursor_pos, 6);
        assert_eq!(term.input_before_cursor(), "echo 🚀");

        assert!(term.move_cursor_left());
        assert_eq!(term.cursor_pos, 5);
        term.insert_char('!');
        assert_eq!(term.input_buffer, "echo !🚀");
        assert_eq!(term.cursor_pos, 6);

        assert!(term.delete());
        assert_eq!(term.input_buffer, "echo !");
        assert!(term.backspace());
        assert_eq!(term.input_buffer, "echo ");

        term.move_cursor_home();
        assert_eq!(term.cursor_pos, 0);
        term.insert_char('#');
        assert_eq!(term.input_buffer, "#echo ");

        term.move_cursor_end();
        assert_eq!(term.cursor_pos, 6);
        term.clear_input();
        assert!(term.input_buffer.is_empty());
        assert_eq!(term.cursor_pos, 0);
    }

    #[test]
    fn test_terminal_command_history_and_draft_preservation() {
        let mut term = TerminalInstance::new("t1", "sh", "/bin/sh", PathBuf::from("."));
        term.insert_str("pwd");
        let _ = term.submit_input();
        term.insert_str("pwd");
        let _ = term.submit_input();
        // Consecutive duplicate should be deduplicated
        assert_eq!(term.command_history, vec!["pwd"]);

        term.insert_str("echo hi");
        let _ = term.submit_input();
        assert_eq!(term.command_history, vec!["pwd", "echo hi"]);

        term.insert_str("draft");
        assert!(term.history_up());
        assert_eq!(term.input_buffer, "echo hi");
        assert!(term.history_up());
        assert_eq!(term.input_buffer, "pwd");
        assert!(!term.history_up());

        assert!(term.history_down());
        assert_eq!(term.input_buffer, "echo hi");
        assert!(term.history_down());
        assert_eq!(term.input_buffer, "draft");
        assert!(!term.history_down());
    }

    #[test]
    fn test_terminal_builtins_cd_pwd_clear_exit() {
        let tmp = std::env::temp_dir().join(format!("rustcode_term_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let canonical_tmp = std::fs::canonicalize(&tmp).unwrap();

        let mut term = TerminalInstance::new("t1", "sh", "/bin/sh", std::env::current_dir().unwrap());
        let pwd1 = term.execute_command("pwd");
        assert_eq!(pwd1.exit_code, Some(0));

        let cd_ok = term.execute_command(&format!("cd \"{}\"", tmp.display()));
        assert_eq!(cd_ok.exit_code, Some(0));
        assert_eq!(term.cwd, canonical_tmp);

        let pwd2 = term.execute_command("pwd");
        assert!(pwd2.stdout.contains(&canonical_tmp.display().to_string()));

        let cd_bad = term.execute_command("cd /nonexistent_rustcode_dir_xyz");
        assert_eq!(cd_bad.exit_code, Some(1));
        assert_eq!(term.cwd, canonical_tmp);

        let clear_res = term.execute_command("clear");
        assert_eq!(clear_res.exit_code, Some(0));
        assert!(term.lines.is_empty());

        let exit_res = term.execute_command("exit 42");
        assert!(exit_res.exited);
        assert_eq!(exit_res.exit_code, Some(42));
        assert!(term.exited);
        assert_eq!(term.last_exit_code, Some(42));
        assert_eq!(term.exit_code, Some(42));
        assert!(term.lines.iter().any(|l| l.contains("[Process exited]")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_terminal_pure_rust_command_execution_and_timeout() {
        #[cfg(windows)]
        let shell = default_shell();
        #[cfg(not(windows))]
        let shell = "/bin/sh".to_string();
        let mut term = TerminalInstance::new("t1", "sh", &shell, PathBuf::from("."));
        term.insert_str("echo hello_rustcode");
        let res = term.submit_input();
        assert_eq!(res.exit_code, Some(0));
        assert!(!res.timed_out);
        assert!(term.lines.iter().any(|l| l.contains("hello_rustcode")));

        term.set_command_timeout(Duration::from_millis(50));
        #[cfg(windows)]
        let sleep_cmd = "ping -n 4 127.0.0.1 >NUL";
        #[cfg(not(windows))]
        let sleep_cmd = "sleep 2";
        term.insert_str(sleep_cmd);
        let timeout_res = term.submit_input();
        assert!(timeout_res.timed_out);
        assert_eq!(timeout_res.exit_code, None);
        assert!(term.lines.iter().any(|l| l.contains("timed out")));
    }

    #[test]
    fn test_terminal_manager_tabs_splits_and_mut() {
        let mut mgr = TerminalManager::new();
        let t1_id = mgr
            .create_terminal(Some("sh1"), Some("/bin/sh"), Some(PathBuf::from("/tmp")))
            .id
            .clone();
        let t2_id = mgr
            .create_terminal(Some("sh2"), Some("/bin/sh"), Some(PathBuf::from("/")))
            .id
            .clone();
        assert_eq!(mgr.tabs().len(), 2);
        assert_eq!(mgr.tab_count(), 2);
        assert_eq!(mgr.terminal_count(), 2);
        assert_eq!(mgr.active_tab_index(), Some(1));

        assert!(mgr.set_active_tab(0));
        assert_eq!(mgr.active_terminal().unwrap().id, t1_id);

        let split_id = mgr.split_active_terminal(Some("split"), None, None).id.clone();
        assert_eq!(mgr.tabs().len(), 2);
        assert_eq!(mgr.active_tab_terminals().len(), 2);
        assert_eq!(mgr.terminal(&split_id).unwrap().cwd, PathBuf::from("/tmp"));
        assert_eq!(mgr.active_terminal().unwrap().id, split_id);

        assert!(mgr.focus_prev_pane());
        assert_eq!(mgr.active_terminal().unwrap().id, t1_id);
        assert!(mgr.focus_next_pane());
        assert_eq!(mgr.active_terminal().unwrap().id, split_id);

        mgr.active_terminal_mut().unwrap().insert_str("echo split");
        assert_eq!(mgr.terminal_mut(&split_id).unwrap().input_buffer, "echo split");

        assert!(mgr.set_active_terminal(&t2_id));
        assert_eq!(mgr.active_tab_index(), Some(1));

        assert!(mgr.set_active_tab(0));
        assert!(mgr.close_terminal(&split_id));
        assert_eq!(mgr.tabs().len(), 2);
        assert_eq!(mgr.active_tab_terminals().len(), 1);
        assert_eq!(mgr.active_terminal().unwrap().id, t1_id);

        assert_eq!(mgr.close_active_terminal(), Some(t1_id));
        assert_eq!(mgr.tabs().len(), 1);
        assert_eq!(mgr.tab_count(), 1);
        assert_eq!(mgr.terminal_count(), 1);
        assert_eq!(mgr.active_terminal().unwrap().id, t2_id);
    }

    #[test]
    fn test_terminal_timeout_forked_grandchild_no_pipe_hang() {
        #[cfg(windows)]
        let shell = default_shell();
        #[cfg(not(windows))]
        let shell = "/bin/sh".to_string();
        let mut term = TerminalInstance::new("t1", "sh", &shell, PathBuf::from("."));
        term.set_command_timeout(Duration::from_millis(50));

        // Do NOT redirect stdout away so the grandchild inherits both stdout & stderr pipes.
        #[cfg(windows)]
        let cmd = "ping -n 4 127.0.0.1 & echo after";
        #[cfg(not(windows))]
        let cmd = "sleep 2; echo after";

        let start = Instant::now();
        let res = term.execute_command(cmd);
        let elapsed = start.elapsed();

        assert!(res.timed_out);
        assert!(res.exit_code.is_none());
        assert!(
            elapsed < Duration::from_millis(500),
            "expected forked-grandchild timeout to return in <500ms, took {:?}",
            elapsed
        );
    }

    #[test]
    fn windows_console_path_titles_show_the_process_name() {
        assert_eq!(short_process_title(r"C:\WINDOWS\system32\cmd.exe"), "cmd");
        assert_eq!(
            short_process_title(r"Administrator: C:\Program Files\PowerShell\7\pwsh.EXE"),
            "pwsh"
        );
        assert_eq!(short_process_title("pwsh.exe"), "pwsh");
        // Titles a shell sets on purpose are kept as they are.
        assert_eq!(short_process_title("user@host: ~/src"), "user@host: ~/src");
        assert_eq!(short_process_title("vim notes.txt"), "vim notes.txt");
    }

    #[test]
    fn test_has_shell_meta_detects_dollar_ampersand_newline() {
        assert!(has_shell_meta("cd $HOME"));
        assert!(has_shell_meta("export A=$B"));
        assert!(has_shell_meta("sleep 1 &"));
        assert!(has_shell_meta("echo a\necho b"));
        assert!(!has_shell_meta("cd ~"));
        assert!(!has_shell_meta("pwd"));
    }

    #[test]
    fn test_shell_kind_detection_and_cd_then_exec_with_env() {
        assert_eq!(shell_kind("cmd"), ShellKind::Cmd);
        assert_eq!(shell_kind("cmd.exe"), ShellKind::Cmd);
        assert_eq!(shell_kind(r"C:\Windows\System32\cmd.exe"), ShellKind::Cmd);
        assert_eq!(shell_kind("powershell.exe"), ShellKind::PowerShell);
        assert_eq!(shell_kind("pwsh"), ShellKind::PowerShell);
        assert_eq!(shell_kind("/bin/sh"), ShellKind::Posix);
        assert_eq!(shell_kind(r"C:\Program Files\Git\bin\bash.exe"), ShellKind::Posix);

        let tmp = std::env::temp_dir().join(format!(
            "rustcode_term_cwd_exec_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let marker = tmp.join("marker_ok.txt");
        std::fs::write(&marker, "present").unwrap();

        let mut term = TerminalInstance::new("t1", "shell", &default_shell(), PathBuf::from("."));
        let cd_res = term.execute_command(&format!("cd \"{}\"", tmp.display()));
        assert_eq!(cd_res.exit_code, Some(0));

        // Verify spawned shell runs in the canonicalized cwd (even on Windows where canonicalize adds \\?\)
        #[cfg(windows)]
        let check_cmd = "if exist marker_ok.txt echo FOUND_MARKER";
        #[cfg(not(windows))]
        let check_cmd = "test -f marker_ok.txt && echo FOUND_MARKER";
        let exec_res = term.execute_command(check_cmd);
        assert_eq!(exec_res.exit_code, Some(0));
        assert!(
            exec_res.stdout.contains("FOUND_MARKER"),
            "expected FOUND_MARKER in stdout, got stdout={:?} stderr={:?}",
            exec_res.stdout,
            exec_res.stderr
        );

        // Verify export env var propagates to child shell
        assert_eq!(
            term.execute_command("export RUSTCODE_XPLAT_TEST=hello_env").exit_code,
            Some(0)
        );
        #[cfg(windows)]
        let env_cmd = "echo %RUSTCODE_XPLAT_TEST%";
        #[cfg(not(windows))]
        let env_cmd = "echo $RUSTCODE_XPLAT_TEST";
        let env_res = term.execute_command(env_cmd);
        assert_eq!(env_res.exit_code, Some(0));
        assert!(
            env_res.stdout.contains("hello_env"),
            "expected hello_env in stdout, got {:?}",
            env_res.stdout
        );

        // Verify multiline command execution (especially cmd.exe where raw /C truncates at \n)
        let multi = term.execute_command("echo line_one\necho line_two");
        assert_eq!(multi.exit_code, Some(0));
        assert!(
            multi.stdout.contains("line_one") && multi.stdout.contains("line_two"),
            "expected both lines in stdout, got {:?}",
            multi.stdout
        );

        // Verify missing configured shell (including pwsh when absent) falls back cleanly
        let mut missing_shell_term =
            TerminalInstance::new("t2", "missing", "nonexistent_rustcode_shell_xyz", PathBuf::from("."));
        let fallback_res = missing_shell_term.execute_command("echo fallback_ok");
        assert_eq!(fallback_res.exit_code, Some(0));
        assert!(fallback_res.stdout.contains("fallback_ok"));

        let mut pwsh_term = TerminalInstance::new("t3", "pwsh", "pwsh", PathBuf::from("."));
        // Allow headroom for cold .NET `pwsh` startup under parallel CI test load.
        pwsh_term.set_command_timeout(Duration::from_millis(20_000));
        let pwsh_fallback = pwsh_term.execute_command("echo pwsh_or_fallback_ok");
        assert_eq!(
            pwsh_fallback.exit_code,
            Some(0),
            "pwsh should execute if installed or fall back cleanly; timed_out={} stderr={:?}",
            pwsh_fallback.timed_out,
            pwsh_fallback.stderr
        );
        assert!(pwsh_fallback.stdout.contains("pwsh_or_fallback_ok"));

        // Verify non-ASCII directory cd + subprocess execution
        let unicode_dir = tmp.join("café_λ_dir");
        std::fs::create_dir_all(&unicode_dir).unwrap();
        std::fs::write(unicode_dir.join("u_marker.txt"), "ok").unwrap();
        assert_eq!(
            term.execute_command(&format!("cd \"{}\"", unicode_dir.display()))
                .exit_code,
            Some(0)
        );
        #[cfg(windows)]
        let u_cmd = "if exist u_marker.txt echo UNICODE_CWD_OK";
        #[cfg(not(windows))]
        let u_cmd = "test -f u_marker.txt && echo UNICODE_CWD_OK";
        let u_res = term.execute_command(u_cmd);
        assert_eq!(u_res.exit_code, Some(0));
        assert!(u_res.stdout.contains("UNICODE_CWD_OK"));

        #[cfg(windows)]
        {
            // Embedded quotes + pipe under cmd.exe /D /S /C
            let mut cmd_term = TerminalInstance::new("t_cmd", "cmd", "cmd.exe", PathBuf::from("."));
            let pipe_res = cmd_term.execute_command(r#"echo "a & b" | findstr a"#);
            assert_eq!(pipe_res.exit_code, Some(0));
            assert!(
                pipe_res.stdout.contains("a & b"),
                "expected quoted ampersand preserved across pipe, got {:?}",
                pipe_res.stdout
            );

            // Live PowerShell end-to-end execution (env propagation, cwd, multiline)
            if find_in_path("powershell.exe") {
                let mut ps_term =
                    TerminalInstance::new("t_ps", "powershell", "powershell.exe", PathBuf::from("."));
                ps_term.set_command_timeout(Duration::from_millis(20_000));
                assert_eq!(
                    ps_term
                        .execute_command(&format!("cd \"{}\"", tmp.display()))
                        .exit_code,
                    Some(0)
                );
                assert_eq!(
                    ps_term
                        .execute_command("export RUSTCODE_PS_TEST=ps_env_ok")
                        .exit_code,
                    Some(0)
                );
                let ps_res = ps_term.execute_command(
                    "if (Test-Path marker_ok.txt) { Write-Output \"PS_FOUND:$env:RUSTCODE_PS_TEST\" }\nWrite-Output 'PS_LINE_2'",
                );
                assert_eq!(
                    ps_res.exit_code,
                    Some(0),
                    "powershell failed: stdout={:?} stderr={:?}",
                    ps_res.stdout,
                    ps_res.stderr
                );
                assert!(ps_res.stdout.contains("PS_FOUND:ps_env_ok"), "stdout={:?}", ps_res.stdout);
                assert!(ps_res.stdout.contains("PS_LINE_2"), "stdout={:?}", ps_res.stdout);
            }
        }

        // Verify `cd ~` resolves user home directory on both Unix (HOME) and Windows (USERPROFILE)
        if let Some(expected_home) = user_home_dir().filter(|h| h.is_dir()) {
            let home_cd = term.execute_command("cd ~");
            assert_eq!(home_cd.exit_code, Some(0));
            let canon_home = std::fs::canonicalize(&expected_home)
                .unwrap_or_else(|_| lexical_normalize_path(&expected_home));
            assert_eq!(term.cwd, canon_home);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    // -------------------------------------------------------------------------
    // Phase 8 M4 Unit Tests: HeadlessPtyBackend, alacritty_terminal VT100/xterm,
    // resize clamping, scrollback, and PortablePtyBackend interactive shell
    // -------------------------------------------------------------------------

    #[test]
    fn test_headless_pty_backend_echo_resize_signals_and_exit() {
        let pty = HeadlessPtyBackend::new(24, 80).with_echo(true);
        let pty_handle = pty.clone();

        let mut term = TerminalInstance::new("pty-h", "headless", "sh", PathBuf::from("."))
            .with_pty(Box::new(pty));
        assert!(term.has_pty());
        assert!(pty_handle.is_alive());

        term.send_pty_input(b"echo HEADLESS_OK\r\n").unwrap();
        assert_eq!(pty_handle.written_input(), b"echo HEADLESS_OK\r\n");
        assert!(term.poll_pty());

        let snap = term.grid_snapshot();
        assert_eq!(snap.rows, 24);
        assert_eq!(snap.cols, 80);
        assert!(snap
            .visible_lines()
            .iter()
            .any(|l| l.contains("HEADLESS_OK")));

        term.send_ctrl_c().unwrap();
        assert_eq!(pty_handle.signals(), vec![TerminalSignal::Interrupt]);
        assert!(term.poll_pty());

        term.resize(12, 40).unwrap();
        assert_eq!(pty_handle.size(), (12, 40));
        assert_eq!(term.grid_snapshot().rows, 12);
        assert_eq!(term.grid_snapshot().cols, 40);

        pty_handle.simulate_exit(9);
        assert!(term.poll_pty());
        assert!(term.exited);
        assert_eq!(term.exit_code, Some(9));
        assert_eq!(term.exit_code(), Some(9));
        assert_eq!(term.last_exit_code, Some(9));
        assert!(term.send_pty_input(b"more").is_err());
    }

    #[test]
    fn test_alacritty_ansi_sgr_16_256_truecolor_and_styles() {
        let mut term = TerminalInstance::new("vt-colors", "vt", "sh", PathBuf::from("."));

        // SGR 16 red fg + green bg + bold/italic/underline
        term.feed_vt_bytes(b"\x1b[1;3;4;31;42mA\x1b[0m");
        // SGR 256 color (fg index 196 -> [255,0,0], bg index 21 -> [0,0,255])
        term.feed_vt_bytes(b"\x1b[38;5;196;48;5;21mB\x1b[0m");
        // Truecolor RGB (fg [10,20,30], bg [40,50,60])
        term.feed_vt_bytes(b"\x1b[38;2;10;20;30;48;2;40;50;60mC\x1b[0m");

        let snap = term.grid_snapshot();
        let a = snap.cell(0, 0).unwrap();
        assert_eq!(a.ch, 'A');
        assert_eq!(a.fg, [205, 49, 49, 255]);
        assert_eq!(a.bg, [13, 188, 121, 255]);
        assert!(a.bold);
        assert!(a.italic);
        assert!(a.underline);

        let b = snap.cell(0, 1).unwrap();
        assert_eq!(b.ch, 'B');
        assert_eq!(b.fg, [255, 0, 0, 255]);
        assert_eq!(b.bg, [0, 0, 255, 255]);
        assert!(!b.bold);
        assert!(!b.italic);
        assert!(!b.underline);

        let c = snap.cell(0, 2).unwrap();
        assert_eq!(c.ch, 'C');
        assert_eq!(c.fg, [10, 20, 30, 255]);
        assert_eq!(c.bg, [40, 50, 60, 255]);
    }

    #[test]
    fn test_alacritty_cursor_move_clear_screen_and_alt_screen() {
        let mut term = TerminalInstance::new("vt-nav", "vt", "sh", PathBuf::from("."));
        term.feed_vt_bytes(b"PRIMARY_TEXT");
        // Cursor positioning: 1-based row 2, col 5 -> 0-based row 1, col 4
        term.feed_vt_bytes(b"\x1b[2;5HX");
        let snap1 = term.grid_snapshot();
        assert_eq!(snap1.cell(1, 4).unwrap().ch, 'X');
        assert_eq!(snap1.cursor_row, 1);
        assert_eq!(snap1.cursor_col, 5);
        assert!(snap1.cursor_visible);
        assert!(!snap1.alt_screen);

        // Switch to alternate screen, write, then return to primary screen
        term.feed_vt_bytes(b"\x1b[?1049h\x1b[1;1HALT_ONLY");
        let snap_alt = term.grid_snapshot();
        assert!(snap_alt.alt_screen);
        assert_eq!(snap_alt.row_text(0).unwrap(), "ALT_ONLY");

        term.feed_vt_bytes(b"\x1b[?1049l");
        let snap_restored = term.grid_snapshot();
        assert!(!snap_restored.alt_screen);
        assert_eq!(snap_restored.row_text(0).unwrap(), "PRIMARY_TEXT");
        assert_eq!(snap_restored.cell(1, 4).unwrap().ch, 'X');

        // Clear screen (\x1b[2J) and home (\x1b[H)
        term.feed_vt_bytes(b"\x1b[2J\x1b[H");
        let snap_cleared = term.grid_snapshot();
        assert!(snap_cleared.row_text(0).unwrap().is_empty());
        assert!(snap_cleared.row_text(1).unwrap().is_empty());
        assert_eq!(snap_cleared.cursor_row, 0);
        assert_eq!(snap_cleared.cursor_col, 0);

        // Hide cursor (\x1b[?25l) and show cursor (\x1b[?25h)
        term.feed_vt_bytes(b"\x1b[?25l");
        assert!(!term.grid_snapshot().cursor_visible);
        term.feed_vt_bytes(b"\x1b[?25h");
        assert!(term.grid_snapshot().cursor_visible);
    }

    #[test]
    fn test_vt_resize_clamping_and_scrollback_limit() {
        let pty = HeadlessPtyBackend::new(24, 80);
        let pty_handle = pty.clone();
        let mut term = TerminalInstance::new("vt-scroll", "vt", "sh", PathBuf::from("."))
            .with_pty(Box::new(pty));

        // Zero dimensions clamp safely >= 1 without panicking
        term.resize(0, 0).unwrap();
        let clamped = term.grid_snapshot();
        assert!(clamped.rows >= 1);
        assert!(clamped.cols >= 1);
        assert!(pty_handle.size().0 >= 1 && pty_handle.size().1 >= 1);

        // Resize to 5x40 and emit > DEFAULT_MAX_SCROLLBACK lines
        term.resize(5, 40).unwrap();
        let mut batch = String::new();
        for i in 0..(DEFAULT_MAX_SCROLLBACK + 150) {
            batch.push_str(&format!("hist_{:04}\r\n", i));
        }
        term.feed_vt_bytes(batch.as_bytes());

        let snap = term.grid_snapshot();
        assert!(snap.history_size <= DEFAULT_MAX_SCROLLBACK);
        assert_eq!(snap.history_size, DEFAULT_MAX_SCROLLBACK);

        // Scroll up into history and back to bottom
        term.scroll_display(10);
        let scrolled = term.grid_snapshot();
        assert_eq!(scrolled.display_offset, 10);
        assert!(!scrolled.cursor_visible);

        term.grid_mut().scroll_to_bottom();
        let bottom = term.grid_snapshot();
        assert_eq!(bottom.display_offset, 0);
    }

    #[test]
    fn test_portable_pty_interactive_shell_echo_and_exit() {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut term =
            TerminalInstance::new_pty("real-pty", "shell", &default_shell(), cwd, 24, 80)
                .expect("PortablePtyBackend should spawn OS shell");
        assert!(term.has_pty());

        // Resize real PTY safely
        term.resize(20, 90).unwrap();
        assert_eq!(term.grid_snapshot().rows, 20);
        assert_eq!(term.grid_snapshot().cols, 90);

        // Write interactive command and verify grid updates with output
        term.send_pty_input(b"echo PHASE8_PTY_OK\r").unwrap();

        let deadline = Instant::now() + Duration::from_secs(8);
        let mut found_echo = false;
        while Instant::now() < deadline {
            let _ = term.poll_pty();
            if term
                .grid_snapshot()
                .visible_lines()
                .iter()
                .any(|line| line.trim() == "PHASE8_PTY_OK" || line.contains("PHASE8_PTY_OK"))
            {
                found_echo = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            found_echo,
            "expected PHASE8_PTY_OK in PTY grid, got: {:?}",
            term.grid_snapshot().visible_lines()
        );

        // Exit shell with explicit exit code and verify propagation
        term.send_pty_input(b"exit 7\r").unwrap();
        let exit_deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < exit_deadline && !term.exited {
            let _ = term.poll_pty();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(term.exited, "expected PTY shell to exit");
        assert_eq!(term.exit_code, Some(7));
        assert_eq!(term.last_exit_code, Some(7));
    }

    #[test]
    fn test_local_headless_and_override_pty_spawner_factories() {
        struct LabeledSpawner(&'static str);
        impl PtySpawner for LabeledSpawner {
            fn spawn_pty(
                &self,
                _shell: Option<&str>,
                _cwd: &Path,
                _env: &BTreeMap<String, String>,
                rows: u16,
                cols: u16,
            ) -> Result<Box<dyn PtyBackend>, String> {
                Ok(Box::new(HeadlessPtyBackend::new(rows, cols).with_echo(true)))
            }

            fn label(&self) -> Option<String> {
                Some(self.0.to_string())
            }
        }

        let mut mgr = TerminalManager::new();
        assert!(!mgr.has_pty_spawner());
        assert!(!mgr.has_default_pty_spawner());
        assert_eq!(mgr.pty_spawner_label(), None);

        // Without spawner, create_configured_terminal creates a non-PTY terminal
        let plain_id = mgr
            .create_configured_terminal(Some("plain"), None, None, 24, 80)
            .id
            .clone();
        assert!(!mgr.terminal(&plain_id).unwrap().has_pty());

        // Install default headless spawner (no label -> local-like semantics)
        mgr.set_default_pty_spawner(Some(Arc::new(HeadlessPtySpawner::new().with_echo(true))));
        assert!(mgr.has_pty_spawner());
        assert!(mgr.has_default_pty_spawner());
        assert_eq!(mgr.pty_spawner_label(), None);

        // Upgrading existing non-PTY terminal attaches PTY via default spawner
        assert!(mgr.ensure_pty_for_terminal(&plain_id, 20, 70).unwrap());
        assert!(mgr.terminal(&plain_id).unwrap().has_pty());
        // Second ensure is a no-op
        assert!(!mgr.ensure_pty_for_terminal(&plain_id, 20, 70).unwrap());

        // Creating and splitting configured terminals attach PTYs automatically
        let t2_id = mgr
            .create_configured_terminal(Some("pty"), None, None, 24, 80)
            .id
            .clone();
        assert!(mgr.terminal(&t2_id).unwrap().has_pty());

        let split_id = mgr
            .split_configured_terminal(Some("split"), None, None, 24, 40)
            .id
            .clone();
        assert!(mgr.terminal(&split_id).unwrap().has_pty());

        // Override spawner (simulating RemotePtySpawner) takes precedence and restores default on clear
        mgr.set_pty_spawner(Some(Arc::new(LabeledSpawner("SSH: build-box"))));
        assert_eq!(mgr.pty_spawner_label().as_deref(), Some("SSH: build-box"));
        mgr.set_pty_spawner(None);
        assert!(mgr.has_pty_spawner());
        assert_eq!(mgr.pty_spawner_label(), None);

        // LocalPtySpawner creates a real OS PTY without setting a remote label
        let local = LocalPtySpawner::new();
        assert_eq!(local.label(), None);
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut real_mgr = TerminalManager::new();
        real_mgr.set_default_pty_spawner(Some(Arc::new(local)));
        let real_id = real_mgr
            .create_configured_terminal(Some("local-os"), None, Some(cwd), 24, 80)
            .id
            .clone();
        assert!(
            real_mgr.terminal(&real_id).unwrap().has_pty(),
            "LocalPtySpawner must attach a real OS PortablePtyBackend"
        );
    }

    #[test]
    fn test_session_store_persistence_bounded_scrollback_and_live_reattach() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_session_store_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store_path = dir.join("sessions.json");
        let registry = LiveSessionRegistry::new();
        let store = TerminalSessionStore::new(&store_path)
            .with_max_scrollback(5)
            .with_live_registry(registry.clone());

        let mut mgr = TerminalManager::new();
        let live_pty = HeadlessPtyBackend::new(24, 80).with_echo(true);
        let live_handle = live_pty.clone();
        let t1_id = mgr
            .create_terminal(Some("build"), Some("pwsh"), Some(PathBuf::from("/work/app")))
            .id
            .clone();
        {
            let t1 = mgr.terminal_mut(&t1_id).unwrap();
            t1.attach_pty(Box::new(live_pty));
            t1.rename(Some("My \"Build\"\tShell".to_string()));
            t1.set_icon(Some("rocket".to_string()));
            t1.set_color(Some("terminal.ansiCyan".to_string()));
            t1.env_vars.insert("FOO".to_string(), "bar\\baz".to_string());
            t1.command_history.push("cargo test".to_string());
            for i in 0..12 {
                t1.feed_vt_bytes(format!("out_line_{i:02}\r\n").as_bytes());
            }
        }
        let t2_id = mgr
            .split_active_terminal_with_orientation(
                Some("logs"),
                Some("bash"),
                None,
                SplitOrientation::Vertical,
            )
            .id
            .clone();
        assert!(mgr.set_tab_divider_position(0, 0, 0.3));

        // Transient terminals must not be persisted
        let trans_id = mgr.create_terminal(Some("temp"), None, None).id.clone();
        mgr.terminal_mut(&trans_id).unwrap().is_transient = true;

        // Editor-area terminal preserves location
        let ed_id = mgr.create_terminal(Some("editor-sh"), None, None).id.clone();
        assert!(mgr.move_terminal_to_editor(&ed_id));

        assert_eq!(store.save_manager(&mgr).unwrap(), 3);
        assert_eq!(store.detach_live_sessions(&mut mgr), 1);
        assert!(registry.contains(&t1_id));

        // Simulate background output arriving while detached
        live_handle.push_output(b"WHILE_DETACHED_OK\r\n");

        let mut restored_mgr = TerminalManager::new();
        let report = store.restore_into_manager(&mut restored_mgr, false).unwrap();
        assert_eq!(report.restored_count, 3);
        assert_eq!(report.reattached_live_count, 1);
        assert!(restored_mgr.terminal(&trans_id).is_none());

        let rt1 = restored_mgr.terminal(&t1_id).unwrap();
        assert!(rt1.has_pty(), "live PTY should be reattached");
        assert_eq!(rt1.display_title(), "My \"Build\"\tShell");
        assert_eq!(rt1.icon.as_deref(), Some("rocket"));
        assert_eq!(rt1.color.as_deref(), Some("terminal.ansiCyan"));
        assert_eq!(rt1.env_vars.get("FOO").map(String::as_str), Some("bar\\baz"));
        assert!(
            rt1.all_text_lines().iter().any(|l| l.contains("WHILE_DETACHED_OK")),
            "expected buffered detached output after reattach"
        );

        let loaded = store.load().unwrap().unwrap();
        let s1 = loaded.sessions.iter().find(|s| s.id == t1_id).unwrap();
        assert!(s1.scrollback_lines.len() <= 5, "scrollback must be bounded");
        assert!(restored_mgr.terminal(&t2_id).is_some());
        let tab0 = &restored_mgr.tabs()[0];
        assert_eq!(tab0.split_orientation, SplitOrientation::Vertical);
        assert!((tab0.normalized_ratios()[0] - 0.3).abs() < 0.02);
        assert_eq!(
            restored_mgr.terminal(&ed_id).unwrap().location,
            TerminalLocation::Editor
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_configurable_scrollback_shrink_modes_osc8_and_palette() {
        let mut mgr = TerminalManager::new();
        mgr.set_default_max_scrollback(25, false);
        let id = mgr.create_terminal(Some("vt"), None, None).id.clone();
        let term = mgr.terminal_mut(&id).unwrap();
        term.resize(4, 60).unwrap();
        for i in 0..80 {
            term.feed_vt_bytes(format!("row_{i:03}\r\n").as_bytes());
        }
        assert!(term.grid().history_size() <= 25);

        // Shrinking scrollback on existing terminal immediately trims history
        mgr.set_default_max_scrollback(8, true);
        assert!(mgr.terminal(&id).unwrap().grid().history_size() <= 8);

        // DECCKM, DECSET 2004 bracketed paste, SGR 1006 mouse tracking, and OSC 8 hyperlinks
        let term = mgr.terminal_mut(&id).unwrap();
        term.feed_vt_bytes(b"\x1b[?1h\x1b[?2004h\x1b[?1002h\x1b[?1006h");
        let modes = term.input_modes();
        assert!(modes.app_cursor);
        assert!(modes.bracketed_paste);
        assert_eq!(modes.mouse_protocol, TerminalMouseProtocol::ButtonEvent);
        assert!(modes.sgr_mouse);

        term.feed_vt_bytes(
            b"\x1b[2J\x1b[H\x1b]8;id=doc1;https://docs.rs/serde\x07serde\x1b]8;;\x07",
        );
        let snap = term.grid_snapshot();
        let hl = snap.hyperlink_at(0, 2).expect("OSC 8 hyperlink on row 0 col 2");
        assert_eq!(hl.uri, "https://docs.rs/serde");
        assert_eq!(hl.start_col, 0);
        assert_eq!(hl.end_col, 5);

        // Custom color palette overrides named ANSI colors without affecting truecolor
        let mut pal = TerminalColorPalette::default();
        pal.ansi[1] = [250, 10, 20, 255];
        term.grid_mut().set_palette(Some(pal));
        term.feed_vt_bytes(b"\x1b[2J\x1b[H\x1b[31mR\x1b[38;2;7;8;9mT\x1b[0m");
        let snap2 = term.grid_snapshot();
        assert_eq!(snap2.cell(0, 0).unwrap().fg, [250, 10, 20, 255]);
        assert_eq!(snap2.cell(0, 1).unwrap().fg, [7, 8, 9, 255]);
    }

    #[test]
    fn test_pty_spawner_forwards_shell_args_and_runtime_shell_integration_opt_out() {
        #[derive(Default)]
        struct OptionsCapturingSpawner {
            captured_args: FastMutex<Vec<String>>,
            captured_si_enabled: FastMutex<Option<bool>>,
        }
        impl PtySpawner for OptionsCapturingSpawner {
            fn spawn_pty(
                &self,
                _shell: Option<&str>,
                _cwd: &Path,
                _env: &BTreeMap<String, String>,
                rows: u16,
                cols: u16,
            ) -> Result<Box<dyn PtyBackend>, String> {
                Ok(Box::new(HeadlessPtyBackend::new(rows, cols)))
            }

            fn spawn_pty_with_options(
                &self,
                _shell: Option<&str>,
                args: &[String],
                _cwd: &Path,
                _env: &BTreeMap<String, String>,
                rows: u16,
                cols: u16,
                integration: Option<&ShellIntegrationConfig>,
            ) -> Result<Box<dyn PtyBackend>, String> {
                *self.captured_args.lock() = args.to_vec();
                *self.captured_si_enabled.lock() = integration.map(|c| c.enabled);
                Ok(Box::new(HeadlessPtyBackend::new(rows, cols)))
            }
        }

        let spawner = Arc::new(OptionsCapturingSpawner::default());
        let mut mgr = TerminalManager::new();
        mgr.set_default_pty_spawner(Some(spawner.clone()));
        mgr.set_shell_integration_enabled(false);

        let args = vec!["--login".to_string(), "-i".to_string()];
        let tid = mgr
            .create_pty_terminal_with_options(
                Some("Git Bash"),
                Some("bash"),
                &args,
                None,
                BTreeMap::new(),
                24,
                80,
            )
            .unwrap()
            .id
            .clone();
        assert_eq!(*spawner.captured_args.lock(), args);
        assert_eq!(*spawner.captured_si_enabled.lock(), Some(false));
        assert_eq!(mgr.terminal(&tid).unwrap().shell_args, args);

        // Re-enabling shell integration reflects live in spawn_pty_for_terminal
        mgr.set_shell_integration_enabled(true);
        let t2 = mgr.create_terminal(Some("zsh"), Some("zsh"), None).id.clone();
        mgr.terminal_mut(&t2).unwrap().shell_args = vec!["-l".to_string()];
        mgr.spawn_pty_for_terminal(&t2, 24, 80).unwrap();
        assert_eq!(*spawner.captured_args.lock(), vec!["-l".to_string()]);
        assert_eq!(*spawner.captured_si_enabled.lock(), Some(true));
    }
}
