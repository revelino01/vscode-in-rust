#![forbid(unsafe_code)]
//! Persistent terminal session reconnection (`TerminalSessionStore` + `LiveSessionRegistry`).
//!
//! Serializes session metadata, cwd, shell profile, env vars, appearance, tab split ratios,
//! location (panel vs editor area), and bounded scrollback snapshot as standard RFC 8259 JSON
//! to disk, and reattaches live running PTYs from `LiveSessionRegistry` across reloads.

use crate::pty::PtyBackend;
use crate::shell_integration::TerminalShellIntegrationState;
use crate::{SplitOrientation, TerminalInstance, TerminalManager, TerminalTab};
use parking_lot::Mutex as FastMutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SESSION_STORE_VERSION: u32 = 1;
pub const DEFAULT_PERSISTED_SCROLLBACK: usize = 1000;

/// Where a terminal session is hosted in the workbench UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalLocation {
    #[default]
    Panel,
    Editor,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalAppearance {
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub custom_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedTerminalSession {
    pub id: String,
    pub title: String,
    pub shell: String,
    #[serde(default)]
    pub shell_args: Vec<String>,
    pub cwd: PathBuf,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    pub rows: u16,
    pub cols: u16,
    pub max_scrollback: usize,
    #[serde(default)]
    pub scrollback_lines: Vec<String>,
    #[serde(default)]
    pub command_history: Vec<String>,
    #[serde(default)]
    pub last_exit_code: Option<i32>,
    #[serde(default)]
    pub exited: bool,
    #[serde(default)]
    pub appearance: TerminalAppearance,
    #[serde(default)]
    pub location: TerminalLocation,
    #[serde(default)]
    pub env_revision_at_spawn: u64,
    #[serde(default)]
    pub live_reconnectable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedTerminalTab {
    pub id: String,
    pub pane_ids: Vec<String>,
    pub active_pane_index: usize,
    #[serde(default)]
    pub split_orientation: SplitOrientation,
    #[serde(default)]
    pub split_ratios: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedTerminalStore {
    pub version: u32,
    pub saved_at_ms: u64,
    #[serde(default)]
    pub active_terminal_id: Option<String>,
    #[serde(default)]
    pub active_tab_index: Option<usize>,
    #[serde(default)]
    pub sessions: Vec<PersistedTerminalSession>,
    #[serde(default)]
    pub tabs: Vec<PersistedTerminalTab>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionRestoreReport {
    pub restored_count: usize,
    pub reattached_live_count: usize,
    pub respawned_pty_count: usize,
    pub restored_ids: Vec<String>,
}

/// Live detached PTY session parked in [`LiveSessionRegistry`] for lossless reconnection.
pub struct LivePtySession {
    pub id: String,
    pub pty: Arc<FastMutex<Box<dyn PtyBackend>>>,
    pub shell_integration: TerminalShellIntegrationState,
    pub detached_at_ms: u64,
}

/// Thread-safe registry retaining detached live PTY handles across UI reloads / view migrations.
#[derive(Clone, Default)]
pub struct LiveSessionRegistry {
    sessions: Arc<FastMutex<HashMap<String, LivePtySession>>>,
}

impl std::fmt::Debug for LiveSessionRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSessionRegistry")
            .field("count", &self.sessions.lock().len())
            .finish()
    }
}

impl LiveSessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn park(&self, session: LivePtySession) {
        self.sessions.lock().insert(session.id.clone(), session);
    }

    pub fn take_alive(&self, id: &str) -> Option<LivePtySession> {
        let mut guard = self.sessions.lock();
        let entry = guard.remove(id)?;
        let alive = entry.pty.lock().is_alive();
        if alive {
            Some(entry)
        } else {
            None
        }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.sessions.lock().contains_key(id)
    }

    pub fn len(&self) -> usize {
        self.sessions.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.lock().is_empty()
    }

    pub fn prune_exited(&self) -> usize {
        let mut guard = self.sessions.lock();
        let before = guard.len();
        guard.retain(|_, s| s.pty.lock().is_alive());
        before - guard.len()
    }

    pub fn clear(&self) {
        self.sessions.lock().clear();
    }
}

/// Persists terminal session metadata + bounded scrollback snapshots to disk and restores/reattaches them.
#[derive(Debug, Clone)]
pub struct TerminalSessionStore {
    store_path: PathBuf,
    max_persisted_scrollback: usize,
    live_registry: LiveSessionRegistry,
}

impl TerminalSessionStore {
    pub fn new(store_path: impl Into<PathBuf>) -> Self {
        Self {
            store_path: store_path.into(),
            max_persisted_scrollback: DEFAULT_PERSISTED_SCROLLBACK,
            live_registry: LiveSessionRegistry::new(),
        }
    }

    /// The same store (scrollback limit and live PTY registry) writing to another file.
    pub fn retargeted(&self, store_path: impl Into<PathBuf>) -> Self {
        Self {
            store_path: store_path.into(),
            max_persisted_scrollback: self.max_persisted_scrollback,
            live_registry: self.live_registry.clone(),
        }
    }

    pub fn with_max_scrollback(mut self, max_lines: usize) -> Self {
        self.max_persisted_scrollback = max_lines;
        self
    }

    pub fn with_live_registry(mut self, registry: LiveSessionRegistry) -> Self {
        self.live_registry = registry;
        self
    }

    pub fn store_path(&self) -> &Path {
        &self.store_path
    }

    pub fn max_persisted_scrollback(&self) -> usize {
        self.max_persisted_scrollback
    }

    pub fn live_registry(&self) -> &LiveSessionRegistry {
        &self.live_registry
    }

    /// Snapshot all non-transient terminal sessions and tab layouts from `manager`.
    pub fn snapshot_from_manager(&self, manager: &TerminalManager) -> PersistedTerminalStore {
        let mut sessions = Vec::new();
        for term in manager.terminals() {
            if term.is_transient {
                continue;
            }
            let all_lines = term.all_text_lines_trimmed();
            let bounded_lines = if self.max_persisted_scrollback == 0 {
                Vec::new()
            } else if all_lines.len() > self.max_persisted_scrollback {
                all_lines[all_lines.len() - self.max_persisted_scrollback..].to_vec()
            } else {
                all_lines
            };
            let live_reconnectable =
                (term.has_pty() && !term.exited) || self.live_registry.contains(&term.id);
            sessions.push(PersistedTerminalSession {
                id: term.id.clone(),
                title: term.title.clone(),
                shell: term.shell.clone(),
                shell_args: term.shell_args.clone(),
                cwd: term.cwd.clone(),
                env_vars: term.env_vars.clone(),
                profile_id: term.profile_id.clone(),
                rows: term.rows,
                cols: term.cols,
                max_scrollback: term.max_scrollback,
                scrollback_lines: bounded_lines,
                command_history: term.command_history.clone(),
                last_exit_code: term.last_exit_code,
                exited: term.exited,
                appearance: TerminalAppearance {
                    icon: term.icon.clone(),
                    color: term.color.clone(),
                    custom_title: term.custom_title.clone(),
                },
                location: term.location,
                env_revision_at_spawn: term.env_revision_at_spawn,
                live_reconnectable,
            });
        }

        let persisted_ids: std::collections::HashSet<&str> =
            sessions.iter().map(|s| s.id.as_str()).collect();
        let tabs: Vec<PersistedTerminalTab> = manager
            .tabs()
            .iter()
            .filter_map(|tab| {
                let pane_ids: Vec<String> = tab
                    .pane_ids
                    .iter()
                    .filter(|pid| persisted_ids.contains(pid.as_str()))
                    .cloned()
                    .collect();
                if pane_ids.is_empty() {
                    return None;
                }
                let ratios = if tab.split_ratios.len() == pane_ids.len() {
                    tab.normalized_ratios()
                } else {
                    vec![1.0 / pane_ids.len() as f32; pane_ids.len()]
                };
                Some(PersistedTerminalTab {
                    id: tab.id.clone(),
                    active_pane_index: tab.active_pane_index.min(pane_ids.len() - 1),
                    pane_ids,
                    split_orientation: tab.split_orientation,
                    split_ratios: ratios,
                })
            })
            .collect();

        PersistedTerminalStore {
            version: SESSION_STORE_VERSION,
            saved_at_ms: now_unix_ms(),
            active_terminal_id: manager
                .active_terminal()
                .filter(|t| persisted_ids.contains(t.id.as_str()))
                .map(|t| t.id.clone()),
            active_tab_index: manager
                .active_tab_index()
                .filter(|&i| i < tabs.len()),
            sessions,
            tabs,
        }
    }

    /// Detach all live PTY backends from `manager` and park them in [`LiveSessionRegistry`]
    /// so subsequent reload calls reconnect to the running shell without terminating it.
    pub fn detach_live_sessions(&self, manager: &mut TerminalManager) -> usize {
        let mut parked = 0usize;
        let ids: Vec<String> = manager.terminals().iter().map(|t| t.id.clone()).collect();
        for id in ids {
            if let Some(term) = manager.terminal_mut(&id) {
                if term.is_transient || term.exited {
                    continue;
                }
                if let Some(pty) = term.detach_pty_handle() {
                    if pty.lock().is_alive() {
                        self.live_registry.park(LivePtySession {
                            id: term.id.clone(),
                            pty,
                            shell_integration: term.shell_integration().clone(),
                            detached_at_ms: now_unix_ms(),
                        });
                        parked += 1;
                    }
                }
            }
        }
        parked
    }

    /// Persist `manager` state atomically to `store_path` as UTF-8 RFC 8259 JSON.
    pub fn save_manager(&self, manager: &TerminalManager) -> Result<usize, String> {
        let snapshot = self.snapshot_from_manager(manager);
        let count = snapshot.sessions.len();
        self.save_snapshot(&snapshot)?;
        Ok(count)
    }

    pub fn save_snapshot(&self, snapshot: &PersistedTerminalStore) -> Result<(), String> {
        if let Some(parent) = self.store_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create terminal session dir: {e}"))?;
            }
        }
        let json = encode_store_json(snapshot);
        let tmp_path = self.store_path.with_extension(format!(
            "tmp.{}.json",
            std::process::id()
        ));
        std::fs::write(&tmp_path, json.as_bytes())
            .map_err(|e| format!("Failed to write temp terminal session file: {e}"))?;
        if self.store_path.exists() {
            let _ = std::fs::remove_file(&self.store_path);
        }
        std::fs::rename(&tmp_path, &self.store_path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            format!("Failed to finalize terminal session file: {e}")
        })
    }

    pub fn load(&self) -> Result<Option<PersistedTerminalStore>, String> {
        if !self.store_path.is_file() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&self.store_path)
            .map_err(|e| format!("Failed to read terminal session store: {e}"))?;
        let parsed = decode_store_json(&raw)?;
        Ok(Some(parsed))
    }

    pub fn clear_store(&self) -> Result<(), String> {
        if self.store_path.is_file() {
            std::fs::remove_file(&self.store_path)
                .map_err(|e| format!("Failed to remove terminal session store: {e}"))?;
        }
        Ok(())
    }

    /// Restore persisted sessions into `manager`, reattaching live PTYs from [`LiveSessionRegistry`]
    /// where still alive, restoring bounded scrollback/history/metadata/splits/locations, and
    /// optionally spawning fresh PTYs for detached non-exited sessions when `respawn_if_detached` is true.
    pub fn restore_into_manager(
        &self,
        manager: &mut TerminalManager,
        respawn_if_detached: bool,
    ) -> Result<SessionRestoreReport, String> {
        self.restore_into_manager_in_workspace(manager, respawn_if_detached, &[])
    }

    /// Like [`Self::restore_into_manager`], but a session whose saved folder is outside every
    /// folder in `workspace_roots` starts in the first workspace root instead, so a restored
    /// terminal never runs commands in another project. An empty `workspace_roots` keeps
    /// every saved folder.
    pub fn restore_into_manager_in_workspace(
        &self,
        manager: &mut TerminalManager,
        respawn_if_detached: bool,
        workspace_roots: &[PathBuf],
    ) -> Result<SessionRestoreReport, String> {
        let Some(store) = self.load()? else {
            return Ok(SessionRestoreReport::default());
        };
        let mut report = SessionRestoreReport::default();
        let mut restored_instances = Vec::with_capacity(store.sessions.len());
        let mut to_respawn: Vec<(String, u16, u16)> = Vec::new();

        for s in store.sessions {
            let cwd = match workspace_roots.first() {
                Some(root) if !cwd_is_inside_any(&s.cwd, workspace_roots) => root.clone(),
                _ => s.cwd,
            };
            let mut inst = TerminalInstance::new(&s.id, &s.title, &s.shell, cwd);
            inst.shell_args = s.shell_args;
            inst.env_vars = s.env_vars;
            inst.profile_id = s.profile_id;
            inst.set_max_scrollback(s.max_scrollback);
            let _ = inst.resize(s.rows.max(1), s.cols.max(1));
            inst.command_history = s.command_history;
            inst.last_exit_code = s.last_exit_code;
            inst.exit_code = if s.exited { s.last_exit_code } else { None };
            inst.exited = s.exited;
            inst.icon = s.appearance.icon;
            inst.color = s.appearance.color;
            inst.custom_title = s.appearance.custom_title;
            inst.location = s.location;
            inst.env_revision_at_spawn = s.env_revision_at_spawn;

            // Replay bounded scrollback snapshot into both `lines` and VT grid.
            if !s.scrollback_lines.is_empty() {
                // Mark where the restored text ends, as VS Code does, so the old output and
                // the new shell's banner aren't read as one session.
                let mut lines = s.scrollback_lines;
                if lines.last().map(String::as_str) != Some(HISTORY_RESTORED_MARKER) {
                    lines.push(HISTORY_RESTORED_MARKER.to_string());
                }
                inst.restore_scrollback_snapshot(&lines);
            }

            if let Some(live) = self.live_registry.take_alive(&s.id) {
                inst.set_pty_handle(live.pty);
                *inst.shell_integration_mut() = live.shell_integration;
                let _ = inst.poll_pty();
                report.reattached_live_count += 1;
            } else if respawn_if_detached && !s.exited && manager.has_pty_spawner() {
                to_respawn.push((s.id.clone(), s.rows.max(1), s.cols.max(1)));
            }

            report.restored_ids.push(s.id);
            report.restored_count += 1;
            restored_instances.push(inst);
        }

        let tabs: Vec<TerminalTab> = store
            .tabs
            .into_iter()
            .map(|t| TerminalTab {
                id: t.id,
                pane_ids: t.pane_ids,
                active_pane_index: t.active_pane_index,
                split_orientation: t.split_orientation,
                split_ratios: t.split_ratios,
            })
            .collect();

        manager.replace_with_restored_state(
            restored_instances,
            tabs,
            store.active_terminal_id.as_deref(),
            store.active_tab_index,
        );

        for (id, rows, cols) in to_respawn {
            if manager.spawn_pty_for_terminal(&id, rows, cols).is_ok() {
                report.respawned_pty_count += 1;
            }
        }

        Ok(report)
    }
}

