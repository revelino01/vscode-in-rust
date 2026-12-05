//! Terminal-backed task execution interface (`TaskTerminalLauncher` / `TaskTerminalHost`),
//! presentation/reuse pool, real PTY launcher (`PtyTaskTerminalLauncher`), and deterministic
//! headless mock launcher (`HeadlessTaskTerminalLauncher`) for CI tests.

use crate::tasks::{TaskPanelKind, TaskPresentation, TaskRevealKind, TaskRunStatus};
use parking_lot::Mutex;
use rustcode_terminal::{
    HeadlessPtyBackend, PortablePtyBackend, PtyBackend, PtySpawnConfig, TerminalSignal,
};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

/// Selects how `TaskRunner` executes tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskExecutionTarget {
    /// Run inside a real Integrated Terminal instance via `TaskTerminalLauncher` (full TTY,
    /// interactive stdin forwarding, raw ANSI passthrough, presentation panel lifecycle).
    Terminal,
    /// Explicit non-TTY piped subprocess fallback for headless CI tests when no terminal
    /// launcher is configured.
    #[default]
    PipedHeadless,
}

/// Fully normalized VS Code task `presentation` settings with spec defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTaskPresentation {
    pub panel: TaskPanelKind,
    pub reveal: TaskRevealKind,
    pub echo: bool,
    pub focus: bool,
    pub clear: bool,
    pub close: bool,
    pub show_reuse_message: bool,
    pub group: Option<String>,
}

impl Default for ResolvedTaskPresentation {
    fn default() -> Self {
        Self {
            panel: TaskPanelKind::Shared,
            reveal: TaskRevealKind::Always,
            echo: true,
            focus: false,
            clear: false,
            close: false,
            show_reuse_message: true,
            group: None,
        }
    }
}

impl ResolvedTaskPresentation {
    pub fn from_presentation(pres: Option<&TaskPresentation>) -> Self {
        let mut out = Self::default();
        if let Some(p) = pres {
            if let Some(v) = p.panel {
                out.panel = v;
            }
            if let Some(v) = p.reveal {
                out.reveal = v;
            }
            if let Some(v) = p.echo {
                out.echo = v;
            }
            if let Some(v) = p.focus {
                out.focus = v;
            }
            if let Some(v) = p.clear {
                out.clear = v;
            }
            if let Some(v) = p.close {
                out.close = v;
            }
            if let Some(v) = p.show_reuse_message {
                out.show_reuse_message = v;
            }
            out.group = p.group.clone();
        }
        out
    }
}

/// Launch descriptor passed to `TaskTerminalLauncher` when executing a task inside an
/// Integrated Terminal instance.
#[derive(Debug, Clone)]
pub struct TaskTerminalLaunchRequest {
    pub exec_id: String,
    pub label: String,
    pub title: String,
    pub program: String,
    pub args: Vec<String>,
    /// Masked display preview suitable for echo banners (passwords redacted).
    pub echo_command_line: String,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub rows: u16,
    pub cols: u16,
    pub presentation: ResolvedTaskPresentation,
    pub is_background: bool,
    /// When `panel` is `shared` or `dedicated` and an idle terminal exists, its ID is supplied
    /// so the host (`TerminalPanelView`) reuses that terminal tab instead of spawning a new one.
    pub reuse_terminal_id: Option<String>,
}

/// Events emitted by `TaskRunner` for `p7-wiring` to synchronize live task terminal tabs inside
/// `TerminalPanelView` without coupling `tasks/` directly to `terminal_panel/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskTerminalEvent {
    TerminalLaunched {
        exec_id: String,
        terminal_id: String,
        label: String,
        title: String,
        reused: bool,
        presentation: ResolvedTaskPresentation,
    },
    TerminalClear {
        exec_id: String,
        terminal_id: String,
    },
    TerminalBanner {
        exec_id: String,
        terminal_id: String,
        text: String,
    },
    TerminalReveal {
        exec_id: String,
        terminal_id: String,
        reveal: TaskRevealKind,
        focus: bool,
    },
    TerminalOutput {
        exec_id: String,
        terminal_id: String,
        /// Raw ANSI byte stream decoded lossily for passthrough to VT grid / log listeners.
        data: String,
    },
    TerminalExited {
        exec_id: String,
        terminal_id: String,
        label: String,
        status: TaskRunStatus,
        exit_code: Option<i32>,
        reuse_message: Option<String>,
        should_close: bool,
    },
    TerminalCloseRequested {
        exec_id: String,
        terminal_id: String,
    },
}