/// Line appended after restored scrollback (VS Code prints the same words).
pub const HISTORY_RESTORED_MARKER: &str = "* History restored";

fn cwd_is_inside_any(cwd: &Path, roots: &[PathBuf]) -> bool {
    if cwd.as_os_str().is_empty() {
        return false;
    }
    let norm = |p: &Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .replace('\\', "/")
            .trim_start_matches("//?/")
            .trim_end_matches('/')
            .to_string()
    };
    let cwd = norm(cwd);
    let eq = |a: &str, b: &str| {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    roots.iter().any(|root| {
        let root = norm(root);
        eq(&cwd, &root)
            || (cwd.len() > root.len()
                && cwd.as_bytes()[root.len()] == b'/'
                && cwd.get(..root.len()).is_some_and(|prefix| eq(prefix, &root)))
    })
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// -----------------------------------------------------------------------------
// Minimal RFC 8259 JSON encoder/decoder (zero external dependencies so Cargo.lock stays clean)
// -----------------------------------------------------------------------------

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_opt_str(out: &mut String, opt: &Option<String>) {
    match opt {
        Some(s) => push_json_str(out, s),
        None => out.push_str("null"),
    }
}

fn push_str_slice(out: &mut String, items: &[String]) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_str(out, item);
    }
    out.push(']');
}