/// Active live handle to a task executing inside a terminal/PTY session.
pub trait TaskTerminalSession: Send + Sync {
    fn terminal_id(&self) -> &str;
    fn process_id(&self) -> Option<u32>;
    fn write_input(&mut self, data: &[u8]) -> Result<(), String>;
    fn read_output(&mut self) -> Vec<u8>;
    fn resize(&mut self, rows: u16, cols: u16) -> Result<(), String>;
    fn send_signal(&mut self, sig: TerminalSignal) -> Result<(), String>;
    fn try_wait(&mut self) -> Option<i32>;
    fn is_alive(&self) -> bool;
    fn close(&mut self);
}

/// Host trait wired by `p7-wiring` to connect `TaskRunner` to `TerminalPanelView` (or a direct
/// `PtyTaskTerminalLauncher` / `HeadlessTaskTerminalLauncher`).
pub trait TaskTerminalLauncher: Send + Sync {
    fn launch_task_terminal(
        &mut self,
        req: TaskTerminalLaunchRequest,
    ) -> Result<Box<dyn TaskTerminalSession>, String>;

    fn clear_terminal(&mut self, _terminal_id: &str) {}
    fn reveal_terminal(&mut self, _terminal_id: &str, _focus: bool) {}
    fn write_banner(&mut self, _terminal_id: &str, _text: &str) {}
    fn close_terminal(&mut self, _terminal_id: &str) {}
}

/// Alias matching the naming used in wiring plans (`TaskTerminalHost` == `TaskTerminalLauncher`).
pub trait TaskTerminalHost: TaskTerminalLauncher {}
impl<T: TaskTerminalLauncher + ?Sized> TaskTerminalHost for T {}

/// Tracks idle vs busy terminals for `presentation.panel` (`shared` | `dedicated` | `new`)
/// and `presentation.group`.
#[derive(Debug, Default)]
pub(crate) struct TaskTerminalPool {
    busy: HashMap<String, (TaskPanelKind, String, Option<String>)>,
    idle_shared: Vec<(String, Option<String>)>,
    idle_dedicated: HashMap<String, Vec<String>>,
}

impl TaskTerminalPool {
    pub fn acquire_reusable(
        &mut self,
        panel: TaskPanelKind,
        label: &str,
        group: Option<&str>,
    ) -> Option<String> {
        match panel {
            TaskPanelKind::New => None,
            TaskPanelKind::Shared => {
                let pos = self
                    .idle_shared
                    .iter()
                    .position(|(_, g)| g.as_deref() == group)?;
                Some(self.idle_shared.remove(pos).0)
            }
            TaskPanelKind::Dedicated => {
                let list = self.idle_dedicated.get_mut(label)?;
                let id = list.pop();
                if list.is_empty() {
                    self.idle_dedicated.remove(label);
                }
                id
            }
        }
    }

    pub fn mark_busy(
        &mut self,
        terminal_id: String,
        panel: TaskPanelKind,
        label: String,
        group: Option<String>,
    ) {
        self.busy.insert(terminal_id, (panel, label, group));
    }

    /// Restores a previously acquired reusable terminal back to the idle pool if spawning failed.
    pub fn restore_idle(
        &mut self,
        terminal_id: String,
        panel: TaskPanelKind,
        label: String,
        group: Option<String>,
    ) {
        match panel {
            TaskPanelKind::New => {}
            TaskPanelKind::Shared => {
                self.idle_shared.push((terminal_id, group));
            }
            TaskPanelKind::Dedicated => {
                self.idle_dedicated
                    .entry(label)
                    .or_default()
                    .push(terminal_id);
            }
        }
    }

    pub fn release(&mut self, terminal_id: &str, closed: bool) {
        let Some((panel, label, group)) = self.busy.remove(terminal_id) else {
            return;
        };
        if closed {
            return;
        }
        match panel {
            TaskPanelKind::New => {}
            TaskPanelKind::Shared => {
                self.idle_shared.push((terminal_id.to_string(), group));
            }
            TaskPanelKind::Dedicated => {
                self.idle_dedicated
                    .entry(label)
                    .or_default()
                    .push(terminal_id.to_string());
            }
        }
    }
}

/// Session wrapping any `rustcode_terminal::PtyBackend`.
pub struct PtyTaskSession {
    terminal_id: String,
    backend: Box<dyn PtyBackend>,
}

impl PtyTaskSession {
    pub fn new(terminal_id: impl Into<String>, backend: Box<dyn PtyBackend>) -> Self {
        Self {
            terminal_id: terminal_id.into(),
            backend,
        }
    }
}