fn encode_store_json(store: &PersistedTerminalStore) -> String {
    let mut out = String::with_capacity(1024);
    out.push('{');
    out.push_str(&format!("\"version\":{},", store.version));
    out.push_str(&format!("\"savedAtMs\":{},", store.saved_at_ms));
    out.push_str("\"activeTerminalId\":");
    push_opt_str(&mut out, &store.active_terminal_id);
    out.push_str(",\"activeTabIndex\":");
    match store.active_tab_index {
        Some(i) => out.push_str(&i.to_string()),
        None => out.push_str("null"),
    }
    out.push_str(",\"sessions\":[");
    for (si, s) in store.sessions.iter().enumerate() {
        if si > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        push_json_str(&mut out, &s.id);
        out.push_str(",\"title\":");
        push_json_str(&mut out, &s.title);
        out.push_str(",\"shell\":");
        push_json_str(&mut out, &s.shell);
        out.push_str(",\"shellArgs\":");
        push_str_slice(&mut out, &s.shell_args);
        out.push_str(",\"cwd\":");
        push_json_str(&mut out, &s.cwd.to_string_lossy());
        out.push_str(",\"envVars\":{");
        for (ei, (k, v)) in s.env_vars.iter().enumerate() {
            if ei > 0 {
                out.push(',');
            }
            push_json_str(&mut out, k);
            out.push(':');
            push_json_str(&mut out, v);
        }
        out.push_str("},\"profileId\":");
        push_opt_str(&mut out, &s.profile_id);
        out.push_str(&format!(
            ",\"rows\":{},\"cols\":{},\"maxScrollback\":{},\"scrollbackLines\":",
            s.rows, s.cols, s.max_scrollback
        ));
        push_str_slice(&mut out, &s.scrollback_lines);
        out.push_str(",\"commandHistory\":");
        push_str_slice(&mut out, &s.command_history);
        out.push_str(",\"lastExitCode\":");
        match s.last_exit_code {
            Some(c) => out.push_str(&c.to_string()),
            None => out.push_str("null"),
        }
        out.push_str(&format!(",\"exited\":{},\"appearance\":{{\"icon\":", s.exited));
        push_opt_str(&mut out, &s.appearance.icon);
        out.push_str(",\"color\":");
        push_opt_str(&mut out, &s.appearance.color);
        out.push_str(",\"customTitle\":");
        push_opt_str(&mut out, &s.appearance.custom_title);
        out.push_str("},\"location\":");
        push_json_str(
            &mut out,
            match s.location {
                TerminalLocation::Panel => "panel",
                TerminalLocation::Editor => "editor",
            },
        );
        out.push_str(&format!(
            ",\"envRevisionAtSpawn\":{},\"liveReconnectable\":{}}}",
            s.env_revision_at_spawn, s.live_reconnectable
        ));
    }
    out.push_str("],\"tabs\":[");
    for (ti, t) in store.tabs.iter().enumerate() {
        if ti > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        push_json_str(&mut out, &t.id);
        out.push_str(",\"paneIds\":");
        push_str_slice(&mut out, &t.pane_ids);
        out.push_str(&format!(",\"activePaneIndex\":{},\"splitOrientation\":", t.active_pane_index));
        push_json_str(
            &mut out,
            match t.split_orientation {
                SplitOrientation::Horizontal => "horizontal",
                SplitOrientation::Vertical => "vertical",
            },
        );
        out.push_str(",\"splitRatios\":[");
        for (ri, &r) in t.split_ratios.iter().enumerate() {
            if ri > 0 {
                out.push(',');
            }
            let safe = if r.is_finite() { r } else { 0.5 };
            out.push_str(&format!("{safe:.6}"));
        }
        out.push_str("]}");
    }
    out.push_str("]}");
    out
}

#[derive(Debug)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(HashMap<String, JsonVal>),
}

impl JsonVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            JsonVal::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            JsonVal::Num(n) => n.parse::<u64>().ok(),
            _ => None,
        }
    }
    fn as_i64(&self) -> Option<i64> {
        match self {
            JsonVal::Num(n) => n.parse::<i64>().ok(),
            _ => None,
        }
    }
    fn as_f32(&self) -> Option<f32> {
        match self {
            JsonVal::Num(n) => n.parse::<f32>().ok().filter(|v| v.is_finite()),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }
    fn as_obj(&self) -> Option<&HashMap<String, JsonVal>> {
        match self {
            JsonVal::Obj(m) => Some(m),
            _ => None,
        }
    }
}

const MAX_JSON_DEPTH: usize = 64;

struct JsonParser<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        let b = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| "Unexpected EOF in session JSON".to_string())?;
        match b {
            b'{' => self.parse_obj(),
            b'[' => self.parse_arr(),
            b'"' => self.parse_str().map(JsonVal::Str),
            b't' => self.expect_lit("true").map(|_| JsonVal::Bool(true)),
            b'f' => self.expect_lit("false").map(|_| JsonVal::Bool(false)),
            b'n' => self.expect_lit("null").map(|_| JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_num().map(JsonVal::Num),
            other => Err(format!("Unexpected byte 0x{other:02x} at offset {}", self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &str) -> Result<(), String> {
        let lit_bytes = lit.as_bytes();
        if self.bytes.get(self.pos..self.pos + lit_bytes.len()) == Some(lit_bytes) {
            self.pos += lit_bytes.len();
            Ok(())
        } else {
            Err(format!("Expected '{lit}' at offset {}", self.pos))
        }
    }

    fn parse_num(&mut self) -> Result<String, String> {
        let start = self.pos;
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
            )
        {
            self.pos += 1;
        }
        if self.pos == start {
            Err(format!("Invalid number at offset {start}"))
        } else {
            Ok(self.src[start..self.pos].to_string())
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(format!("Expected '\"' at offset {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| "Truncated escape in JSON string".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.pos + 6 <= self.bytes.len()
                            && &self.bytes[self.pos..self.pos + 2] == b"\\u"
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                out.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
                            } else {
                                out.push(char::REPLACEMENT_CHARACTER);
                            }
                        } else {
                            out.push(
                                char::from_u32(code as u32).unwrap_or(char::REPLACEMENT_CHARACTER),
                            );
                        }
                    }
                    _ => return Err(format!("Invalid escape '\\{}'", esc as char)),
                }
            } else {
                let ch = self
                    .src
                    .get(self.pos..)
                    .and_then(|s| s.chars().next())
                    .ok_or_else(|| "Invalid UTF-8 in JSON string".to_string())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("Unterminated JSON string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let Some(slice) = self.bytes.get(self.pos..self.pos + 4) else {
            return Err("Truncated \\uXXXX escape".to_string());
        };
        if !slice.iter().all(u8::is_ascii_hexdigit) {
            return Err(format!("Invalid \\u escape at offset {}", self.pos));
        }
        let hex = self
            .src
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| format!("Invalid UTF-8 in \\u escape at offset {}", self.pos))?;
        self.pos += 4;
        u16::from_str_radix(hex, 16).map_err(|_| format!("Invalid \\u escape '{hex}'"))
    }

    fn parse_arr(&mut self) -> Result<JsonVal, String> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(format!("Session JSON exceeds max nesting depth ({MAX_JSON_DEPTH})"));
        }
        self.depth += 1;
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(format!("Expected ',' or ']' at offset {}", self.pos)),
            }
        }
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(format!("Session JSON exceeds max nesting depth ({MAX_JSON_DEPTH})"));
        }
        self.depth += 1;
        self.pos += 1;
        let mut map = HashMap::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonVal::Obj(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_str()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(format!("Expected ':' at offset {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(&b',') => self.pos += 1,
                Some(&b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonVal::Obj(map));
                }
                _ => return Err(format!("Expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }
}

fn str_vec(obj: &HashMap<String, JsonVal>, key: &str) -> Vec<String> {
    obj.get(key)
        .and_then(JsonVal::as_arr)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn decode_store_json(raw: &str) -> Result<PersistedTerminalStore, String> {
    let mut parser = JsonParser::new(raw);
    let root = parser.parse_value()?;
    let obj = root
        .as_obj()
        .ok_or_else(|| "Terminal session store root must be a JSON object".to_string())?;
    let version = obj.get("version").and_then(JsonVal::as_u64).unwrap_or(1) as u32;
    let saved_at_ms = obj.get("savedAtMs").and_then(JsonVal::as_u64).unwrap_or(0);
    let active_terminal_id = obj
        .get("activeTerminalId")
        .and_then(JsonVal::as_str)
        .map(str::to_string);
    let active_tab_index = obj
        .get("activeTabIndex")
        .and_then(JsonVal::as_u64)
        .map(|v| v as usize);

    let mut sessions = Vec::new();
    if let Some(arr) = obj.get("sessions").and_then(JsonVal::as_arr) {
        for item in arr {
            let Some(so) = item.as_obj() else {
                continue;
            };
            let Some(id) = so.get("id").and_then(JsonVal::as_str) else {
                continue;
            };
            let env_vars = so
                .get("envVars")
                .and_then(JsonVal::as_obj)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            let appearance = so
                .get("appearance")
                .and_then(JsonVal::as_obj)
                .map(|ao| TerminalAppearance {
                    icon: ao.get("icon").and_then(JsonVal::as_str).map(str::to_string),
                    color: ao.get("color").and_then(JsonVal::as_str).map(str::to_string),
                    custom_title: ao
                        .get("customTitle")
                        .and_then(JsonVal::as_str)
                        .map(str::to_string),
                })
                .unwrap_or_default();
            let location = match so.get("location").and_then(JsonVal::as_str) {
                Some("editor") => TerminalLocation::Editor,
                _ => TerminalLocation::Panel,
            };
            sessions.push(PersistedTerminalSession {
                id: id.to_string(),
                title: so
                    .get("title")
                    .and_then(JsonVal::as_str)
                    .unwrap_or("Terminal")
                    .to_string(),
                shell: so
                    .get("shell")
                    .and_then(JsonVal::as_str)
                    .unwrap_or("")
                    .to_string(),
                shell_args: str_vec(so, "shellArgs"),
                cwd: PathBuf::from(so.get("cwd").and_then(JsonVal::as_str).unwrap_or(".")),
                env_vars,
                profile_id: so
                    .get("profileId")
                    .and_then(JsonVal::as_str)
                    .map(str::to_string),
                rows: so
                    .get("rows")
                    .and_then(JsonVal::as_u64)
                    .unwrap_or(crate::DEFAULT_TERMINAL_ROWS as u64)
                    .clamp(1, u16::MAX as u64) as u16,
                cols: so
                    .get("cols")
                    .and_then(JsonVal::as_u64)
                    .unwrap_or(crate::DEFAULT_TERMINAL_COLS as u64)
                    .clamp(1, u16::MAX as u64) as u16,
                max_scrollback: so
                    .get("maxScrollback")
                    .and_then(JsonVal::as_u64)
                    .unwrap_or(crate::DEFAULT_MAX_SCROLLBACK as u64)
                    as usize,
                scrollback_lines: str_vec(so, "scrollbackLines"),
                command_history: str_vec(so, "commandHistory"),
                last_exit_code: so
                    .get("lastExitCode")
                    .and_then(JsonVal::as_i64)
                    .map(|c| c as i32),
                exited: so.get("exited").and_then(JsonVal::as_bool).unwrap_or(false),
                appearance,
                location,
                env_revision_at_spawn: so
                    .get("envRevisionAtSpawn")
                    .and_then(JsonVal::as_u64)
                    .unwrap_or(0),
                live_reconnectable: so
                    .get("liveReconnectable")
                    .and_then(JsonVal::as_bool)
                    .unwrap_or(false),
            });
        }
    }

    let mut tabs = Vec::new();
    if let Some(arr) = obj.get("tabs").and_then(JsonVal::as_arr) {
        for item in arr {
            let Some(to) = item.as_obj() else {
                continue;
            };
            let pane_ids = str_vec(to, "paneIds");
            if pane_ids.is_empty() {
                continue;
            }
            let split_orientation = match to.get("splitOrientation").and_then(JsonVal::as_str) {
                Some("vertical") => SplitOrientation::Vertical,
                _ => SplitOrientation::Horizontal,
            };
            let split_ratios = to
                .get("splitRatios")
                .and_then(JsonVal::as_arr)
                .map(|a| a.iter().filter_map(JsonVal::as_f32).collect())
                .unwrap_or_default();
            tabs.push(PersistedTerminalTab {
                id: to
                    .get("id")
                    .and_then(JsonVal::as_str)
                    .unwrap_or("tab-1")
                    .to_string(),
                active_pane_index: to
                    .get("activePaneIndex")
                    .and_then(JsonVal::as_u64)
                    .unwrap_or(0)
                    .min(pane_ids.len().saturating_sub(1) as u64)
                    as usize,
                pane_ids,
                split_orientation,
                split_ratios,
            });
        }
    }

    Ok(PersistedTerminalStore {
        version,
        saved_at_ms,
        active_terminal_id,
        active_tab_index,
        sessions,
        tabs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_json_rejects_multibyte_unicode_escape_and_deep_nesting() {
        // Multi-byte UTF-8 inside `\uXXXX` must return Err instead of panicking on char boundary.
        assert!(decode_store_json(r#"{"activeTerminalId":"\u00é"}"#).is_err());
        assert!(decode_store_json(r#"{"activeTerminalId":"\u🦀"}"#).is_err());

        // Valid `\uXXXX` and surrogate pairs still decode cleanly.
        let ok = decode_store_json(r#"{"activeTerminalId":"hi\u0020\uD83D\uDE80"}"#).unwrap();
        assert_eq!(ok.active_terminal_id.as_deref(), Some("hi 🚀"));

        // Excessive array and object nesting returns Err instead of overflowing the stack.
        let deep_arr = format!("{}{}", "[".repeat(MAX_JSON_DEPTH + 10), "]".repeat(MAX_JSON_DEPTH + 10));
        assert!(decode_store_json(&deep_arr).is_err());

        let mut deep_obj = String::new();
        for _ in 0..(MAX_JSON_DEPTH + 10) {
            deep_obj.push_str(r#"{"a":"#);
        }
        deep_obj.push('1');
        for _ in 0..(MAX_JSON_DEPTH + 10) {
            deep_obj.push('}');
        }
        assert!(decode_store_json(&deep_obj).is_err());
    }

    /// Hand-test bug C6: a terminal saved in another project must not come back there.
    #[test]
    fn test_restore_in_workspace_moves_outside_cwd_to_root_and_marks_history() {
        use crate::TerminalManager;
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("rustcode-test");
        let inside = ws.join("src");
        let other = dir.path().join("Termux dns");
        for d in [&ws, &inside, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let store = TerminalSessionStore::new(dir.path().join("sessions.json"));
        let mut mgr = TerminalManager::new();
        let outside_id = mgr
            .create_terminal(Some("a"), Some("cmd"), Some(other.clone()))
            .id
            .clone();
        mgr.terminal_mut(&outside_id)
            .unwrap()
            .feed_vt_bytes(b"Microsoft Windows banner\r\n");
        let inside_id = mgr
            .create_terminal(Some("b"), Some("cmd"), Some(inside.clone()))
            .id
            .clone();
        store.save_manager(&mgr).unwrap();

        let mut restored = TerminalManager::new();
        store
            .restore_into_manager_in_workspace(&mut restored, false, std::slice::from_ref(&ws))
            .unwrap();
        assert_eq!(restored.terminal(&outside_id).unwrap().cwd, ws);
        assert_eq!(restored.terminal(&inside_id).unwrap().cwd, inside);
        let lines = restored.terminal(&outside_id).unwrap().all_text_lines();
        assert!(lines.iter().any(|l| l.contains(HISTORY_RESTORED_MARKER)));

        // With no workspace open, saved folders are kept.
        let mut no_ws = TerminalManager::new();
        store
            .restore_into_manager_in_workspace(&mut no_ws, false, &[])
            .unwrap();
        assert_eq!(no_ws.terminal(&outside_id).unwrap().cwd, other);
    }
}