impl TaskTerminalSession for PtyTaskSession {
    fn terminal_id(&self) -> &str {
        &self.terminal_id
    }

    fn process_id(&self) -> Option<u32> {
        None
    }

    fn write_input(&mut self, data: &[u8]) -> Result<(), String> {
        self.backend.write_input(data)
    }

    fn read_output(&mut self) -> Vec<u8> {
        self.backend.read_output()
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<(), String> {
        self.backend.resize(rows, cols)
    }

    fn send_signal(&mut self, sig: TerminalSignal) -> Result<(), String> {
        self.backend.send_signal(sig)
    }

    fn try_wait(&mut self) -> Option<i32> {
        self.backend.try_wait()
    }

    fn is_alive(&self) -> bool {
        self.backend.is_alive()
    }

    fn close(&mut self) {
        if self.backend.is_alive() {
            let _ = self.backend.send_signal(TerminalSignal::Kill);
        }
    }
}

/// Real OS PTY launcher using `rustcode_terminal::PortablePtyBackend` (ConPTY on Windows,
/// POSIX PTY on macOS/Linux).
#[derive(Debug, Default)]
pub struct PtyTaskTerminalLauncher {
    next_id: u64,
}

impl PtyTaskTerminalLauncher {
    pub fn new() -> Self {
        Self::default()
    }
}

impl TaskTerminalLauncher for PtyTaskTerminalLauncher {
    fn launch_task_terminal(
        &mut self,
        req: TaskTerminalLaunchRequest,
    ) -> Result<Box<dyn TaskTerminalSession>, String> {
        let terminal_id = req.reuse_terminal_id.unwrap_or_else(|| {
            self.next_id += 1;
            format!("task-pty-{}", self.next_id)
        });
        let mut cfg = PtySpawnConfig::new(&req.program)
            .with_args(req.args.clone())
            .with_env(req.env.clone())
            .with_size(req.rows.max(1), req.cols.max(1));
        if let Some(cwd) = req.cwd {
            cfg = cfg.with_cwd(cwd);
        }
        let backend = PortablePtyBackend::spawn_command(cfg)?;
        Ok(Box::new(PtyTaskSession::new(terminal_id, Box::new(backend))))
    }
}

/// Shared recording state for `HeadlessTaskTerminalLauncher` (deterministic CI testing).
#[derive(Debug, Default)]
pub struct HeadlessTaskLauncherState {
    pub launches: Vec<TaskTerminalLaunchRequest>,
    pub cleared: Vec<String>,
    pub revealed: Vec<(String, bool)>,
    pub banners: Vec<(String, String)>,
    pub closed: Vec<String>,
    pub sessions: HashMap<String, HeadlessPtyBackend>,
}

/// Deterministic in-memory `TaskTerminalLauncher` backed by `HeadlessPtyBackend` for CI tests.
#[derive(Debug, Clone, Default)]
pub struct HeadlessTaskTerminalLauncher {
    pub state: Arc<Mutex<HeadlessTaskLauncherState>>,
    next_id: u64,
}

impl HeadlessTaskTerminalLauncher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn backend_for_exec(&self, exec_id: &str) -> Option<HeadlessPtyBackend> {
        self.state.lock().sessions.get(exec_id).cloned()
    }
}

impl TaskTerminalLauncher for HeadlessTaskTerminalLauncher {
    fn launch_task_terminal(
        &mut self,
        req: TaskTerminalLaunchRequest,
    ) -> Result<Box<dyn TaskTerminalSession>, String> {
        let terminal_id = req.reuse_terminal_id.clone().unwrap_or_else(|| {
            self.next_id += 1;
            format!("headless-task-term-{}", self.next_id)
        });
        let backend = HeadlessPtyBackend::new(req.rows.max(1), req.cols.max(1));
        let mut st = self.state.lock();
        st.sessions.insert(req.exec_id.clone(), backend.clone());
        st.launches.push(req);
        Ok(Box::new(PtyTaskSession::new(terminal_id, Box::new(backend))))
    }

    fn clear_terminal(&mut self, terminal_id: &str) {
        self.state.lock().cleared.push(terminal_id.to_string());
    }

    fn reveal_terminal(&mut self, terminal_id: &str, focus: bool) {
        self.state
            .lock()
            .revealed
            .push((terminal_id.to_string(), focus));
    }

    fn write_banner(&mut self, terminal_id: &str, text: &str) {
        self.state
            .lock()
            .banners
            .push((terminal_id.to_string(), text.to_string()));
    }

    fn close_terminal(&mut self, terminal_id: &str) {
        self.state.lock().closed.push(terminal_id.to_string());
    }
}
