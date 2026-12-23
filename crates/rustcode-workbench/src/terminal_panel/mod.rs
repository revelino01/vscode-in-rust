//! Interactive Terminal Panel View backed by `rustcode-terminal`.

pub mod features;
mod render_overlays;

pub use features::{
    compute_stale_env_badge, icon_codicon_label, icon_short_glyph, parse_user_profiles_json,
    resolve_terminal_badge_color, terminal_color_palette_from_theme, CommandDecorationHit,
    EditorTerminalTabDescriptor, StaleEnvBadge, TerminalDividerDragState, TerminalFindState,
    TerminalHoveredLink, TerminalPanelEvent, TerminalProfileDropdownState,
    TerminalQuickFixMenuState, TerminalSelectionDragState, TerminalSettingsSnapshot,
    TerminalTabsHideCondition, TerminalTabsSidebarState, BUILT_IN_TERMINAL_COLORS,
    BUILT_IN_TERMINAL_ICONS,
};

use parking_lot::{Mutex, RwLock};
use rustcode_ext_host::env::ExtHostEnvVarManager;
use rustcode_ext_host::manifest::TerminalProfileContribution;
use rustcode_platform::accessibility::{AccessibleNode, AccessibleRole};
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, CursorShape, Edges, EventResult, FontMetrics,
    GlyphRun, ImeComposition, InputEvent, KeyCode, KeyEvent, MouseButton, Point, Quad, Rect, Rgba,
    Scene, View, WorkbenchThemeStyles,
};
use rustcode_terminal::{
    compute_suggestions, detect_terminal_links, is_safe_osc8_uri,
    locate_shell_integration_path_by_name, prepare_shell_integration_launch, PtyBackend,
    PtySpawnConfig, PtySpawner, SessionRestoreReport, SplitOrientation, TerminalGridPoint,
    TerminalGridSnapshot, TerminalKey, TerminalKeyModifiers, TerminalLinkTarget,
    TerminalLocation, TerminalManager, TerminalMouseAction, TerminalMouseButton,
    TerminalMouseProtocol, TerminalProfile, TerminalProfileRegistry, TerminalSelection,
    TerminalSelectionMode, TerminalSessionStore, TerminalSignal, TerminalSuggestState,
    DEFAULT_WORD_SEPARATORS,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Compute the effective environment map by applying any active extension
/// `EnvironmentVariableCollection` mutations for `workspace_scope`.
pub fn apply_ext_env_vars(
    env_mgr: Option<&ExtHostEnvVarManager>,
    workspace_scope: Option<&str>,
    base_env: &BTreeMap<String, String>,
    inherit_host_env: bool,
) -> BTreeMap<String, String> {
    let Some(mgr) = env_mgr else {
        return base_env.clone();
    };
    if mgr.revision() == 0 {
        return base_env.clone();
    }
    if inherit_host_env {
        let mut combined: HashMap<String, String> = std::env::vars().collect();
        for (k, v) in base_env {
            combined.insert(k.clone(), v.clone());
        }
        let before = combined.clone();
        mgr.apply_to_env_for_scope(workspace_scope, &mut combined);
        let mut out = base_env.clone();
        for (k, v) in combined {
            if before.get(&k) != Some(&v) {
                out.insert(k, v);
            }
        }
        out
    } else {
        let mut combined: HashMap<String, String> = base_env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        mgr.apply_to_env_for_scope(workspace_scope, &mut combined);
        combined.into_iter().collect()
    }
}

/// Wraps any [`PtySpawner`] (local, remote, or headless) so every spawned shell receives
/// live `ExtensionContext.environmentVariableCollection` mutations from [`ExtHostEnvVarManager`].
pub struct EnvMutatingPtySpawner {
    inner: Arc<dyn PtySpawner>,
    env_mgr: Arc<RwLock<Option<Arc<ExtHostEnvVarManager>>>>,
    workspace_scope: Arc<RwLock<Option<String>>>,
    inherit_host_env: bool,
}

impl EnvMutatingPtySpawner {
    pub fn new(
        inner: Arc<dyn PtySpawner>,
        env_mgr: Arc<RwLock<Option<Arc<ExtHostEnvVarManager>>>>,
        workspace_scope: Arc<RwLock<Option<String>>>,
        inherit_host_env: bool,
    ) -> Self {
        Self {
            inner,
            env_mgr,
            workspace_scope,
            inherit_host_env,
        }
    }
}

impl PtySpawner for EnvMutatingPtySpawner {
    fn spawn_pty(
        &self,
        shell: Option<&str>,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> Result<Box<dyn PtyBackend>, String> {
        let mgr = self.env_mgr.read().clone();
        let scope = self.workspace_scope.read().clone();
        let merged = apply_ext_env_vars(
            mgr.as_deref(),
            scope.as_deref(),
            env,
            self.inherit_host_env,
        );
        self.inner.spawn_pty(shell, cwd, &merged, rows, cols)
    }

    fn spawn_pty_with_options(
        &self,
        shell: Option<&str>,
        args: &[String],
        cwd: &Path,
        env: &BTreeMap<String, String>,
        rows: u16,
        cols: u16,
        integration: Option<&rustcode_terminal::ShellIntegrationConfig>,
    ) -> Result<Box<dyn PtyBackend>, String> {
        let mgr = self.env_mgr.read().clone();
        let scope = self.workspace_scope.read().clone();
        let merged = apply_ext_env_vars(
            mgr.as_deref(),
            scope.as_deref(),
            env,
            self.inherit_host_env,
        );
        self.inner
            .spawn_pty_with_options(shell, args, cwd, &merged, rows, cols, integration)
    }

    fn label(&self) -> Option<String> {
        self.inner.label()
    }
}

#[derive(Debug)]
struct ExtPseudoterminalShared {
    output_queue: VecDeque<u8>,
    pending_input: Vec<String>,
    pending_resize: Option<(u16, u16)>,
    close_requested: bool,
    alive: bool,
    exit_code: Option<i32>,
}

/// Shared handle connecting an extension `Pseudoterminal` (`vscode.window.createTerminal({ pty })`)
/// to a live `TerminalInstance` inside `TerminalPanelView`.
#[derive(Debug, Clone)]
pub struct ExtensionPseudoterminalHandle {
    pub ext_terminal_id: String,
    shared: Arc<Mutex<ExtPseudoterminalShared>>,
}

impl ExtensionPseudoterminalHandle {
    pub fn new(ext_terminal_id: impl Into<String>) -> Self {
        Self {
            ext_terminal_id: ext_terminal_id.into(),
            shared: Arc::new(Mutex::new(ExtPseudoterminalShared {
                output_queue: VecDeque::new(),
                pending_input: Vec::new(),
                pending_resize: None,
                close_requested: false,
                alive: true,
                exit_code: None,
            })),
        }
    }

    pub fn push_output(&self, data: &str) {
        self.shared.lock().output_queue.extend(data.as_bytes());
    }

    pub fn close_with_exit_code(&self, code: Option<i32>) {
        let mut guard = self.shared.lock();
        guard.alive = false;
        guard.exit_code = Some(code.unwrap_or(0));
    }

    pub fn drain_input(&self) -> Vec<String> {
        std::mem::take(&mut self.shared.lock().pending_input)
    }

    pub fn take_pending_resize(&self) -> Option<(u16, u16)> {
        self.shared.lock().pending_resize.take()
    }

    pub fn take_close_requested(&self) -> bool {
        let mut guard = self.shared.lock();
        let req = guard.close_requested;
        guard.close_requested = false;
        req
    }

    pub fn backend(&self) -> Box<dyn PtyBackend> {
        Box::new(ExtensionPseudoterminalBackend {
            shared: Arc::clone(&self.shared),
        })
    }
}

struct ExtensionPseudoterminalBackend {
    shared: Arc<Mutex<ExtPseudoterminalShared>>,
}

impl PtyBackend for ExtensionPseudoterminalBackend {
    fn write_input(&mut self, data: &[u8]) -> Result<(), String> {
        let mut guard = self.shared.lock();
        if !guard.alive {
            return Err("Extension pseudoterminal is closed".to_string());
        }
        guard
            .pending_input
            .push(String::from_utf8_lossy(data).into_owned());
        Ok(())
    }

    fn read_output(&mut self) -> Vec<u8> {
        self.shared.lock().output_queue.drain(..).collect()
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<(), String> {
        let mut guard = self.shared.lock();
        if guard.alive {
            guard.pending_resize = Some((rows.max(1), cols.max(1)));
        }
        Ok(())
    }

    fn send_signal(&mut self, sig: TerminalSignal) -> Result<(), String> {
        let mut guard = self.shared.lock();
        match sig {
            TerminalSignal::Interrupt => {
                if guard.alive {
                    guard.pending_input.push("\x03".to_string());
                }
            }
            TerminalSignal::Kill => {
                guard.alive = false;
                guard.close_requested = true;
                if guard.exit_code.is_none() {
                    guard.exit_code = Some(0);
                }
            }
        }
        Ok(())
    }

    fn try_wait(&mut self) -> Option<i32> {
        let guard = self.shared.lock();
        if guard.alive {
            None
        } else {
            guard.exit_code.or(Some(0))
        }
    }

    fn is_alive(&self) -> bool {
        self.shared.lock().alive
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalAction {
    NewTerminal {
        id: String,
    },
    SplitTerminal {
        id: String,
    },
    CloseTerminal {
        id: String,
    },
    SelectTab {
        tab_index: usize,
    },
    FocusPane {
        id: String,
    },
    CommandExecuted {
        terminal_id: String,
        command: String,
        exit_code: Option<i32>,
    },
    ClearTerminal {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalClickTarget {
    NewButton,
    SplitButton,
    ClearButton,
    KillButton,
    SelectTab(usize),
    CloseTab(usize),
    FocusPane(String),
    ProfileDropdownButton,
    SelectProfile(String),
    ToggleTabsSidebar,
    /// The `...` (Views and More Actions) toolbar button.
    MoreActionsButton,
    SplitDivider {
        tab_index: usize,
        divider_index: usize,
    },
    StickyScrollJump {
        terminal_id: String,
        abs_line: usize,
    },
    CommandQuickFix {
        terminal_id: String,
        abs_line: usize,
    },
    ApplyQuickFix(usize),
    AcceptSuggest(usize),
    FindToggleCase,
    FindToggleWord,
    FindToggleRegex,
    FindPrev,
    FindNext,
    FindClose,
    SidebarSelectTerminal {
        tab_index: usize,
        terminal_id: String,
    },
    SidebarKillTerminal(String),
    SidebarBeginRename(String),
    SidebarToggleAppearance(String),
    SidebarSetIcon {
        terminal_id: String,
        icon: Option<String>,
    },
    SidebarSetColor {
        terminal_id: String,
        color: Option<String>,
    },
    SidebarMoveToEditor(String),
    SidebarMoveToPanel(String),
    RelaunchStaleEnv(String),
}

#[derive(Debug, Clone)]
struct TerminalPanelLayout {
    header_rect: Rect,
    body_rect: Rect,
    pane_area_rect: Rect,
    sidebar_rect: Option<Rect>,
    tab_rects: Vec<(usize, Rect, Rect)>,
    new_btn_rect: Rect,
    profile_btn_rect: Rect,
    split_btn_rect: Rect,
    kill_btn_rect: Rect,
    more_btn_rect: Rect,
    pane_rects: Vec<(String, Rect)>,
    divider_rects: Vec<(usize, usize, Rect, SplitOrientation)>,
}

/// Where the terminal's toolbar goes when the terminal sits in the panel: the panel's own title
/// bar row, which ends at the terminal's top edge. VS Code shows the terminal actions (and, with
/// one terminal, its icon and name) there instead of in a row of their own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalTitleBarSlot {
    /// Height of the host title bar row directly above the terminal's bounds.
    pub height: f32,
    /// Leftmost x the toolbar may use (where the panel's view tabs end).
    pub min_x: f32,
    /// Rightmost x the toolbar may use (where the panel's own actions begin).
    pub max_x: f32,
    /// Pointer position, for the toolbar hover highlight.
    pub hover: Option<Point>,
}

pub struct TerminalPanelView {
    pub manager: TerminalManager,
    pub scroll_offsets: HashMap<String, f32>,
    pub auto_scroll: HashMap<String, bool>,
    pub is_focused: bool,
    pub cursor_blink_visible: bool,
    pub default_cwd: Option<PathBuf>,
    pub default_shell: Option<String>,
    pub last_action: Option<TerminalAction>,
    pub click_targets: RwLock<Vec<(Rect, TerminalClickTarget)>>,
    pub ime_composition: Option<ImeComposition>,
    pub ime_enabled: bool,
    /// When `true` (or when a `PtySpawner` is installed), newly created and default terminals
    /// automatically spawn a real PTY backend (`RemotePtySpawner` remotely, `PortablePtyBackend` locally).
    /// Defaults to `false` so headless unit tests stay deterministic without spawning OS shells.
    pub pty_mode: bool,
    has_custom_spawner: bool,
    ext_env_var_manager: Arc<RwLock<Option<Arc<ExtHostEnvVarManager>>>>,
    workspace_scope: Arc<RwLock<Option<String>>>,
    ext_pty_handles: HashMap<String, ExtensionPseudoterminalHandle>,
    pub contributed_profiles: Vec<TerminalProfileContribution>,
    pub profile_registry: TerminalProfileRegistry,
    pub profile_dropdown: TerminalProfileDropdownState,
    pub tabs_sidebar: TerminalTabsSidebarState,
    pub find: TerminalFindState,
    pub selections: HashMap<String, TerminalSelection>,
    selection_drag: Option<TerminalSelectionDragState>,
    divider_drag: Option<TerminalDividerDragState>,
    active_vt_mouse_button: Option<TerminalMouseButton>,
    pub hovered_link: Option<TerminalHoveredLink>,
    pub hovered_decoration: Option<CommandDecorationHit>,
    last_decoration_hits: RwLock<Vec<(Rect, CommandDecorationHit)>>,
    pub quick_fix_menu: TerminalQuickFixMenuState,
    pub suggest: TerminalSuggestState,
    pub suggest_enabled: bool,
    pub workspace_paths: Vec<String>,
    pub sticky_scroll_enabled: bool,
    pub sticky_scroll_max_lines: usize,
    pub copy_on_selection: bool,
    pub word_separators: String,
    pub enable_persistent_sessions: bool,
    pub last_copied_text: Option<String>,
    pending_events: Vec<TerminalPanelEvent>,
    session_store: Option<TerminalSessionStore>,
    command_nav_cursor: HashMap<String, usize>,
    last_font: RwLock<FontMetrics>,
    last_ui_font: RwLock<FontMetrics>,
    last_body_height: RwLock<f32>,
    last_layout_bounds: RwLock<Option<Rect>>,
    /// `Some` while the toolbar lives in the host's title bar (see [`TerminalTitleBarSlot`]).
    title_bar_slot: RwLock<Option<TerminalTitleBarSlot>>,
    /// The `...` menu under the toolbar (Clear Terminal, Show/Hide Tabs).
    pub more_menu_open: bool,
}

impl Default for TerminalPanelView {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalPanelView {
    pub fn new() -> Self {
        let mut view = Self::empty();
        view.ensure_default_terminal(None);
        view
    }

    pub fn empty() -> Self {
        Self {
            manager: TerminalManager::new(),
            scroll_offsets: HashMap::new(),
            auto_scroll: HashMap::new(),
            is_focused: true,
            cursor_blink_visible: true,
            default_cwd: None,
            default_shell: None,
            last_action: None,
            click_targets: RwLock::new(Vec::new()),
            ime_composition: None,
            ime_enabled: false,
            pty_mode: false,
            has_custom_spawner: false,
            ext_env_var_manager: Arc::new(RwLock::new(None)),
            workspace_scope: Arc::new(RwLock::new(None)),
            ext_pty_handles: HashMap::new(),
            contributed_profiles: Vec::new(),
            profile_registry: TerminalProfileRegistry::detect(),
            profile_dropdown: TerminalProfileDropdownState::default(),
            tabs_sidebar: TerminalTabsSidebarState::default(),
            find: TerminalFindState::default(),
            selections: HashMap::new(),
            selection_drag: None,
            divider_drag: None,
            active_vt_mouse_button: None,
            hovered_link: None,
            hovered_decoration: None,
            last_decoration_hits: RwLock::new(Vec::new()),
            quick_fix_menu: TerminalQuickFixMenuState::default(),
            suggest: TerminalSuggestState::default(),
            suggest_enabled: true,
            workspace_paths: Vec::new(),
            sticky_scroll_enabled: true,
            sticky_scroll_max_lines: 3,
            copy_on_selection: false,
            word_separators: DEFAULT_WORD_SEPARATORS.to_string(),
            enable_persistent_sessions: true,
            last_copied_text: None,
            pending_events: Vec::new(),
            session_store: None,
            command_nav_cursor: HashMap::new(),
            last_font: RwLock::new(FontMetrics::default_monospace()),
            last_ui_font: RwLock::new(FontMetrics::default_monospace()),
            last_body_height: RwLock::new(160.0),
            last_layout_bounds: RwLock::new(None),
            title_bar_slot: RwLock::new(None),
            more_menu_open: false,
        }
    }

    /// Drain outbound panel events for desktop/workbench wiring (clipboard, hyperlinks,
    /// editor-area migration, quick fixes, relaunch-for-env, rename, session restore).
    pub fn take_pending_events(&mut self) -> Vec<TerminalPanelEvent> {
        std::mem::take(&mut self.pending_events)
    }

    /// Return current `ExtHostEnvVarManager` revision (0 when none wired).
    pub fn current_env_revision(&self) -> u64 {
        self.ext_env_var_manager
            .read()
            .as_ref()
            .map(|m| m.revision())
            .unwrap_or(0)
    }

    fn stamp_terminal_env_revision(&mut self, id: &str) {
        let rev = self.current_env_revision();
        if let Some(term) = self.manager.terminal_mut(id) {
            term.env_revision_at_spawn = rev;
        }
    }

    /// Return stale extension environment variable badge info for `terminal_id`, if stale.
    pub fn stale_env_badge(&self, terminal_id: &str) -> Option<StaleEnvBadge> {
        let term = self.manager.terminal(terminal_id)?;
        let mgr = self.ext_env_var_manager.read().clone();
        let scope = self.workspace_scope.read().clone();
        compute_stale_env_badge(
            terminal_id,
            term.env_revision_at_spawn,
            term.exited,
            mgr.as_deref(),
            scope.as_deref(),
        )
    }

    /// Return stale-env badges for all currently running terminals whose env predates the latest
    /// extension `EnvironmentVariableCollection` revision.
    pub fn all_stale_env_badges(&self) -> Vec<StaleEnvBadge> {
        let mgr = self.ext_env_var_manager.read().clone();
        let scope = self.workspace_scope.read().clone();
        let Some(ref env_mgr) = mgr else {
            return Vec::new();
        };
        self.manager
            .terminals()
            .iter()
            .filter_map(|t| {
                compute_stale_env_badge(
                    &t.id,
                    t.env_revision_at_spawn,
                    t.exited,
                    Some(env_mgr.as_ref()),
                    scope.as_deref(),
                )
            })
            .collect()
    }

    /// Relaunch `terminal_id` (or refresh its env in headless mode) using the latest extension
    /// `EnvironmentVariableCollection` mutations and clear its stale-env badge.
    pub fn relaunch_terminal_with_fresh_env(&mut self, terminal_id: &str) -> Result<(), String> {
        let rev = self.current_env_revision();
        let (has_pty, rows, cols) = {
            let term = self
                .manager
                .terminal(terminal_id)
                .ok_or_else(|| format!("Terminal '{terminal_id}' not found"))?;
            (term.has_pty(), term.rows, term.cols)
        };
        let fresh_env = self.resolve_ext_env_vars(&BTreeMap::new());
        if let Some(term) = self.manager.terminal_mut(terminal_id) {
            term.env_vars = fresh_env;
            term.env_revision_at_spawn = rev;
        }
        if has_pty || self.should_spawn_pty() {
            self.manager.spawn_pty_for_terminal(terminal_id, rows, cols)?;
        }
        self.pending_events.push(TerminalPanelEvent::RelaunchForEnv {
            terminal_id: terminal_id.to_string(),
        });
        Ok(())
    }

    /// Apply a batch of `terminal.integrated.*` settings to the panel and manager.
    pub fn apply_settings(&mut self, settings: &TerminalSettingsSnapshot) {
        if let Some(si) = settings.shell_integration_enabled {
            self.manager.set_shell_integration_enabled(si);
        }
        if let Some(sb) = settings.scrollback {
            self.set_scrollback_limit(sb);
        }
        if let Some(sticky) = settings.sticky_scroll_enabled {
            self.sticky_scroll_enabled = sticky;
        }
        if let Some(max_l) = settings.sticky_scroll_max_line_count {
            self.sticky_scroll_max_lines = max_l.clamp(1, 10);
        }
        if let Some(tabs_en) = settings.tabs_enabled {
            self.tabs_sidebar.enabled = tabs_en;
        }
        if let Some(hide) = settings.tabs_hide_condition {
            self.tabs_sidebar.hide_condition = hide;
        }
        if !self.tabs_sidebar_visible() {
            self.tabs_sidebar.cancel_rename();
        }
        if let Some(cos) = settings.copy_on_selection {
            self.copy_on_selection = cos;
        }
        if let Some(ref sep) = settings.word_separators {
            self.word_separators = sep.clone();
        }
        if let Some(sug) = settings.suggest_enabled {
            self.suggest_enabled = sug;
            if !sug {
                self.suggest.close();
            }
        }
        if let Some(persist) = settings.enable_persistent_sessions {
            self.enable_persistent_sessions = persist;
        }
        if settings.profiles_json.is_some() || settings.default_profile.is_some() {
            self.configure_profiles_from_json(
                settings.profiles_json.as_ref(),
                settings.default_profile.clone(),
            );
        }
    }

    /// Enable or disable automatic OSC 633 shell integration injection
    /// (`terminal.integrated.shellIntegration.enabled`).
    pub fn set_shell_integration_enabled(&mut self, enabled: bool) {
        self.manager.set_shell_integration_enabled(enabled);
    }

    /// Materialize and return the integration script path for `bash`, `zsh`, `pwsh`, or `fish`
    /// (supports Phase 8 `--locate-shell-integration-path`).
    pub fn locate_shell_integration_path(&self, shell_name: &str) -> Result<PathBuf, String> {
        locate_shell_integration_path_by_name(
            shell_name,
            self.manager.shell_integration_config().script_dir.as_deref(),
        )
    }

    /// Update the scrollback line cap (`terminal.integrated.scrollback`) for existing and new grids.
    pub fn set_scrollback_limit(&mut self, max_lines: usize) {
        self.manager.set_default_max_scrollback(max_lines, true);
    }

    /// Apply workbench theme ANSI 16-color palette + default fg/bg/cursor/selection directly
    /// to every live terminal cell grid.
    pub fn apply_theme_palette(&mut self, theme: &WorkbenchThemeStyles) {
        let palette = terminal_color_palette_from_theme(theme);
        let ids: Vec<String> = self
            .manager
            .terminals()
            .iter()
            .map(|t| t.id.clone())
            .collect();
        for id in ids {
            if let Some(term) = self.manager.terminal_mut(&id) {
                term.grid_mut().set_palette(Some(palette.clone()));
            }
        }
    }

    /// Apply `terminal.integrated.profiles.<os>` JSON overrides and `defaultProfile.<os>`.
    pub fn configure_profiles_from_json(
        &mut self,
        profiles_json: Option<&serde_json::Value>,
        default_profile: Option<String>,
    ) {
        let overrides = profiles_json
            .map(parse_user_profiles_json)
            .unwrap_or_default();
        self.profile_registry
            .apply_user_overrides(&overrides, default_profile, |p| {
                let path = Path::new(p);
                if p.contains('/') || p.contains('\\') {
                    path.is_file()
                } else {
                    !p.trim().is_empty()
                }
            });
    }

    pub fn detected_profiles(&self) -> &[TerminalProfile] {
        self.profile_registry.profiles()
    }

    pub fn default_profile(&self) -> Option<&TerminalProfile> {
        self.profile_registry.default_profile()
    }

    /// Close the open shell (profile) list on Escape or on a click anywhere outside it, as
    /// VS Code's dropdown menus do; ArrowUp/ArrowDown/Enter pick from it. Call before the
    /// event is routed anywhere else. Returns `true` when the event was used up.
    pub fn dismiss_profile_dropdown_for(&mut self, event: &InputEvent) -> bool {
        if self.more_menu_open {
            return self.dismiss_more_menu_for(event);
        }
        if !self.profile_dropdown.open {
            return false;
        }
        match event {
            InputEvent::KeyDown(key) => {
                let rows = self.profile_registry.profiles().len().min(10);
                match key.key {
                    KeyCode::Escape => {
                        self.profile_dropdown.open = false;
                        true
                    }
                    KeyCode::ArrowDown if rows > 0 => {
                        self.profile_dropdown.selected_index =
                            (self.profile_dropdown.selected_index + 1) % rows;
                        true
                    }
                    KeyCode::ArrowUp if rows > 0 => {
                        self.profile_dropdown.selected_index =
                            (self.profile_dropdown.selected_index + rows - 1) % rows;
                        true
                    }
                    KeyCode::Enter => {
                        let picked = self
                            .profile_registry
                            .profiles()
                            .get(self.profile_dropdown.selected_index)
                            .map(|p| p.id.clone());
                        self.profile_dropdown.open = false;
                        if let Some(id) = picked {
                            let _ = self.create_terminal_from_profile(&id, None);
                        }
                        true
                    }
                    // Any other key (a shortcut such as Run Task) closes the list and goes on.
                    _ => {
                        self.profile_dropdown.open = false;
                        false
                    }
                }
            }
            InputEvent::MouseDown(mouse) => {
                let inside = self.click_targets.read().iter().any(|(rect, target)| {
                    matches!(
                        target,
                        TerminalClickTarget::SelectProfile(_)
                            | TerminalClickTarget::ProfileDropdownButton
                    ) && rect.contains(mouse.position)
                });
                if !inside {
                    self.profile_dropdown.open = false;
                }
                false
            }
            _ => false,
        }
    }

    /// Close the toolbar's `...` menu on Escape (used up) or on a click outside it (passed on).
    fn dismiss_more_menu_for(&mut self, event: &InputEvent) -> bool {
        match event {
            InputEvent::KeyDown(key) => {
                self.more_menu_open = false;
                key.key == KeyCode::Escape
            }
            InputEvent::MouseDown(mouse) => {
                let tabs_shown = self.tabs_sidebar_visible();
                let rows = render_overlays::more_actions_menu_rows(tabs_shown);
                let inside = self.click_targets.read().iter().any(|(rect, target)| {
                    (*target == TerminalClickTarget::MoreActionsButton
                        || rows.iter().any(|(_, row, _)| row == target))
                        && rect.contains(mouse.position)
                });
                if !inside {
                    self.more_menu_open = false;
                }
                false
            }
            _ => false,
        }
    }

    /// Spawn a new terminal from a named/ID profile in `profile_registry`.
    pub fn create_terminal_from_profile(
        &mut self,
        name_or_id: &str,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        let profile = self
            .profile_registry
            .resolve(name_or_id)
            .cloned()
            .ok_or_else(|| format!("Unknown terminal profile '{name_or_id}'"))?;
        let id = self.create_terminal_with_args(
            Some(&profile.name),
            Some(&profile.path),
            &profile.args,
            cwd,
        );
        if let Some(term) = self.manager.terminal_mut(&id) {
            term.profile_id = Some(profile.id.clone());
            term.shell_args = profile.args.clone();
            if profile.icon.is_some() {
                term.icon = profile.icon.clone();
            }
            if profile.color.is_some() {
                term.color = profile.color.clone();
            }
            if profile.override_name {
                term.custom_title = Some(profile.name.clone());
            }
            TerminalProfileRegistry::apply_profile_env(&profile, &mut term.env_vars);
        }
        self.profile_dropdown.open = false;
        self.pending_events.push(TerminalPanelEvent::ProfileSelected {
            profile_id: profile.id,
            terminal_id: id.clone(),
        });
        Ok(id)
    }

    /// Put the toolbar into the host's title bar row above the terminal (`Some`), or give the
    /// terminal a toolbar row of its own (`None`). The host calls this each time it draws.
    pub fn set_title_bar_slot(&self, slot: Option<TerminalTitleBarSlot>) {
        *self.title_bar_slot.write() = slot;
    }

    pub fn title_bar_slot(&self) -> Option<TerminalTitleBarSlot> {
        *self.title_bar_slot.read()
    }

    /// The toolbar button under `pos` as of the last draw, with its tooltip, for the host's
    /// shared hover highlight and tooltip.
    pub fn toolbar_hover_target(&self, pos: Point) -> Option<(&'static str, Rect, &'static str)> {
        self.click_targets
            .read()
            .iter()
            .rev()
            .find(|(r, _)| r.contains(pos))
            .and_then(|(r, t)| {
                let (key, tip) = match t {
                    TerminalClickTarget::NewButton => ("new", "New Terminal (Ctrl+Shift+`)"),
                    TerminalClickTarget::ProfileDropdownButton => {
                        ("profile", "Launch Profile...")
                    }
                    TerminalClickTarget::SplitButton => ("split", "Split Terminal (Ctrl+Shift+5)"),
                    TerminalClickTarget::KillButton => ("kill", "Kill Terminal"),
                    TerminalClickTarget::MoreActionsButton => {
                        ("more", "Views and More Actions...")
                    }
                    _ => return None,
                };
                Some((key, *r, tip))
            })
    }

    /// Toggle right-side Terminal Tabs sidebar visibility.
    pub fn toggle_tabs_sidebar(&mut self) -> bool {
        if self.tabs_sidebar_visible() {
            self.tabs_sidebar.enabled = false;
            self.tabs_sidebar.cancel_rename();
        } else {
            self.tabs_sidebar.enabled = true;
            self.tabs_sidebar.hide_condition = TerminalTabsHideCondition::Never;
        }
        self.tabs_sidebar_visible()
    }

    pub fn tabs_sidebar_visible(&self) -> bool {
        let tab_count = self.manager.tab_count();
        let pane_count: usize = self.manager.tabs().iter().map(|t| t.pane_ids.len()).sum();
        let editor_count = self.manager.editor_terminals().len();
        self.tabs_sidebar
            .should_show(tab_count, pane_count, editor_count)
    }

    /// Returns `true` when the right-side Terminal Tabs sidebar is both visible under
    /// `terminal.integrated.tabs.enabled`/`hideCondition` AND wide enough to be rendered.
    pub fn tabs_sidebar_rendered(&self, bounds: Rect) -> bool {
        self.tabs_sidebar_visible() && bounds.width() >= 340.0
    }

    /// Split active terminal vertically (top-to-bottom).
    pub fn split_active_terminal_vertical(&mut self) -> String {
        if let Some(tab_idx) = self.manager.active_tab_index() {
            self.manager
                .set_tab_split_orientation(tab_idx, SplitOrientation::Vertical);
        }
        self.split_active_terminal()
    }

    /// Rename a terminal inline (emits [`TerminalPanelEvent::TerminalRenamed`]).
    pub fn rename_terminal(&mut self, id: &str, new_title: Option<String>) -> bool {
        if !self.manager.rename_terminal(id, new_title) {
            return false;
        }
        if let Some(term) = self.manager.terminal(id) {
            self.pending_events.push(TerminalPanelEvent::TerminalRenamed {
                terminal_id: id.to_string(),
                title: term.display_title().to_string(),
            });
        }
        true
    }

    pub fn set_terminal_icon(&mut self, id: &str, icon: Option<String>) -> bool {
        if !self.manager.set_terminal_icon(id, icon) {
            return false;
        }
        if let Some(term) = self.manager.terminal(id) {
            self.pending_events
                .push(TerminalPanelEvent::TerminalAppearanceChanged {
                    terminal_id: id.to_string(),
                    icon: term.icon.clone(),
                    color: term.color.clone(),
                });
        }
        true
    }

    pub fn set_terminal_color(&mut self, id: &str, color: Option<String>) -> bool {
        if !self.manager.set_terminal_color(id, color) {
            return false;
        }
        if let Some(term) = self.manager.terminal(id) {
            self.pending_events
                .push(TerminalPanelEvent::TerminalAppearanceChanged {
                    terminal_id: id.to_string(),
                    icon: term.icon.clone(),
                    color: term.color.clone(),
                });
        }
        true
    }

    /// Move `terminal_id` into the editor area (emitting [`TerminalPanelEvent::MoveToEditorArea`]).
    pub fn move_terminal_to_editor(&mut self, terminal_id: &str) -> bool {
        let Some(title) = self
            .manager
            .terminal(terminal_id)
            .map(|t| t.display_title().to_string())
        else {
            return false;
        };
        if self.manager.move_terminal_to_editor(terminal_id) {
            self.pending_events.push(TerminalPanelEvent::MoveToEditorArea {
                terminal_id: terminal_id.to_string(),
                title,
            });
            true
        } else {
            false
        }
    }

    /// Move an editor-area terminal back into the bottom panel.
    pub fn move_terminal_to_panel(&mut self, terminal_id: &str) -> bool {
        if self.manager.move_terminal_to_panel(terminal_id) {
            self.is_focused = true;
            self.pending_events.push(TerminalPanelEvent::MoveToPanel {
                terminal_id: terminal_id.to_string(),
            });
            true
        } else {
            false
        }
    }

    /// Create a new terminal hosted directly in the editor area.
    pub fn create_editor_terminal(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
    ) -> String {
        let id = self.create_terminal(title, shell, cwd);
        self.move_terminal_to_editor(&id);
        id
    }

    /// Describe all terminals currently hosted as editor tabs.
    pub fn editor_terminal_descriptors(&self) -> Vec<EditorTerminalTabDescriptor> {
        let rev = self.current_env_revision();
        self.manager
            .editor_terminals()
            .into_iter()
            .map(|t| EditorTerminalTabDescriptor {
                terminal_id: t.id.clone(),
                title: t.display_title().to_string(),
                icon: t.icon.clone(),
                color: t.color.clone(),
                cwd: t.cwd.clone(),
                exited: t.exited,
                has_pty: t.has_pty(),
                last_exit_code: t.last_exit_code,
                env_stale: !t.exited && rev != t.env_revision_at_spawn,
            })
            .collect()
    }

    /// Attach a [`TerminalSessionStore`] for persistent session reconnection across reloads.
    pub fn set_session_store(&mut self, store: Option<TerminalSessionStore>) {
        self.session_store = store;
    }

    pub fn session_store(&self) -> Option<&TerminalSessionStore> {
        self.session_store.as_ref()
    }

    /// Save all non-transient terminal sessions + bounded scrollback to the attached store.
    pub fn save_sessions(&mut self) -> Result<usize, String> {
        if !self.enable_persistent_sessions {
            return Ok(0);
        }
        let store = self
            .session_store
            .as_ref()
            .ok_or_else(|| "No TerminalSessionStore configured".to_string())?;
        let count = store.save_manager(&self.manager)?;
        self.pending_events.push(TerminalPanelEvent::SessionSaved {
            path: store.store_path().to_path_buf(),
            session_count: count,
        });
        Ok(count)
    }

    /// Save sessions AND detach running PTYs into [`rustcode_terminal::LiveSessionRegistry`]
    /// so a reload reconnects to the live shell processes without killing them.
    pub fn save_and_detach_sessions(&mut self) -> Result<(usize, usize), String> {
        if !self.enable_persistent_sessions {
            return Ok((0, 0));
        }
        let store = self
            .session_store
            .clone()
            .ok_or_else(|| "No TerminalSessionStore configured".to_string())?;
        let saved = store.save_manager(&self.manager)?;
        let detached = store.detach_live_sessions(&mut self.manager);
        self.pending_events.push(TerminalPanelEvent::SessionSaved {
            path: store.store_path().to_path_buf(),
            session_count: saved,
        });
        Ok((saved, detached))
    }

    /// Restore persisted sessions from disk, reattaching live PTYs from the registry where alive.
    pub fn restore_sessions(
        &mut self,
        respawn_if_detached: bool,
    ) -> Result<SessionRestoreReport, String> {
        self.restore_sessions_in_workspace(respawn_if_detached, &[])
    }

    /// Restore persisted sessions, starting any session saved outside `workspace_roots` in the
    /// first workspace root (see [`TerminalSessionStore::restore_into_manager_in_workspace`]).
    pub fn restore_sessions_in_workspace(
        &mut self,
        respawn_if_detached: bool,
        workspace_roots: &[std::path::PathBuf],
    ) -> Result<SessionRestoreReport, String> {
        if !self.enable_persistent_sessions {
            return Ok(SessionRestoreReport::default());
        }
        let store = self
            .session_store
            .clone()
            .ok_or_else(|| "No TerminalSessionStore configured".to_string())?;
        let report = store.restore_into_manager_in_workspace(
            &mut self.manager,
            respawn_if_detached,
            workspace_roots,
        )?;
        for id in &report.restored_ids {
            self.auto_scroll.insert(id.clone(), true);
        }
        self.pending_events.push(TerminalPanelEvent::SessionRestored {
            restored_count: report.restored_count,
            reattached_live_count: report.reattached_live_count,
        });
        Ok(report)
    }

    /// Return currently selected text for `terminal_id` (or the active terminal when `None`).
    pub fn get_selected_text(&self, terminal_id: Option<&str>) -> Option<String> {
        let term = match terminal_id {
            Some(id) => self.manager.terminal(id)?,
            None => self.manager.active_terminal()?,
        };
        let sel = self.selections.get(&term.id)?;
        if sel.is_empty() {
            return None;
        }
        let lines = term.all_text_lines();
        let text = sel.extract_text(&lines);
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    pub fn clear_selection(&mut self, terminal_id: Option<&str>) {
        match terminal_id {
            Some(id) => {
                self.selections.remove(id);
            }
            None => {
                if let Some(id) = self.manager.active_terminal().map(|t| t.id.clone()) {
                    self.selections.remove(&id);
                }
            }
        }
    }

    pub fn select_all(&mut self, terminal_id: Option<&str>) -> bool {
        let Some(term) = (match terminal_id {
            Some(id) => self.manager.terminal(id),
            None => self.manager.active_terminal(),
        }) else {
            return false;
        };
        let lines = term.all_text_lines();
        if lines.is_empty() {
            return false;
        }
        let last_line = lines.len() - 1;
        let last_cols = lines[last_line].chars().count();
        self.selections.insert(
            term.id.clone(),
            TerminalSelection::line_range(0, last_line, last_cols),
        );
        true
    }

    /// Copy the active selection of `terminal_id` (or active terminal), storing into
    /// `last_copied_text` and emitting [`TerminalPanelEvent::CopyToClipboard`].
    pub fn copy_selection(&mut self, terminal_id: Option<&str>) -> Option<String> {
        let id = terminal_id
            .map(str::to_string)
            .or_else(|| self.manager.active_terminal().map(|t| t.id.clone()))?;
        let text = self.get_selected_text(Some(&id))?;
        self.last_copied_text = Some(text.clone());
        self.pending_events.push(TerminalPanelEvent::CopyToClipboard {
            terminal_id: id,
            text: text.clone(),
        });
        Some(text)
    }

    /// Paste `text` into the active terminal honoring `DECSET 2004` bracketed paste mode.
    pub fn paste_text(&mut self, text: &str) -> Result<(), String> {
        let Some(term) = self.manager.active_terminal_mut() else {
            return Err("No active terminal".to_string());
        };
        let id = term.id.clone();
        term.send_paste(text)?;
        if term.has_pty() {
            term.grid_mut().scroll_to_bottom();
        }
        self.auto_scroll.insert(id, true);
        Ok(())
    }

    /// Scroll a terminal viewport so `abs_line` is visible at the top of the viewport.
    pub fn scroll_terminal_to_abs_line(&mut self, terminal_id: &str, abs_line: usize) -> bool {
        let Some(term) = self.manager.terminal_mut(terminal_id) else {
            return false;
        };
        if term.has_pty() {
            term.grid_mut().scroll_to_abs_line(abs_line);
            let at_bottom = term.grid().display_offset() == 0;
            self.auto_scroll.insert(terminal_id.to_string(), at_bottom);
        } else {
            let line_h = self.last_font.read().line_height.max(1.0);
            let body_h = *self.last_body_height.read();
            let max_scroll = self.compute_max_scroll_lines(terminal_id, body_h, line_h);
            let target = (abs_line as f32).clamp(0.0, max_scroll);
            self.scroll_offsets.insert(terminal_id.to_string(), target);
            self.auto_scroll
                .insert(terminal_id.to_string(), target >= max_scroll - 0.1);
        }
        true
    }

    /// Jump to the previous OSC 633 command prompt (`Ctrl+Up`).
    pub fn navigate_previous_command(&mut self) -> Option<usize> {
        let (id, cur_line, target) = {
            let term = self.manager.active_terminal()?;
            let default_line = if term.has_pty() {
                term.grid().cursor_abs_line().saturating_add(1)
            } else {
                term.lines.len().saturating_add(1)
            };
            let from = self
                .command_nav_cursor
                .get(&term.id)
                .copied()
                .unwrap_or(default_line);
            let prev = term.shell_integration().previous_command_line(from)?;
            (term.id.clone(), from, prev)
        };
        let _ = cur_line;
        self.command_nav_cursor.insert(id.clone(), target);
        self.scroll_terminal_to_abs_line(&id, target);
        Some(target)
    }

    /// Jump to the next OSC 633 command prompt (`Ctrl+Down`).
    pub fn navigate_next_command(&mut self) -> Option<usize> {
        let (id, target) = {
            let term = self.manager.active_terminal()?;
            let default_line = if term.has_pty() {
                term.grid().viewport_top_abs_line()
            } else {
                self.scroll_offsets
                    .get(&term.id)
                    .copied()
                    .unwrap_or(0.0) as usize
            };
            let from = self
                .command_nav_cursor
                .get(&term.id)
                .copied()
                .unwrap_or(default_line);
            let next = term.shell_integration().next_command_line(from)?;
            (term.id.clone(), next)
        };
        self.command_nav_cursor.insert(id.clone(), target);
        self.scroll_terminal_to_abs_line(&id, target);
        Some(target)
    }

    /// Select lines from the current anchor/command to the previous OSC 633 command (`Ctrl+Shift+Up`).
    pub fn select_to_previous_command(&mut self) -> Option<TerminalSelection> {
        let (id, anchor_line, target_line, end_len) = {
            let term = self.manager.active_terminal()?;
            let lines = term.all_text_lines();
            let current = self
                .command_nav_cursor
                .get(&term.id)
                .copied()
                .unwrap_or_else(|| {
                    if term.has_pty() {
                        term.grid().cursor_abs_line()
                    } else {
                        lines.len().saturating_sub(1)
                    }
                });
            let target = term.shell_integration().previous_command_line(current)?;
            let anchor = self
                .selections
                .get(&term.id)
                .map(|s| s.anchor.abs_line)
                .unwrap_or(current);
            let end_l = anchor.max(target);
            let end_len = lines.get(end_l).map(|l| l.chars().count()).unwrap_or(0);
            (term.id.clone(), anchor, target, end_len)
        };
        self.command_nav_cursor.insert(id.clone(), target_line);
        let sel = TerminalSelection::new(
            TerminalGridPoint::new(anchor_line, end_len),
            TerminalGridPoint::new(target_line, 0),
            TerminalSelectionMode::Line,
        );
        self.selections.insert(id.clone(), sel);
        self.scroll_terminal_to_abs_line(&id, target_line);
        Some(sel)
    }

    /// Select lines from the current anchor/command to the next OSC 633 command (`Ctrl+Shift+Down`).
    pub fn select_to_next_command(&mut self) -> Option<TerminalSelection> {
        let (id, anchor_line, target_line, end_len) = {
            let term = self.manager.active_terminal()?;
            let lines = term.all_text_lines();
            let current = self
                .command_nav_cursor
                .get(&term.id)
                .copied()
                .unwrap_or_else(|| {
                    if term.has_pty() {
                        term.grid().viewport_top_abs_line()
                    } else {
                        0
                    }
                });
            let target = term.shell_integration().next_command_line(current)?;
            let anchor = self
                .selections
                .get(&term.id)
                .map(|s| s.anchor.abs_line)
                .unwrap_or(current);
            let end_len = lines.get(target).map(|l| l.chars().count()).unwrap_or(0);
            (term.id.clone(), anchor, target, end_len)
        };
        self.command_nav_cursor.insert(id.clone(), target_line);
        let sel = TerminalSelection::new(
            TerminalGridPoint::new(anchor_line, 0),
            TerminalGridPoint::new(target_line, end_len),
            TerminalSelectionMode::Line,
        );
        self.selections.insert(id.clone(), sel);
        self.scroll_terminal_to_abs_line(&id, target_line);
        Some(sel)
    }

    /// Open Find in Terminal (`Ctrl+F`), pre-filling from single-line selection when available.
    pub fn open_find(&mut self, initial_query: Option<String>) {
        let q = initial_query.or_else(|| {
            self.get_selected_text(None)
                .filter(|t| !t.is_empty() && !t.contains('\n'))
        });
        self.find.open_bar(q);
        self.recompute_find_matches();
    }

    pub fn close_find(&mut self) {
        self.find.close();
    }

    pub fn recompute_find_matches(&mut self) {
        let Some(term) = self.manager.active_terminal() else {
            self.find.matches.clear();
            self.find.active_index = None;
            return;
        };
        let lines = term.all_text_lines();
        self.find.recompute(&lines);
    }

    pub fn find_next(&mut self) -> Option<rustcode_terminal::TerminalFindMatch> {
        let m = self.find.next_match()?;
        if let Some(id) = self.manager.active_terminal().map(|t| t.id.clone()) {
            self.scroll_terminal_to_abs_line(&id, m.abs_line.saturating_sub(1));
        }
        Some(m)
    }

    pub fn find_prev(&mut self) -> Option<rustcode_terminal::TerminalFindMatch> {
        let m = self.find.prev_match()?;
        if let Some(id) = self.manager.active_terminal().map(|t| t.id.clone()) {
            self.scroll_terminal_to_abs_line(&id, m.abs_line.saturating_sub(1));
        }
        Some(m)
    }

    /// Open quick fixes for a specific command `abs_line` or the latest failed command.
    pub fn open_quick_fixes(&mut self, terminal_id: Option<&str>, abs_line: Option<usize>) -> bool {
        let Some(term) = (match terminal_id {
            Some(id) => self.manager.terminal(id),
            None => self.manager.active_terminal(),
        }) else {
            return false;
        };
        let tid = term.id.clone();
        let found = if let Some(ln) = abs_line {
            term.shell_integration()
                .decoration_at_line(ln)
                .filter(|d| !d.quick_fixes.is_empty())
                .map(|d| (Some(d.abs_line), d.quick_fixes))
        } else {
            term.shell_integration()
                .last_failed_quick_fixes()
                .map(|(ln, slice)| (ln, slice.to_vec()))
        };
        if let Some((anchor, items)) = found {
            self.quick_fix_menu.open_for(tid, anchor, items);
            true
        } else {
            self.quick_fix_menu.close();
            false
        }
    }

    /// Execute the quick fix at `index` inside the active quick-fix menu.
    pub fn apply_quick_fix(&mut self, index: usize) -> bool {
        let Some(fix) = self.quick_fix_menu.items.get(index).cloned() else {
            return false;
        };
        let Some(tid) = self
            .quick_fix_menu
            .terminal_id
            .clone()
            .or_else(|| self.manager.active_terminal().map(|t| t.id.clone()))
        else {
            return false;
        };
        self.quick_fix_menu.close();
        if self
            .send_text_to_terminal(&tid, &fix.command, fix.add_newline)
            .is_ok()
        {
            self.pending_events.push(TerminalPanelEvent::QuickFixApplied {
                terminal_id: tid,
                fix_id: fix.id,
                command: fix.command,
            });
            true
        } else {
            false
        }
    }

    /// Trigger or refresh the inline Terminal Suggest popup for the active terminal.
    pub fn trigger_suggest(&mut self) -> bool {
        if !self.suggest_enabled {
            return false;
        }
        let Some(term) = self.manager.active_terminal() else {
            return false;
        };
        let input_before = if term.has_pty() {
            let snap = term.grid_snapshot();
            let row_text = snap
                .row_text(snap.cursor_row as usize)
                .unwrap_or_default();
            let prefix: String = row_text.chars().take(snap.cursor_col as usize).collect();
            // Strip common prompt prefixes (`$ `, `> `, `# `) when extracting typed PTY input.
            extract_pty_typed_input(&prefix).to_string()
        } else {
            term.input_before_cursor().to_string()
        };
        let (replace_start, query, items) = compute_suggestions(
            &input_before,
            &term.cwd,
            &term.command_history,
            &term.shell_integration().executions,
            &self.workspace_paths,
            12,
        );
        self.suggest.open_with(items, replace_start, query);
        self.suggest.visible
    }

    /// Accept the suggestion at `index` (or selected index when `None`).
    pub fn accept_suggest(&mut self, index: Option<usize>) -> bool {
        if !self.suggest.visible {
            return false;
        }
        if let Some(i) = index {
            if i < self.suggest.items.len() {
                self.suggest.selected_index = i;
            } else {
                return false;
            }
        }
        let Some(term) = self.manager.active_terminal_mut() else {
            return false;
        };
        if term.has_pty() {
            let Some(item) = self.suggest.selected().cloned() else {
                return false;
            };
            let query_len = self.suggest.query.chars().count();
            self.suggest.close();
            if let Some(suffix) = item.insert_text.strip_prefix(&self.suggest.query) {
                let _ = term.send_pty_str(suffix);
            } else {
                let mut payload = vec![0x7f; query_len];
                payload.extend_from_slice(item.insert_text.as_bytes());
                let _ = term.send_pty_input(&payload);
            }
            true
        } else {
            let before = term.input_before_cursor().to_string();
            let Some((start_char, insert_text)) = self.suggest.accept_for_input(&before) else {
                return false;
            };
            let chars_to_drop = term.cursor_pos.saturating_sub(start_char);
            for _ in 0..chars_to_drop {
                term.backspace();
            }
            term.insert_str(&insert_text);
            true
        }
    }

    /// Forward an explicit [`TerminalKey`] (including `TerminalKey::Insert`) directly to the active PTY.
    pub fn send_terminal_key(
        &mut self,
        key: TerminalKey,
        modifiers: TerminalKeyModifiers,
    ) -> Result<Option<Vec<u8>>, String> {
        let Some(term) = self.manager.active_terminal_mut() else {
            return Err("No active terminal".to_string());
        };
        let id = term.id.clone();
        let sent = term.send_encoded_key(key, modifiers)?;
        if term.has_pty() && sent.is_some() {
            term.grid_mut().scroll_to_bottom();
            let _ = term.poll_pty();
            self.auto_scroll.insert(id, true);
        }
        Ok(sent)
    }

    /// Return all rendered command decoration hits from the latest frame (with exit code tooltips).
    pub fn visible_command_decorations(&self) -> Vec<CommandDecorationHit> {
        self.last_decoration_hits
            .read()
            .iter()
            .map(|(_, h)| h.clone())
            .collect()
    }

    /// Look up a hyperlink (OSC 8, `https?://`, or `file:line:col`) at screen position `pos`
    /// inside a pane `pane_rect` for `term_id`.
    pub fn link_at_point(
        &self,
        term_id: &str,
        pos: Point,
        pane_rect: Rect,
        font: &FontMetrics,
    ) -> Option<TerminalHoveredLink> {
        let term = self.manager.terminal(term_id)?;
        let (vp_row, col, abs_line) = self.point_to_cell(term, pos, pane_rect, font)?;
        if term.has_pty() {
            let snap = term.grid_snapshot();
            if let Some(osc8) = snap.hyperlink_at(vp_row, col) {
                if is_safe_osc8_uri(&osc8.uri) {
                    let row_str = snap.row_text(vp_row).unwrap_or_default();
                    let text: String = row_str
                        .chars()
                        .skip(osc8.start_col)
                        .take(osc8.end_col.saturating_sub(osc8.start_col))
                        .collect();
                    return Some(TerminalHoveredLink {
                        terminal_id: term_id.to_string(),
                        viewport_row: vp_row,
                        start_col: osc8.start_col,
                        end_col: osc8.end_col,
                        text,
                        target: TerminalLinkTarget::Osc8 {
                            uri: osc8.uri.clone(),
                            id: osc8.id.clone(),
                        },
                    });
                }
            }
            let row_text = snap.row_text(vp_row)?;
            for lnk in detect_terminal_links(&row_text) {
                if col >= lnk.start_col && col < lnk.end_col {
                    return Some(TerminalHoveredLink {
                        terminal_id: term_id.to_string(),
                        viewport_row: vp_row,
                        start_col: lnk.start_col,
                        end_col: lnk.end_col,
                        text: lnk.text,
                        target: lnk.target,
                    });
                }
            }
        } else if let Some(row_text) = term.lines.get(abs_line) {
            for lnk in detect_terminal_links(row_text) {
                if col >= lnk.start_col && col < lnk.end_col {
                    return Some(TerminalHoveredLink {
                        terminal_id: term_id.to_string(),
                        viewport_row: vp_row,
                        start_col: lnk.start_col,
                        end_col: lnk.end_col,
                        text: lnk.text,
                        target: lnk.target,
                    });
                }
            }
        }
        None
    }

    fn emit_link_event(&mut self, target: TerminalLinkTarget) -> bool {
        match target {
            TerminalLinkTarget::Url { url } => {
                self.pending_events.push(TerminalPanelEvent::OpenUrl { url });
                true
            }
            TerminalLinkTarget::File { path, line, column } => {
                self.pending_events.push(TerminalPanelEvent::OpenFileLink {
                    path,
                    line,
                    column,
                });
                true
            }
            TerminalLinkTarget::Osc8 { uri, .. } => {
                if !is_safe_osc8_uri(&uri) {
                    return false;
                }
                if let Some(path) = normalize_file_uri_to_path(&uri) {
                    self.pending_events.push(TerminalPanelEvent::OpenFileLink {
                        path,
                        line: None,
                        column: None,
                    });
                } else {
                    self.pending_events
                        .push(TerminalPanelEvent::OpenUrl { url: uri });
                }
                true
            }
        }
    }

    /// Map a pointer `pos` inside `pane_rect` to `(viewport_row, col, abs_line)`.
    fn point_to_cell(
        &self,
        term: &rustcode_terminal::TerminalInstance,
        pos: Point,
        pane_rect: Rect,
        font: &FontMetrics,
    ) -> Option<(usize, usize, usize)> {
        if !pane_rect.contains(pos) {
            return None;
        }
        let pad_x = 10.0;
        let pad_y = 4.0;
        let char_w = font.char_width.max(1.0);
        let line_h = font.line_height.max(1.0);
        let rel_x = (pos.x - (pane_rect.min_x() + pad_x)).max(0.0);
        let rel_y = (pos.y - (pane_rect.min_y() + pad_y)).max(0.0);
        let vp_row = (rel_y / line_h).floor() as usize;
        let col = (rel_x / char_w).floor() as usize;
        let top_abs = self.viewport_top_abs_line(term, pane_rect.height(), line_h);
        Some((vp_row, col, top_abs.saturating_add(vp_row)))
    }

    fn viewport_top_abs_line(
        &self,
        term: &rustcode_terminal::TerminalInstance,
        pane_h: f32,
        line_h: f32,
    ) -> usize {
        if term.has_pty() {
            term.grid().viewport_top_abs_line()
        } else {
            let max_scroll = self.compute_max_scroll_lines(&term.id, pane_h, line_h);
            let auto = self.auto_scroll.get(&term.id).copied().unwrap_or(true);
            let scroll_top = if auto {
                max_scroll
            } else {
                self.scroll_offsets
                    .get(&term.id)
                    .copied()
                    .unwrap_or(max_scroll)
                    .clamp(0.0, max_scroll)
            };
            scroll_top.floor().max(0.0) as usize
        }
    }

    /// Render a single terminal session hosted inside an editor tab (Deliverable #15).
    pub fn render_editor_terminal(
        &self,
        terminal_id: &str,
        bounds: Rect,
        focused: bool,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) -> bool {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return false;
        }
        let Some(term) = self.manager.terminal(terminal_id) else {
            return false;
        };
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.terminal.background));
        scene.push_clip(bounds);
        let mut dummy_targets = Vec::new();
        let mut dummy_hits = Vec::new();
        self.render_single_pane(
            term,
            bounds,
            focused,
            theme,
            font,
            scene,
            &mut dummy_targets,
            &mut dummy_hits,
        );
        scene.pop_clip();
        theme.push_contrast_outline(scene, bounds, focused);
        true
    }

    /// Route an input event to an editor-area hosted terminal.
    pub fn handle_editor_terminal_event(
        &mut self,
        terminal_id: &str,
        event: &InputEvent,
        bounds: Rect,
    ) -> EventResult {
        if self
            .manager
            .terminal(terminal_id)
            .is_none_or(|t| t.location != TerminalLocation::Editor)
        {
            return EventResult::Ignored;
        }
        let prev_active = self.manager.active_terminal().map(|t| t.id.clone());
        self.manager.set_active_terminal(terminal_id);
        let prev_focused = self.is_focused;
        self.is_focused = true;
        let res = match event {
            InputEvent::KeyDown(_) | InputEvent::ImeCommit(_) | InputEvent::ImePreedit { .. } => {
                self.handle_event(event, bounds)
            }
            InputEvent::MouseDown(mouse) if bounds.contains(mouse.position) => {
                let font = self.last_font.read().clone();
                self.handle_pane_mouse_down(terminal_id, mouse, bounds, &font)
            }
            InputEvent::MouseMove(mv) => {
                let font = self.last_font.read().clone();
                if let Some(drag) = self.selection_drag.clone() {
                    if drag.terminal_id == terminal_id {
                        if let Some(term) = self.manager.terminal(terminal_id) {
                            let clamped = Point::new(
                                mv.position.x.clamp(bounds.min_x(), bounds.max_x() - 1.0),
                                mv.position.y.clamp(bounds.min_y(), bounds.max_y() - 1.0),
                            );
                            if let Some((_, col, abs_line)) =
                                self.point_to_cell(term, clamped, bounds, &font)
                            {
                                self.selections.insert(
                                    terminal_id.to_string(),
                                    TerminalSelection::new(
                                        drag.anchor,
                                        TerminalGridPoint::new(abs_line, col),
                                        drag.mode,
                                    ),
                                );
                                return EventResult::Consumed;
                            }
                        }
                    }
                }
                EventResult::Ignored
            }
            InputEvent::MouseUp(_) if self.selection_drag.is_some() => {
                self.selection_drag = None;
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        };
        if let Some(prev) = prev_active {
            if prev != terminal_id
                && self
                    .manager
                    .terminal(&prev)
                    .is_some_and(|t| t.location == TerminalLocation::Panel)
            {
                self.manager.set_active_terminal(&prev);
            }
        }
        self.is_focused = prev_focused;
        res
    }

    /// Wire the window's [`ExtHostEnvVarManager`] so every local, remote, and custom PTY spawn
    /// inherits extension `EnvironmentVariableCollection` mutations.
    pub fn set_env_var_manager(&mut self, mgr: Option<Arc<ExtHostEnvVarManager>>) {
        *self.ext_env_var_manager.write() = mgr;
    }

    /// Update the active workspace folder URI scope used for scoped environment variable mutations.
    pub fn set_workspace_scope(&mut self, scope: Option<String>) {
        *self.workspace_scope.write() = scope;
    }

    /// Wrap a [`PtySpawner`] with [`EnvMutatingPtySpawner`] backed by this panel's live
    /// `ExtHostEnvVarManager` and workspace scope.
    pub fn wrap_spawner_with_ext_env(
        &self,
        spawner: Arc<dyn PtySpawner>,
        inherit_host_env: bool,
    ) -> Arc<dyn PtySpawner> {
        Arc::new(EnvMutatingPtySpawner::new(
            spawner,
            Arc::clone(&self.ext_env_var_manager),
            Arc::clone(&self.workspace_scope),
            inherit_host_env,
        ))
    }

    /// Install (or clear) the default PTY spawner (e.g. `LocalPtySpawner`), automatically wrapped
    /// with [`EnvMutatingPtySpawner`] so extension environment variable mutations apply live.
    pub fn set_default_pty_spawner(&mut self, spawner: Option<Arc<dyn PtySpawner>>) {
        let wrapped = spawner.map(|s| {
            let inherit_host = s.label().is_none();
            self.wrap_spawner_with_ext_env(s, inherit_host)
        });
        self.manager.set_default_pty_spawner(wrapped);
    }

    pub fn resolve_ext_env_vars(&self, base_env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mgr = self.ext_env_var_manager.read().clone();
        let scope = self.workspace_scope.read().clone();
        let inherit_host = self.manager.pty_spawner_label().is_none();
        apply_ext_env_vars(mgr.as_deref(), scope.as_deref(), base_env, inherit_host)
    }

    /// Create a terminal backed by an extension `Pseudoterminal` (`vscode.window.createTerminal({ pty })`).
    pub fn create_extension_pty_terminal(
        &mut self,
        ext_terminal_id: &str,
        title: &str,
        rows: Option<u16>,
        cols: Option<u16>,
    ) -> (String, ExtensionPseudoterminalHandle) {
        let (default_rows, default_cols) = self.current_grid_size(None);
        let rows = rows.unwrap_or(default_rows).max(1);
        let cols = cols.unwrap_or(default_cols).max(1);
        let handle = ExtensionPseudoterminalHandle::new(ext_terminal_id);
        let id = self
            .manager
            .create_terminal(Some(title), Some("pseudoterminal"), self.default_cwd.clone())
            .id
            .clone();
        if let Some(term) = self.manager.terminal_mut(&id) {
            let _ = term.resize(rows, cols);
            term.attach_pty(handle.backend());
        }
        self.auto_scroll.insert(id.clone(), true);
        self.ext_pty_handles.insert(id.clone(), handle.clone());
        (id, handle)
    }

    pub fn extension_pty_handle(&self, local_id: &str) -> Option<ExtensionPseudoterminalHandle> {
        self.ext_pty_handles.get(local_id).cloned()
    }

    pub fn remove_extension_pty_handle(&mut self, local_id: &str) -> Option<ExtensionPseudoterminalHandle> {
        self.ext_pty_handles.remove(local_id)
    }

    pub fn is_extension_pty_terminal(&self, local_id: &str) -> bool {
        self.ext_pty_handles.contains_key(local_id)
    }

    pub fn set_contributed_profiles(&mut self, profiles: Vec<TerminalProfileContribution>) {
        for p in &profiles {
            let icon = p.icon.as_ref().and_then(|v| {
                v.as_str()
                    .or_else(|| v.get("id").and_then(|i| i.as_str()))
                    .map(str::to_string)
            });
            self.profile_registry
                .upsert_contributed_profile(p.id.clone(), p.title.clone(), icon, None);
        }
        self.contributed_profiles = profiles;
    }

    pub fn contributed_profiles(&self) -> &[TerminalProfileContribution] {
        &self.contributed_profiles
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return CursorShape::Default;
        }
        for (rect, target) in self.click_targets.read().iter().rev() {
            if rect.contains(pos) {
                return match target {
                    TerminalClickTarget::SplitDivider { tab_index, .. } => {
                        match self
                            .manager
                            .tabs()
                            .get(*tab_index)
                            .map(|t| t.split_orientation)
                            .unwrap_or(SplitOrientation::Horizontal)
                        {
                            SplitOrientation::Horizontal => CursorShape::ColResize,
                            SplitOrientation::Vertical => CursorShape::RowResize,
                        }
                    }
                    TerminalClickTarget::FocusPane(_) => {
                        if self.hovered_link.is_some() {
                            CursorShape::Pointer
                        } else {
                            CursorShape::Text
                        }
                    }
                    _ => CursorShape::Pointer,
                };
            }
        }
        if pos.y >= bounds.min_y() + 28.0 {
            CursorShape::Text
        } else {
            CursorShape::Default
        }
    }

    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !self.is_focused || !bounds.is_finite_positive() || !font.is_finite() {
            return None;
        }
        let ui_font = self.last_ui_font.read().clone();
        let layout = self.compute_layout(bounds, &ui_font);
        let term = self.manager.active_terminal()?;
        let active_id = term.id.as_str();
        let pane_rect = layout
            .pane_rects
            .iter()
            .find(|(id, _)| id == active_id)
            .map(|(_, r)| *r)
            .unwrap_or(layout.body_rect);
        let pad_x = 10.0f32;
        let line_h = font.line_height.max(1.0);
        let snap = term.grid_snapshot();
        if term.has_pty() || (term.input_buffer.is_empty() && snapshot_has_vt_formatting(&snap)) {
            let cx = (pane_rect.min_x() + pad_x + snap.cursor_col as f32 * font.char_width)
                .clamp(pane_rect.min_x(), (pane_rect.max_x() - 2.0).max(pane_rect.min_x()));
            let cy = (pane_rect.min_y() + snap.cursor_row as f32 * line_h)
                .clamp(pane_rect.min_y(), (pane_rect.max_y() - line_h).max(pane_rect.min_y()));
            return Some(Rect::from_xywh(cx, cy, font.char_width.max(2.0), line_h));
        }
        let prompt = term.prompt_prefix();
        let prompt_w = font.text_width(&prompt);
        let input_w = font.line_full_width(term.input_before_cursor(), 4);
        let cx = (pane_rect.min_x() + pad_x + prompt_w + input_w)
            .clamp(pane_rect.min_x(), (pane_rect.max_x() - 2.0).max(pane_rect.min_x()));
        let cy = (pane_rect.max_y() - line_h).max(pane_rect.min_y());
        Some(Rect::from_xywh(cx, cy, font.char_width.max(2.0), line_h))
    }

    pub fn with_default_cwd(mut self, cwd: PathBuf) -> Self {
        self.default_cwd = Some(cwd.clone());
        if let Some(term) = self.manager.active_terminal_mut() {
            term.cwd = cwd;
        }
        self
    }

    pub fn with_pty_mode(mut self, enabled: bool) -> Self {
        self.set_pty_mode(enabled);
        self
    }

    /// Enable or disable automatic PTY spawning for newly created and default terminals.
    /// When enabled while only the untouched initial startup placeholder terminal exists,
    /// the placeholder is cleared so the first terminal open spawns a real PTY in the
    /// workspace's `default_cwd` using the configured shell.
    pub fn set_pty_mode(&mut self, enabled: bool) {
        self.pty_mode = enabled;
        if enabled {
            self.clear_untouched_headless_placeholder();
        }
    }

    /// Install (or clear) a `PtySpawner` factory (e.g. `RemotePtySpawner` or a mock factory
    /// returning `HeadlessPtyBackend` in tests). Installing a spawner activates PTY creation.
    pub fn set_pty_spawner(&mut self, spawner: Option<Arc<dyn PtySpawner>>) {
        self.has_custom_spawner = spawner.is_some();
        let wrapped = spawner.map(|s| {
            let inherit_host = s.label().is_none();
            self.wrap_spawner_with_ext_env(s, inherit_host)
        });
        self.manager.set_pty_spawner(wrapped);
        if self.has_custom_spawner {
            self.clear_untouched_headless_placeholder();
        }
    }

    /// Returns `true` when terminal creation should attach a real/factory PTY backend rather
    /// than leaving `pty: None`.
    pub fn should_spawn_pty(&self) -> bool {
        self.pty_mode || self.has_custom_spawner || self.manager.pty_spawner_label().is_some()
    }

    fn is_untouched_headless_placeholder(term: &rustcode_terminal::TerminalInstance) -> bool {
        !term.has_pty()
            && term.lines.is_empty()
            && term.input_buffer.is_empty()
            && !term.exited
    }

    fn clear_untouched_headless_placeholder(&mut self) {
        if self.manager.terminals().len() != 1 {
            return;
        }
        let placeholder_id = self
            .manager
            .terminals()
            .first()
            .filter(|t| Self::is_untouched_headless_placeholder(t))
            .map(|t| t.id.clone());
        if let Some(id) = placeholder_id {
            self.manager.close_terminal(&id);
            self.scroll_offsets.remove(&id);
            self.auto_scroll.remove(&id);
        }
    }

    fn current_grid_size(&self, pane_id: Option<&str>) -> (u16, u16) {
        let font = self.last_font.read().clone();
        if let Some(bounds) = *self.last_layout_bounds.read() {
            let layout = self.compute_layout(bounds, &font);
            let rect = pane_id
                .and_then(|pid| {
                    layout
                        .pane_rects
                        .iter()
                        .find(|(id, _)| id == pid)
                        .map(|(_, r)| *r)
                })
                .unwrap_or(layout.body_rect);
            Self::compute_grid_size(rect, &font)
        } else {
            (
                rustcode_terminal::DEFAULT_TERMINAL_ROWS,
                rustcode_terminal::DEFAULT_TERMINAL_COLS,
            )
        }
    }

    /// Whether a terminal exists (`terminalIsOpen`). The headless placeholder that stands in
    /// until the panel first starts a shell doesn't count.
    pub fn has_open_terminal(&self) -> bool {
        match self.manager.terminals() {
            [] => false,
            [only] => !(self.should_spawn_pty() && Self::is_untouched_headless_placeholder(only)),
            _ => true,
        }
    }

    pub fn has_active_terminal(&self) -> bool {
        self.manager.active_terminal().is_some()
    }

    pub fn ensure_default_terminal(&mut self, cwd: Option<PathBuf>) -> String {
        let resolved_cwd = cwd.or_else(|| self.default_cwd.clone());
        if let Some(active) = self.manager.active_terminal() {
            let id = active.id.clone();
            let needs_pty_upgrade =
                self.should_spawn_pty() && Self::is_untouched_headless_placeholder(active);
            if needs_pty_upgrade {
                let (rows, cols) = self.current_grid_size(Some(&id));
                let default_launch = self.default_shell_launch();
                let needs_env_merge = !self.manager.has_pty_spawner();
                let pre_merged_env = if needs_env_merge {
                    self.manager
                        .terminal(&id)
                        .map(|t| self.resolve_ext_env_vars(&t.env_vars))
                } else {
                    None
                };
                if let Some(term) = self.manager.terminal_mut(&id) {
                    if let Some(dir) = resolved_cwd {
                        term.cwd = dir;
                    }
                    if let (Some(shell), args) = &default_launch {
                        term.shell = shell.clone();
                        term.shell_args = args.clone();
                    }
                    if let Some(merged_env) = pre_merged_env {
                        term.env_vars = merged_env;
                    }
                }
                if let Err(err) = self.manager.spawn_pty_for_terminal(&id, rows, cols) {
                    if let Some(term) = self.manager.terminal_mut(&id) {
                        term.write_output(&format!("[Failed to start PTY: {err}]"));
                    }
                }
            }
            return id;
        }
        let (shell, shell_args) = self.default_shell_launch();
        if self.should_spawn_pty() {
            let id = match self.spawn_pty_shell_inner_with_args(
                Some("sh"),
                shell.as_deref(),
                &shell_args,
                resolved_cwd.clone(),
                false,
            ) {
                Ok(id) => id,
                Err(err) => {
                    let id = self
                        .manager
                        .create_terminal(Some("sh"), shell.as_deref(), resolved_cwd)
                        .id
                        .clone();
                    if let Some(term) = self.manager.terminal_mut(&id) {
                        term.write_output(&format!("[Failed to start PTY: {err}]"));
                    }
                    id
                }
            };
            self.auto_scroll.insert(id.clone(), true);
            return id;
        }
        let id = self
            .manager
            .create_terminal(Some("sh"), shell.as_deref(), resolved_cwd)
            .id
            .clone();
        self.auto_scroll.insert(id.clone(), true);
        id
    }

    /// Shell and arguments a new terminal starts with: the legacy
    /// `terminal.integrated.shell.<os>` setting when it is set, otherwise the default profile
    /// (`terminal.integrated.defaultProfile.<os>`), so `+` opens the shell the profile list
    /// marks "(default)".
    pub fn default_shell_launch(&self) -> (Option<String>, Vec<String>) {
        if let Some(shell) = &self.default_shell {
            return (Some(shell.clone()), Vec::new());
        }
        match self.profile_registry.default_profile() {
            Some(profile) => (Some(profile.path.clone()), profile.args.clone()),
            None => (None, Vec::new()),
        }
    }

    pub fn create_terminal(&mut self, title: Option<&str>, shell: Option<&str>, cwd: Option<PathBuf>) -> String {
        self.create_terminal_with_args(title, shell, &[], cwd)
    }

    pub fn create_terminal_with_args(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        shell_args: &[String],
        cwd: Option<PathBuf>,
    ) -> String {
        let resolved_cwd = cwd.or_else(|| self.default_cwd.clone());
        let (resolved_shell_owned, launch_args) = match shell {
            Some(shell) => (Some(shell.to_string()), shell_args.to_vec()),
            None => {
                let (default_shell, default_args) = self.default_shell_launch();
                let args = if shell_args.is_empty() {
                    default_args
                } else {
                    shell_args.to_vec()
                };
                (default_shell, args)
            }
        };
        let shell_args = launch_args.as_slice();
        let resolved_shell = resolved_shell_owned.as_deref();
        if self.should_spawn_pty() {
            let id = if !shell_args.is_empty()
                && !self.has_custom_spawner
                && self.manager.pty_spawner_label().is_none()
            {
                let (rows, cols) = self.current_grid_size(None);
                let id = self
                    .manager
                    .create_terminal(title.or(Some("sh")), resolved_shell, resolved_cwd.clone())
                    .id
                    .clone();
                let program = rustcode_terminal::resolve_shell_program(resolved_shell.unwrap_or(""));
                let env_vars = self.resolve_ext_env_vars(&BTreeMap::new());
                let si_launch = prepare_shell_integration_launch(
                    &program,
                    shell_args,
                    &env_vars,
                    self.manager.shell_integration_config(),
                );
                let mut config = PtySpawnConfig::new(program)
                    .with_args(si_launch.args)
                    .with_env(si_launch.env)
                    .with_size(rows, cols);
                if let Some(dir) = resolved_cwd {
                    config = config.with_cwd(dir);
                }
                let env_rev = self.current_env_revision();
                if let Some(term) = self.manager.terminal_mut(&id) {
                    term.env_vars = env_vars;
                    term.shell_args = shell_args.to_vec();
                    term.env_revision_at_spawn = env_rev;
                    term.shell_integration_script_path = si_launch.script_path;
                    if let Err(err) = term.spawn_pty_command(config) {
                        term.write_output(&format!("[Failed to start PTY: {err}]"));
                    }
                }
                id
            } else {
                match self.spawn_pty_shell_inner_with_args(
                    title,
                    resolved_shell,
                    shell_args,
                    resolved_cwd.clone(),
                    false,
                ) {
                    Ok(id) => id,
                    Err(err) => {
                        let id = self
                            .manager
                            .create_terminal(title.or(Some("sh")), resolved_shell, resolved_cwd)
                            .id
                            .clone();
                        if let Some(term) = self.manager.terminal_mut(&id) {
                            term.write_output(&format!("[Failed to start PTY: {err}]"));
                        }
                        id
                    }
                }
            };
            self.auto_scroll.insert(id.clone(), true);
            self.is_focused = true;
            self.last_action = Some(TerminalAction::NewTerminal { id: id.clone() });
            return id;
        }
        let id = self
            .manager
            .create_terminal(title.or(Some("sh")), resolved_shell, resolved_cwd)
            .id
            .clone();
        self.stamp_terminal_env_revision(&id);
        self.auto_scroll.insert(id.clone(), true);
        self.is_focused = true;
        self.last_action = Some(TerminalAction::NewTerminal { id: id.clone() });
        id
    }

    pub fn split_active_terminal(&mut self) -> String {
        if self.should_spawn_pty() {
            return match self.split_pty_terminal() {
                Ok(id) => id,
                Err(err) => {
                    let resolved_cwd = self.default_cwd.clone();
                    let resolved_shell = self.default_shell.as_deref();
                    let id = self
                        .manager
                        .split_active_terminal(Some("sh"), resolved_shell, resolved_cwd)
                        .id
                        .clone();
                    if let Some(term) = self.manager.terminal_mut(&id) {
                        term.write_output(&format!("[Failed to start PTY: {err}]"));
                    }
                    self.auto_scroll.insert(id.clone(), true);
                    self.is_focused = true;
                    self.last_action = Some(TerminalAction::SplitTerminal { id: id.clone() });
                    id
                }
            };
        }
        let resolved_cwd = self.default_cwd.clone();
        let resolved_shell = self.default_shell.as_deref();
        let id = self
            .manager
            .split_active_terminal(Some("sh"), resolved_shell, resolved_cwd)
            .id
            .clone();
        if !self.manager.has_pty_spawner() {
            let env_vars = self.resolve_ext_env_vars(&BTreeMap::new());
            if let Some(term) = self.manager.terminal_mut(&id) {
                term.env_vars = env_vars;
            }
        }
        self.auto_scroll.insert(id.clone(), true);
        self.is_focused = true;
        self.last_action = Some(TerminalAction::SplitTerminal { id: id.clone() });
        id
    }

    pub fn kill_active_terminal(&mut self) -> Option<String> {
        let closed = self.manager.close_active_terminal()?;
        self.scroll_offsets.remove(&closed);
        self.auto_scroll.remove(&closed);
        self.last_action = Some(TerminalAction::CloseTerminal { id: closed.clone() });
        Some(closed)
    }

    pub fn compute_grid_size(pane_bounds: Rect, font: &FontMetrics) -> (u16, u16) {
        let pad_x = 10.0;
        let pad_y = 4.0;
        let char_w = if font.char_width.is_finite() && font.char_width > 0.0 {
            font.char_width
        } else {
            8.0
        };
        let line_h = if font.line_height.is_finite() && font.line_height > 0.0 {
            font.line_height
        } else {
            18.0
        };
        let usable_w = (pane_bounds.width() - pad_x * 2.0).max(char_w);
        let usable_h = (pane_bounds.height() - pad_y * 2.0).max(line_h);
        let cols = (usable_w / char_w).floor().clamp(1.0, u16::MAX as f32) as u16;
        let rows = (usable_h / line_h).floor().clamp(1.0, u16::MAX as f32) as u16;
        (rows, cols)
    }

    pub fn spawn_pty_shell(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        self.spawn_pty_shell_inner(title, shell, cwd, true)
    }

    fn spawn_pty_shell_inner(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        cwd: Option<PathBuf>,
        record_action: bool,
    ) -> Result<String, String> {
        self.spawn_pty_shell_inner_with_args(title, shell, &[], cwd, record_action)
    }

    fn spawn_pty_shell_inner_with_args(
        &mut self,
        title: Option<&str>,
        shell: Option<&str>,
        shell_args: &[String],
        cwd: Option<PathBuf>,
        record_action: bool,
    ) -> Result<String, String> {
        let resolved_cwd = cwd.or_else(|| self.default_cwd.clone());
        // No shell given: the default profile, the one the profile list marks "(default)".
        let (default_shell, default_args) = if shell.is_none() {
            self.default_shell_launch()
        } else {
            (None, Vec::new())
        };
        let resolved_shell = shell.or(default_shell.as_deref());
        let shell_args = if shell.is_none() && shell_args.is_empty() {
            default_args.as_slice()
        } else {
            shell_args
        };
        let (rows, cols) = self.current_grid_size(None);
        let env_vars = if self.manager.has_pty_spawner() {
            BTreeMap::new()
        } else {
            self.resolve_ext_env_vars(&BTreeMap::new())
        };
        let id = self
            .manager
            .create_pty_terminal_with_options(
                title.or(Some("sh")),
                resolved_shell,
                shell_args,
                resolved_cwd,
                env_vars,
                rows,
                cols,
            )?
            .id
            .clone();
        self.stamp_terminal_env_revision(&id);
        self.auto_scroll.insert(id.clone(), true);
        if record_action {
            self.is_focused = true;
            self.last_action = Some(TerminalAction::NewTerminal { id: id.clone() });
        }
        Ok(id)
    }

    pub fn split_pty_terminal(&mut self) -> Result<String, String> {
        let resolved_cwd = self.default_cwd.clone();
        let resolved_shell = self.default_shell.as_deref();
        let id = self
            .manager
            .split_active_terminal(Some("sh"), resolved_shell, resolved_cwd)
            .id
            .clone();
        if !self.manager.has_pty_spawner() {
            let env_vars = self.resolve_ext_env_vars(&BTreeMap::new());
            if let Some(term) = self.manager.terminal_mut(&id) {
                term.env_vars = env_vars;
            }
        }
        let font = self.last_font.read().clone();
        let (rows, cols) = if let Some(bounds) = *self.last_layout_bounds.read() {
            let layout = self.compute_layout(bounds, &font);
            let pane_rect = layout
                .pane_rects
                .iter()
                .find(|(pid, _)| pid == &id)
                .map(|(_, r)| *r)
                .unwrap_or(layout.body_rect);
            Self::compute_grid_size(pane_rect, &font)
        } else {
            (
                rustcode_terminal::DEFAULT_TERMINAL_ROWS,
                rustcode_terminal::DEFAULT_TERMINAL_COLS,
            )
        };
        let spawn_res = self.manager.spawn_pty_for_terminal(&id, rows, cols);
        if let Err(err) = spawn_res {
            self.manager.close_terminal(&id);
            return Err(err);
        }
        let cached_bounds = *self.last_layout_bounds.read();
        if let Some(bounds) = cached_bounds {
            self.resize_to_bounds(bounds);
        }
        self.stamp_terminal_env_revision(&id);
        self.auto_scroll.insert(id.clone(), true);
        self.is_focused = true;
        self.last_action = Some(TerminalAction::SplitTerminal { id: id.clone() });
        Ok(id)
    }

    pub fn poll_all_ptys(&mut self) -> Vec<String> {
        let updated = self.manager.poll_all_ptys();
        for id in &updated {
            if self.auto_scroll.get(id).copied().unwrap_or(true) {
                if let Some(term) = self.manager.terminal_mut(id) {
                    term.grid_mut().scroll_to_bottom();
                }
            }
        }
        updated
    }

    pub fn resize_to_bounds(&mut self, bounds: Rect) -> usize {
        if !bounds.is_finite_positive() {
            return 0;
        }
        let font = self.last_font.read().clone();
        if !font.is_finite() {
            return 0;
        }
        let layout = self.compute_layout(bounds, &font);
        *self.last_layout_bounds.write() = Some(bounds);
        *self.last_body_height.write() = layout.body_rect.height();

        let mut pane_sizes: HashMap<String, (u16, u16)> = HashMap::new();
        for (term_id, pane_rect) in &layout.pane_rects {
            pane_sizes.insert(term_id.clone(), Self::compute_grid_size(*pane_rect, &font));
        }
        let fallback_size = Self::compute_grid_size(layout.body_rect, &font);

        let term_ids: Vec<String> = self
            .manager
            .terminals()
            .iter()
            .map(|t| t.id.clone())
            .collect();
        let mut resized_count = 0;
        for term_id in term_ids {
            let (rows, cols) = pane_sizes.get(&term_id).copied().unwrap_or(fallback_size);
            if let Some(term) = self.manager.terminal_mut(&term_id) {
                if term.rows != rows || term.cols != cols {
                    let _ = term.resize(rows, cols);
                    resized_count += 1;
                }
            }
        }
        resized_count
    }

    pub fn new_terminal(&mut self) -> String {
        self.create_terminal(Some("sh"), None, None)
    }

    pub fn close_terminal(&mut self) -> Option<String> {
        self.kill_active_terminal()
    }

    pub fn switch_tab(&mut self, tab_index: usize) -> bool {
        if self.manager.set_active_tab(tab_index) {
            self.is_focused = true;
            self.last_action = Some(TerminalAction::SelectTab { tab_index });
            true
        } else {
            false
        }
    }

    pub fn split_terminal(&mut self) -> String {
        self.split_active_terminal()
    }

    pub fn clear_active(&mut self) -> bool {
        let Some(term) = self.manager.active_terminal_mut() else {
            return false;
        };
        let id = term.id.clone();
        term.clear();
        self.scroll_offsets.insert(id.clone(), 0.0);
        self.auto_scroll.insert(id.clone(), true);
        self.last_action = Some(TerminalAction::ClearTerminal { id });
        true
    }

    pub fn send_text_to_terminal(
        &mut self,
        id: &str,
        text: &str,
        add_new_line: bool,
    ) -> Result<(), String> {
        let Some(term) = self.manager.terminal_mut(id) else {
            return Err(format!("Terminal '{}' not found", id));
        };
        if term.has_pty() {
            if add_new_line {
                let trimmed = text.trim_end_matches(['\r', '\n']);
                term.send_pty_str(&format!("{}\r", trimmed))?;
            } else {
                term.send_pty_str(text)?;
            }
            let _ = term.poll_pty();
        } else {
            term.insert_str(text);
            if add_new_line {
                term.submit_input();
            }
        }
        self.auto_scroll.insert(id.to_string(), true);
        Ok(())
    }

    pub fn handle_terminal_action(&mut self, action: &TerminalAction) -> bool {
        match action {
            TerminalAction::NewTerminal { .. } => {
                self.new_terminal();
                true
            }
            TerminalAction::SplitTerminal { .. } => {
                self.split_terminal();
                true
            }
            TerminalAction::CloseTerminal { id } => {
                if id.is_empty() {
                    self.close_terminal().is_some()
                } else if self.manager.close_terminal(id) {
                    self.scroll_offsets.remove(id);
                    self.auto_scroll.remove(id);
                    self.last_action = Some(TerminalAction::CloseTerminal { id: id.clone() });
                    true
                } else {
                    false
                }
            }
            TerminalAction::SelectTab { tab_index } => self.switch_tab(*tab_index),
            TerminalAction::FocusPane { id } => {
                if self.manager.set_active_terminal(id) {
                    self.is_focused = true;
                    self.last_action = Some(TerminalAction::FocusPane { id: id.clone() });
                    true
                } else {
                    false
                }
            }
            TerminalAction::ClearTerminal { id } => {
                if id.is_empty() {
                    self.clear_active()
                } else if let Some(term) = self.manager.terminal_mut(id) {
                    term.clear();
                    self.scroll_offsets.insert(id.clone(), 0.0);
                    self.auto_scroll.insert(id.clone(), true);
                    self.last_action = Some(TerminalAction::ClearTerminal { id: id.clone() });
                    true
                } else {
                    false
                }
            }
            TerminalAction::CommandExecuted {
                terminal_id,
                command,
                ..
            } => self.send_text_to_terminal(terminal_id, command, true).is_ok(),
        }
    }

    /// Close terminal tab `idx` with all its panes and forget their per-terminal state.
    pub fn close_tab_and_cleanup(&mut self, idx: usize) -> bool {
        let (pane_ids, closed_id) = self
            .manager
            .tabs()
            .get(idx)
            .map(|t| (t.pane_ids.clone(), t.active_pane_id().map(|s| s.to_string())))
            .unwrap_or_default();
        if !self.manager.close_tab(idx) {
            return false;
        }
        for pid in &pane_ids {
            self.cleanup_closed_terminal_state(pid);
        }
        if let Some(id) = closed_id {
            self.last_action = Some(TerminalAction::CloseTerminal { id });
        }
        true
    }

    /// Icon and name of a terminal tab as the panel toolbar shows it, e.g. `$(terminal) bash`.
    fn toolbar_terminal_label(&self, tab: &rustcode_terminal::TerminalTab) -> String {
        let term = tab.active_pane_id().and_then(|pid| self.manager.terminal(pid));
        let icon = icon_codicon_label(term.and_then(|t| t.icon.as_deref()));
        let title = term.map(|t| t.display_title()).unwrap_or("sh");
        if tab.pane_ids.len() > 1 {
            format!("{icon} {title} [{}]", tab.pane_ids.len())
        } else {
            format!("{icon} {title}")
        }
    }

    fn tab_label(&self, tab_idx: usize, tab: &rustcode_terminal::TerminalTab) -> String {
        let base_title = tab
            .active_pane_id()
            .and_then(|pid| self.manager.terminal(pid))
            .map(|t| t.display_title())
            .unwrap_or("sh");
        if tab.pane_ids.len() > 1 {
            format!("{}: {} [{}]", tab_idx + 1, base_title, tab.pane_ids.len())
        } else {
            format!("{}: {}", tab_idx + 1, base_title)
        }
    }

    fn compute_layout(&self, bounds: Rect, font: &FontMetrics) -> TerminalPanelLayout {
        // In the panel the toolbar sits in the panel's title bar above `bounds` and the
        // terminal keeps all of its height; elsewhere it takes a row of its own.
        let (header_rect, body_rect) = match self.title_bar_slot() {
            Some(slot) => {
                let h = slot.height.max(0.0);
                let min_x = slot.min_x.clamp(bounds.min_x(), bounds.max_x());
                let max_x = slot.max_x.clamp(min_x, bounds.max_x());
                (
                    Rect::from_xywh(min_x, bounds.min_y() - h, max_x - min_x, h),
                    bounds,
                )
            }
            None => {
                let header_h = 26.0f32.min(bounds.height().max(0.0));
                (
                    Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h),
                    Rect::from_xywh(
                        bounds.min_x(),
                        bounds.min_y() + header_h,
                        bounds.width(),
                        (bounds.height() - header_h).max(0.0),
                    ),
                )
            }
        };
        let header_h = header_rect.height();

        // VS Code's terminal title actions, right to left: `...`, Kill (trash), Split, the
        // launch-profile chevron and New (+), sized like its view title actions.
        let btn_w = 22.0;
        let profile_w = 16.0;
        let gap = 4.0;
        let pad_r = 4.0;
        let min_x = header_rect.min_x();

        let more_x = header_rect.max_x() - pad_r - btn_w;
        let kill_x = more_x - gap - btn_w;
        let split_x = kill_x - gap - btn_w;
        let profile_x = split_x - gap - profile_w;
        let new_x = profile_x - 1.0 - btn_w;

        let btn_h = (header_h - 4.0).max(0.0);
        let btn_y = header_rect.min_y() + 2.0;
        // A button that does not fit is left out rather than drawn over its neighbours.
        let button = |x: f32, w: f32| {
            if x >= min_x {
                Rect::from_xywh(x, btn_y, w, btn_h)
            } else {
                Rect::zero()
            }
        };

        let new_btn_rect = button(new_x, btn_w);
        let profile_btn_rect = button(profile_x, profile_w);
        let split_btn_rect = button(split_x, btn_w);
        let kill_btn_rect = button(kill_x, btn_w);
        let more_btn_rect = button(more_x, btn_w);

        // Terminals are listed once, like VS Code: in the tabs list on the right when it shows,
        // otherwise as the active terminal's icon and name just left of `+` (no close button;
        // the trash action kills it).
        let tabs_max_x = (new_x - 4.0).max(min_x);
        let mut tab_rects = Vec::new();
        if !self.tabs_sidebar_rendered(body_rect) {
            if let Some((idx, tab)) = self
                .manager
                .active_tab_index()
                .and_then(|idx| self.manager.tabs().get(idx).map(|t| (idx, t)))
            {
                let label = self.toolbar_terminal_label(tab);
                let room = (tabs_max_x - min_x - 2.0).max(0.0);
                let tab_w = (measure_label_width(&label, font, font.font_size * 0.85) + 12.0)
                    .min(room);
                if tab_w > 0.0 {
                    let tab_rect =
                        Rect::from_xywh(tabs_max_x - tab_w, header_rect.min_y(), tab_w, header_h);
                    tab_rects.push((idx, tab_rect, Rect::zero()));
                }
            }
        }

        // Right-side Terminal Tabs sidebar (VS Code `hideCondition` default: hidden when single terminal).
        let (pane_area_rect, sidebar_rect) = if self.tabs_sidebar_rendered(body_rect) {
                let sw = self
                    .tabs_sidebar
                    .width
                    .clamp(110.0, (body_rect.width() * 0.35).max(110.0));
                let pw = (body_rect.width() - sw).max(0.0);
                (
                    Rect::from_xywh(body_rect.min_x(), body_rect.min_y(), pw, body_rect.height()),
                    Some(Rect::from_xywh(
                        body_rect.min_x() + pw,
                        body_rect.min_y(),
                        sw,
                        body_rect.height(),
                    )),
                )
            } else {
                (body_rect, None)
            };

        let mut pane_rects = Vec::new();
        let mut divider_rects = Vec::new();
        if let (Some(tab_idx), Some(tab)) =
            (self.manager.active_tab_index(), self.manager.active_tab())
        {
            let active_panes = self.manager.active_tab_terminals();
            if !active_panes.is_empty()
                && pane_area_rect.width() > 0.0
                && pane_area_rect.height() > 0.0
            {
                let ratios = tab.normalized_ratios();
                let grab_px = 6.0;
                match tab.split_orientation {
                    SplitOrientation::Horizontal => {
                        let mut cursor_x = pane_area_rect.min_x();
                        for (idx, term) in active_panes.iter().enumerate() {
                            let ratio = ratios.get(idx).copied().unwrap_or(1.0 / active_panes.len() as f32);
                            let pw = if idx + 1 == active_panes.len() {
                                (pane_area_rect.max_x() - cursor_x).max(0.0)
                            } else {
                                (pane_area_rect.width() * ratio).max(0.0)
                            };
                            pane_rects.push((
                                term.id.clone(),
                                Rect::from_xywh(cursor_x, pane_area_rect.min_y(), pw, pane_area_rect.height()),
                            ));
                            cursor_x += pw;
                            if idx + 1 < active_panes.len() {
                                divider_rects.push((
                                    tab_idx,
                                    idx,
                                    Rect::from_xywh(
                                        (cursor_x - grab_px * 0.5).max(pane_area_rect.min_x()),
                                        pane_area_rect.min_y(),
                                        grab_px,
                                        pane_area_rect.height(),
                                    ),
                                    SplitOrientation::Horizontal,
                                ));
                            }
                        }
                    }
                    SplitOrientation::Vertical => {
                        let mut cursor_y = pane_area_rect.min_y();
                        for (idx, term) in active_panes.iter().enumerate() {
                            let ratio = ratios.get(idx).copied().unwrap_or(1.0 / active_panes.len() as f32);
                            let ph = if idx + 1 == active_panes.len() {
                                (pane_area_rect.max_y() - cursor_y).max(0.0)
                            } else {
                                (pane_area_rect.height() * ratio).max(0.0)
                            };
                            pane_rects.push((
                                term.id.clone(),
                                Rect::from_xywh(pane_area_rect.min_x(), cursor_y, pane_area_rect.width(), ph),
                            ));
                            cursor_y += ph;
                            if idx + 1 < active_panes.len() {
                                divider_rects.push((
                                    tab_idx,
                                    idx,
                                    Rect::from_xywh(
                                        pane_area_rect.min_x(),
                                        (cursor_y - grab_px * 0.5).max(pane_area_rect.min_y()),
                                        pane_area_rect.width(),
                                        grab_px,
                                    ),
                                    SplitOrientation::Vertical,
                                ));
                            }
                        }
                    }
                }
            }
        }

        TerminalPanelLayout {
            header_rect,
            body_rect,
            pane_area_rect,
            sidebar_rect,
            tab_rects,
            new_btn_rect,
            profile_btn_rect,
            split_btn_rect,
            kill_btn_rect,
            more_btn_rect,
            pane_rects,
            divider_rects,
        }
    }

    fn build_click_targets(&self, layout: &TerminalPanelLayout) -> Vec<(Rect, TerminalClickTarget)> {
        let mut targets = Vec::new();
        for (idx, tab_rect, close_rect) in &layout.tab_rects {
            targets.push((*tab_rect, TerminalClickTarget::SelectTab(*idx)));
            targets.push((*close_rect, TerminalClickTarget::CloseTab(*idx)));
        }
        targets.push((layout.new_btn_rect, TerminalClickTarget::NewButton));
        targets.push((layout.profile_btn_rect, TerminalClickTarget::ProfileDropdownButton));
        targets.push((layout.split_btn_rect, TerminalClickTarget::SplitButton));
        targets.push((layout.kill_btn_rect, TerminalClickTarget::KillButton));
        targets.push((layout.more_btn_rect, TerminalClickTarget::MoreActionsButton));
        for (id, pane_rect) in &layout.pane_rects {
            targets.push((*pane_rect, TerminalClickTarget::FocusPane(id.clone())));
        }
        for &(tab_index, divider_index, div_rect, _) in &layout.divider_rects {
            targets.push((
                div_rect,
                TerminalClickTarget::SplitDivider {
                    tab_index,
                    divider_index,
                },
            ));
        }
        targets
    }

    fn compute_max_scroll_lines(&self, term_id: &str, body_h: f32, line_h: f32) -> f32 {
        let Some(term) = self.manager.terminal(term_id) else {
            return 0.0;
        };
        let total_lines = term.lines.len() + if term.exited { 0 } else { 1 };
        let visible_rows = ((body_h - 8.0).max(line_h) / line_h.max(1.0)).floor().max(1.0);
        (total_lines as f32 - visible_rows).max(0.0)
    }

    pub fn accessibility_node(&self, bounds: Rect, panel_focused: bool) -> AccessibleNode {
        if !bounds.is_finite_positive() {
            return AccessibleNode::new(
                "workbench.panel.terminal",
                AccessibleRole::Panel,
                "Terminal",
                Rect::zero(),
            );
        }
        let font = self.last_font.read().clone();
        let layout = self.compute_layout(bounds, &font);

        let mut root = AccessibleNode::new(
            "workbench.panel.terminal",
            AccessibleRole::Panel,
            "Terminal",
            bounds,
        );

        let mut tab_list = AccessibleNode::new(
            "workbench.panel.terminal.tabs",
            AccessibleRole::TabList,
            "Terminal Tabs",
            layout.header_rect,
        );
        let active_tab_idx = self.manager.active_tab_index();
        for (idx, tab_rect, _) in &layout.tab_rects {
            if let Some(tab) = self.manager.tabs().get(*idx) {
                tab_list.add_child(
                    AccessibleNode::new(
                        format!("terminal.tab.{}", idx),
                        AccessibleRole::Tab,
                        self.tab_label(*idx, tab),
                        *tab_rect,
                    )
                    .with_selected(active_tab_idx == Some(*idx)),
                );
            }
        }
        root.add_child(tab_list);

        root.add_child(
            AccessibleNode::new(
                "terminal.action.new",
                AccessibleRole::Button,
                "New Terminal",
                layout.new_btn_rect,
            )
            .with_action("press"),
        );
        root.add_child(
            AccessibleNode::new(
                "terminal.action.split",
                AccessibleRole::Button,
                "Split Terminal",
                layout.split_btn_rect,
            )
            .with_action("press"),
        );
        root.add_child(
            AccessibleNode::new(
                "terminal.action.kill",
                AccessibleRole::Button,
                "Kill Terminal",
                layout.kill_btn_rect,
            )
            .with_action("press"),
        );
        root.add_child(
            AccessibleNode::new(
                "terminal.action.more",
                AccessibleRole::Button,
                "Views and More Actions...",
                layout.more_btn_rect,
            )
            .with_action("press"),
        );

        let active_id = self.manager.active_terminal().map(|t| t.id.as_str());
        for (term_id, pane_rect) in &layout.pane_rects {
            if let Some(term) = self.manager.terminal(term_id) {
                let is_active_pane = active_id == Some(term.id.as_str());
                root.add_child(
                    AccessibleNode::new(
                        format!("terminal.pane.{}", term.id),
                        AccessibleRole::TextInput,
                        term.title.clone(),
                        *pane_rect,
                    )
                    .with_value(term.input_buffer.clone())
                    .with_description(term.cwd.display().to_string())
                    .with_focused(panel_focused && self.is_focused && is_active_pane)
                    .with_action("input"),
                );
            }
        }

        root
    }
}

fn rgba_from_u8(c: [u8; 4]) -> Rgba {
    Rgba::new(
        c[0] as f32 / 255.0,
        c[1] as f32 / 255.0,
        c[2] as f32 / 255.0,
        c[3] as f32 / 255.0,
    )
}

/// Standard 16 ANSI RGB entries emitted by `rustcode_terminal::grid` for `NamedColor`.
const DEFAULT_TERMINAL_FG_RGBA: [u8; 4] = [212, 212, 212, 255];
const DEFAULT_TERMINAL_BG_RGBA: [u8; 4] = [30, 30, 30, 255];
const DEFAULT_ANSI_RGB: [[u8; 3]; 16] = [
    [0, 0, 0],       // 0: Black
    [205, 49, 49],   // 1: Red
    [13, 188, 121],  // 2: Green
    [229, 229, 16],  // 3: Yellow
    [36, 114, 200],  // 4: Blue
    [188, 63, 188],  // 5: Magenta
    [17, 168, 205],  // 6: Cyan
    [229, 229, 229], // 7: White
    [102, 102, 102], // 8: BrightBlack
    [241, 76, 76],   // 9: BrightRed
    [35, 209, 139],  // 10: BrightGreen
    [245, 245, 67],  // 11: BrightYellow
    [59, 142, 234],  // 12: BrightBlue
    [214, 112, 214], // 13: BrightMagenta
    [41, 184, 219],  // 14: BrightCyan
    [255, 255, 255], // 15: BrightWhite
];

/// Map a terminal grid cell's RGBA8 color onto the active theme's `terminal.foreground`,
/// `terminal.background`, or 16 `terminal.ansi*` palette entries; pass truecolor/256-color through.
pub fn resolve_terminal_theme_color(
    c: [u8; 4],
    is_bg: bool,
    theme: &WorkbenchThemeStyles,
) -> Rgba {
    if is_bg && c == DEFAULT_TERMINAL_BG_RGBA {
        return theme.terminal.background;
    }
    if !is_bg && c == DEFAULT_TERMINAL_FG_RGBA {
        return theme.terminal.foreground;
    }
    if c[3] == 255 {
        let rgb = [c[0], c[1], c[2]];
        if let Some(idx) = DEFAULT_ANSI_RGB.iter().position(|entry| *entry == rgb) {
            return theme.terminal.ansi_palette()[idx];
        }
    }
    rgba_from_u8(c)
}

fn snapshot_has_vt_formatting(snapshot: &TerminalGridSnapshot) -> bool {
    if snapshot.alt_screen || snapshot.display_offset > 0 {
        return true;
    }
    snapshot.cells.iter().any(|row| {
        row.iter().any(|cell| {
            cell.fg != [212, 212, 212, 255]
                || cell.bg != [30, 30, 30, 255]
                || cell.bold
                || cell.italic
                || cell.underline
        })
    })
}

fn render_grid_snapshot(
    snapshot: &TerminalGridSnapshot,
    pane_rect: Rect,
    show_cursor: bool,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) {
    let pad_x = 10.0;
    let pad_y = 4.0;
    let line_h = font.line_height.max(1.0);
    let char_w = font.char_width.max(1.0);
    let start_x = pane_rect.min_x() + pad_x;
    let start_y = pane_rect.min_y() + pad_y;
    let default_bg = [30, 30, 30, 255];

    for (row_idx, row_cells) in snapshot.cells.iter().enumerate() {
        let y = start_y + row_idx as f32 * line_h;
        if y > pane_rect.max_y() {
            break;
        }
        let mut col = 0usize;
        while col < row_cells.len() {
            let first = &row_cells[col];
            let style = (first.fg, first.bg, first.bold, first.italic, first.underline);
            let start_col = col;
            let mut text = String::new();
            while col < row_cells.len() {
                let c = &row_cells[col];
                if (c.fg, c.bg, c.bold, c.italic, c.underline) != style {
                    break;
                }
                text.push(c.ch);
                col += 1;
            }
            let run_len = col - start_col;
            let run_x = start_x + start_col as f32 * char_w;
            let run_w = run_len as f32 * char_w;

            if style.1 != default_bg {
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(run_x, y, run_w, line_h))
                        .with_background(resolve_terminal_theme_color(style.1, true, theme)),
                );
            }

            let emit_text = if style.4 {
                text
            } else {
                text.trim_end_matches(' ').to_string()
            };
            if !emit_text.is_empty() {
                let text_w = font.text_width(&emit_text).max(char_w);
                scene.push_finite_text(
                    GlyphRun::new(
                        emit_text,
                        Point::new(run_x, y),
                        Rect::from_xywh(run_x, y, text_w, line_h),
                        resolve_terminal_theme_color(style.0, false, theme),
                        font.font_size,
                    )
                    .with_font_metrics(font)
                    .with_style(style.2, style.3, style.4),
                );
            }
        }
    }

    if show_cursor && snapshot.cursor_visible {
        let cx = start_x + snapshot.cursor_col as f32 * char_w;
        let cy = start_y + snapshot.cursor_row as f32 * line_h;
        if cy < pane_rect.max_y() {
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(cx, cy, char_w.max(2.0), line_h))
                    .with_background(theme.terminal.cursor_foreground),
            );
        }
    }
}

fn key_event_to_char(key: &KeyEvent) -> Option<char> {
    if key.modifiers.ctrl || key.modifiers.alt || key.modifiers.meta {
        return None;
    }
    if let Some(ref text) = key.text {
        let mut chars = text.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            if !ch.is_control() {
                return Some(ch);
            }
        }
    }
    match key.key {
        KeyCode::Char(c) => Some(if key.modifiers.shift {
            c.to_ascii_uppercase()
        } else {
            c
        }),
        KeyCode::Space => Some(' '),
        _ => None,
    }
}

fn key_code_to_terminal_key(code: &KeyCode) -> TerminalKey {
    match code {
        KeyCode::Char(c) => TerminalKey::Char(*c),
        KeyCode::Enter => TerminalKey::Enter,
        KeyCode::Escape => TerminalKey::Escape,
        KeyCode::Backspace => TerminalKey::Backspace,
        KeyCode::Tab => TerminalKey::Tab,
        KeyCode::Space => TerminalKey::Space,
        KeyCode::Delete => TerminalKey::Delete,
        KeyCode::ArrowUp => TerminalKey::ArrowUp,
        KeyCode::ArrowDown => TerminalKey::ArrowDown,
        KeyCode::ArrowLeft => TerminalKey::ArrowLeft,
        KeyCode::ArrowRight => TerminalKey::ArrowRight,
        KeyCode::Home => TerminalKey::Home,
        KeyCode::End => TerminalKey::End,
        KeyCode::PageUp => TerminalKey::PageUp,
        KeyCode::PageDown => TerminalKey::PageDown,
        KeyCode::F1 => TerminalKey::F1,
        KeyCode::F2 => TerminalKey::F2,
        KeyCode::F3 => TerminalKey::F3,
        KeyCode::F4 => TerminalKey::F4,
        KeyCode::F5 => TerminalKey::F5,
        KeyCode::F6 => TerminalKey::F6,
        KeyCode::F7 => TerminalKey::F7,
        KeyCode::F8 => TerminalKey::F8,
        KeyCode::F9 => TerminalKey::F9,
        KeyCode::F10 => TerminalKey::F10,
        KeyCode::F11 => TerminalKey::F11,
        KeyCode::F12 => TerminalKey::F12,
    }
}

fn modifiers_to_terminal(m: rustcode_platform::keybindings::Modifiers) -> TerminalKeyModifiers {
    TerminalKeyModifiers {
        shift: m.shift,
        alt: m.alt,
        ctrl: m.ctrl,
        meta: m.meta,
    }
}

fn mouse_button_to_terminal(btn: MouseButton) -> TerminalMouseButton {
    match btn {
        MouseButton::Left => TerminalMouseButton::Left,
        MouseButton::Middle => TerminalMouseButton::Middle,
        MouseButton::Right => TerminalMouseButton::Right,
    }
}

fn normalize_file_uri_to_path(uri: &str) -> Option<String> {
    let bytes = uri.as_bytes();
    if bytes.len() < 7 || !bytes[..7].eq_ignore_ascii_case(b"file://") {
        return None;
    }
    let rest = &uri[7..];
    let after_host = if rest.len() >= 10
        && rest.as_bytes()[..9].eq_ignore_ascii_case(b"localhost")
        && rest.as_bytes()[9] == b'/'
    {
        &rest[9..]
    } else {
        rest
    };
    let decoded = percent_decode_uri_path(after_host);
    let db = decoded.as_bytes();
    // Strip leading `/` before a Windows drive prefix (`file:///C:/foo` -> `C:/foo`).
    if db.len() >= 3
        && db[0] == b'/'
        && db[1].is_ascii_alphabetic()
        && db[2] == b':'
        && (db.len() == 3 || db[3] == b'/' || db[3] == b'\\')
    {
        Some(decoded[1..].to_string())
    } else {
        Some(decoded)
    }
}

fn percent_decode_uri_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn extract_pty_typed_input(row_prefix: &str) -> &str {
    for sep in ["$ ", "# ", "> ", "% "] {
        if let Some(pos) = row_prefix.rfind(sep) {
            return &row_prefix[pos + sep.len()..];
        }
    }
    row_prefix.trim_start()
}

impl TerminalPanelView {
    #[allow(clippy::too_many_arguments)]
    fn render_single_pane(
        &self,
        term: &rustcode_terminal::TerminalInstance,
        pane_rect: Rect,
        is_active_pane: bool,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
        overlay_targets: &mut Vec<(Rect, TerminalClickTarget)>,
        decoration_hits: &mut Vec<(Rect, CommandDecorationHit)>,
    ) {
        let line_h = font.line_height.max(1.0);
        let char_w = font.char_width.max(1.0);
        let pad_x = 10.0;
        let pad_y = 4.0;
        let term_id = term.id.as_str();

        let use_vt_grid = if term.has_pty() {
            true
        } else if term.input_buffer.is_empty() {
            let snap = term.grid_snapshot();
            snapshot_has_vt_formatting(&snap)
        } else {
            false
        };

        // `(top line, visible rows, columns, total lines)`; the total sizes the scrollbar.
        let (viewport_top_abs, visible_rows, pane_cols, total_rows) = if use_vt_grid {
            let snapshot = term.grid_snapshot();
            let top_abs = snapshot.abs_line_for_viewport_row(0);
            let total_abs = snapshot.history_size + snapshot.rows as usize;
            let vis_rows = snapshot.rows as usize;
            let cols = snapshot.cols as usize;

            if let Some(sel) = self.selections.get(term_id) {
                render_overlays::render_selection_overlay(
                    sel,
                    pane_rect,
                    pad_x,
                    pad_y,
                    char_w,
                    line_h,
                    top_abs,
                    vis_rows,
                    cols,
                    is_active_pane && self.is_focused,
                    theme,
                    scene,
                );
            }
            if is_active_pane && self.find.open {
                render_overlays::render_find_highlights(
                    &self.find,
                    pane_rect,
                    pad_x,
                    pad_y,
                    char_w,
                    line_h,
                    top_abs,
                    vis_rows,
                    theme,
                    scene,
                );
            }

            render_grid_snapshot(
                &snapshot,
                pane_rect,
                is_active_pane && self.is_focused && self.cursor_blink_visible && !term.exited,
                theme,
                font,
                scene,
            );
            (top_abs, vis_rows, cols, total_abs)
        } else {
            let total_lines = term.lines.len() + if term.exited { 0 } else { 1 };
            let visible_rows = ((pane_rect.height() - pad_y * 2.0).max(line_h) / line_h)
                .ceil()
                .max(1.0) as usize;
            let max_scroll = self.compute_max_scroll_lines(term_id, pane_rect.height(), line_h);
            let auto = self.auto_scroll.get(term_id).copied().unwrap_or(true);
            let scroll_top = if auto {
                max_scroll
            } else {
                self.scroll_offsets
                    .get(term_id)
                    .copied()
                    .unwrap_or(max_scroll)
                    .clamp(0.0, max_scroll)
            };
            let start_row = (scroll_top.floor().max(0.0) as usize).min(total_lines);
            let end_row = (start_row + visible_rows + 1).min(total_lines);
            let est_cols = ((pane_rect.width() - pad_x * 2.0).max(char_w) / char_w).floor() as usize;

            if let Some(sel) = self.selections.get(term_id) {
                render_overlays::render_selection_overlay(
                    sel,
                    pane_rect,
                    pad_x,
                    pad_y,
                    char_w,
                    line_h,
                    start_row,
                    visible_rows + 1,
                    est_cols.max(1),
                    is_active_pane && self.is_focused,
                    theme,
                    scene,
                );
            }
            if is_active_pane && self.find.open {
                render_overlays::render_find_highlights(
                    &self.find,
                    pane_rect,
                    pad_x,
                    pad_y,
                    char_w,
                    line_h,
                    start_row,
                    visible_rows + 1,
                    theme,
                    scene,
                );
            }

            for row in start_row..end_row {
                let visual_idx = row - start_row;
                let y = pane_rect.min_y() + pad_y + visual_idx as f32 * line_h;
                if y > pane_rect.max_y() {
                    break;
                }
                if row < term.lines.len() {
                    let line_text = &term.lines[row];
                    let color = if line_text.contains("timed out") || line_text.starts_with("cd: ") {
                        theme.terminal.ansi_bright_red
                    } else {
                        theme.terminal.foreground
                    };
                    scene.push_finite_text(
                        GlyphRun::new(
                            line_text.clone(),
                            Point::new(pane_rect.min_x() + pad_x, y),
                            Rect::from_xywh(
                                pane_rect.min_x() + pad_x,
                                y,
                                (pane_rect.width() - pad_x * 2.0).max(0.0),
                                line_h,
                            ),
                            color,
                            font.font_size,
                        )
                        .with_font_metrics(font),
                    );
                } else if !term.exited {
                    let prompt = term.prompt_prefix();
                    let prompt_w = font.text_width(&prompt);
                    scene.push_finite_text(
                        GlyphRun::new(
                            prompt.clone(),
                            Point::new(pane_rect.min_x() + pad_x, y),
                            Rect::from_xywh(pane_rect.min_x() + pad_x, y, prompt_w, line_h),
                            theme.editor_info_foreground,
                            font.font_size,
                        )
                        .with_font_metrics(font),
                    );
                    if !term.input_buffer.is_empty() {
                        let input_w = font.line_full_width(&term.input_buffer, 4);
                        scene.push_finite_text(
                            GlyphRun::new(
                                term.input_buffer.clone(),
                                Point::new(pane_rect.min_x() + pad_x + prompt_w, y),
                                Rect::from_xywh(
                                    pane_rect.min_x() + pad_x + prompt_w,
                                    y,
                                    input_w,
                                    line_h,
                                ),
                                theme.chrome.terminal_fg,
                                font.font_size,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    if is_active_pane && self.is_focused && self.cursor_blink_visible {
                        let cursor_x = pane_rect.min_x()
                            + pad_x
                            + prompt_w
                            + font.line_full_width(term.input_before_cursor(), 4);
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(cursor_x, y, 2.0, line_h))
                                .with_background(theme.chrome.terminal_cursor),
                        );
                    }
                }
            }
            (start_row, visible_rows + 1, est_cols, total_lines)
        };
        // Overlay scrollbar over the pane's right edge, shown on hover or scroll and faded
        // after, like the other lists (VS Code's terminal scrollbar).
        theme.push_scrollbar(
            scene,
            pane_rect,
            total_rows as f32 * line_h + pad_y * 2.0,
            viewport_top_abs as f32 * line_h,
        );
        let _ = pane_cols;

        // Hovered hyperlink underline
        if let Some(ref hl) = self.hovered_link {
            if hl.terminal_id == term_id {
                render_overlays::render_hovered_link_underline(
                    hl, pane_rect, pad_x, pad_y, char_w, line_h, theme, scene,
                );
            }
        }

        // OSC 633 command decorations (pass/fail/running/neutral gutter dots + quick-fix indicator)
        let si = term.shell_integration();
        if si.active {
            let decs = si.all_decorations();
            let mut pane_hits = Vec::new();
            render_overlays::render_command_decorations(
                term_id,
                pane_rect,
                pad_y,
                line_h,
                viewport_top_abs,
                visible_rows,
                &decs,
                theme,
                font,
                scene,
                overlay_targets,
                &mut pane_hits,
            );
            for h in pane_hits {
                let hy = pane_rect.min_y() + pad_y + h.viewport_row as f32 * line_h;
                decoration_hits.push((Rect::from_xywh(pane_rect.min_x(), hy, 12.0, line_h), h));
            }

            // Terminal sticky scroll pinned header
            if self.sticky_scroll_enabled && !term.grid().is_alt_screen() && viewport_top_abs > 0 {
                let all_lines = term.all_text_lines();
                if let Some(sticky) = si.sticky_command_for_viewport(
                    viewport_top_abs,
                    &all_lines,
                    self.sticky_scroll_max_lines,
                ) {
                    render_overlays::render_sticky_scroll_header(
                        term_id,
                        &sticky,
                        pane_rect,
                        pad_x,
                        line_h,
                        theme,
                        font,
                        scene,
                        overlay_targets,
                    );
                }
            }
        }
    }

    /// Render the terminal panel using `ui_font` for header tabs/buttons and `terminal_font`
    /// (`terminal.integrated.*`) for terminal session grids and prompt lines.
    pub fn render_with_fonts(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        ui_font: &FontMetrics,
        terminal_font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !ui_font.is_finite() || !terminal_font.is_finite() {
            return;
        }
        *self.last_ui_font.write() = ui_font.clone();
        *self.last_font.write() = terminal_font.clone();
        *self.last_layout_bounds.write() = Some(bounds);

        let layout = self.compute_layout(bounds, ui_font);
        *self.last_body_height.write() = layout.body_rect.height();

        let stale_badges = self.all_stale_env_badges();
        let mut all_targets = self.build_click_targets(&layout);
        let mut decoration_hits = Vec::new();

        scene.push_finite_quad(Quad::new(bounds).with_background(theme.terminal.background));

        // Toolbar: in the panel's title bar (drawn by the panel) or in a row of its own.
        let title_bar_slot = self.title_bar_slot();
        if title_bar_slot.is_none() {
            scene.push_finite_quad(
                Quad::new(layout.header_rect)
                    .with_background(theme.sidebar_bg)
                    .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
            );
        }
        let toolbar_hover = title_bar_slot.and_then(|s| s.hover);

        let active_tab_idx = self.manager.active_tab_index();
        for (idx, tab_rect, close_rect) in &layout.tab_rects {
            let is_active = active_tab_idx == Some(*idx);
            let active_pane = self
                .manager
                .tabs()
                .get(*idx)
                .and_then(|t| t.active_pane_id())
                .and_then(|pid| self.manager.terminal(pid));
            let tint = active_pane
                .and_then(|t| t.color.as_deref())
                .and_then(|c| resolve_terminal_badge_color(c, theme));
            if let Some(tab) = self.manager.tabs().get(*idx) {
                let is_stale = tab
                    .pane_ids
                    .iter()
                    .any(|pid| stale_badges.iter().any(|b| b.terminal_id == *pid));
                let raw_label = self.toolbar_terminal_label(tab);
                let label = if is_stale {
                    format!("! {raw_label}")
                } else {
                    raw_label
                };
                let text_color = tint.unwrap_or(if is_active {
                    theme.tab_active_fg
                } else {
                    theme.tab_inactive_fg
                });
                let _ = push_label_glyph_runs(
                    scene,
                    &label,
                    Point::new(
                        tab_rect.min_x() + 6.0,
                        tab_rect.min_y() + (tab_rect.height() - ui_font.line_height) * 0.5,
                    ),
                    Rect::from_xywh(
                        tab_rect.min_x() + 6.0,
                        tab_rect.min_y(),
                        (tab_rect.width() - 6.0).max(0.0),
                        tab_rect.height(),
                    ),
                    ui_font,
                    ui_font.font_size * 0.85,
                    text_color,
                    false,
                    false,
                    false,
                );
            }
            let _ = close_rect;
        }

        for (btn_rect, icon, highlighted) in [
            (layout.new_btn_rect, "$(add)", false),
            (layout.profile_btn_rect, "$(chevron-down)", self.profile_dropdown.open),
            (layout.split_btn_rect, "$(split-horizontal)", false),
            (layout.kill_btn_rect, "$(trash)", false),
            (layout.more_btn_rect, "$(ellipsis)", self.more_menu_open),
        ] {
            if highlighted || crate::hover::is_hovered(toolbar_hover, btn_rect) {
                crate::hover::push_toolbar_hover(
                    scene,
                    crate::hover::toolbar_hover_rect(btn_rect),
                    theme,
                );
            }
            crate::hover::push_centered_codicon(
                scene,
                icon,
                btn_rect,
                16.0f32.min(btn_rect.width()),
                theme.interactive.icon_foreground,
                ui_font,
            );
        }

        let font = terminal_font;
        // Body panes
        if self.manager.active_tab_terminals().is_empty() {
            if layout.pane_area_rect.height() >= font.line_height {
                scene.push_clip(layout.pane_area_rect);
                scene.push_finite_text(
                    GlyphRun::new(
                        "No active terminal session. Click '+' to create a new terminal.".to_string(),
                        Point::new(
                            layout.pane_area_rect.min_x() + 12.0,
                            layout.pane_area_rect.min_y() + 10.0,
                        ),
                        Rect::from_xywh(
                            layout.pane_area_rect.min_x() + 12.0,
                            layout.pane_area_rect.min_y() + 10.0,
                            (layout.pane_area_rect.width() - 24.0).max(0.0),
                            font.line_height,
                        ),
                        theme.sidebar_header_fg,
                        font.font_size * 0.9,
                    )
                    .with_font_metrics(font),
                );
                scene.pop_clip();
            }
        } else {
            let active_id = self.manager.active_terminal().map(|t| t.id.as_str());
            let multi_pane = layout.pane_rects.len() > 1;

            for (term_id, pane_rect) in &layout.pane_rects {
                let is_active_pane = active_id == Some(term_id.as_str());
                if multi_pane && is_active_pane {
                    scene.push_finite_quad(
                        Quad::new(Rect::from_xywh(
                            pane_rect.min_x(),
                            pane_rect.min_y(),
                            pane_rect.width(),
                            2.0,
                        ))
                        .with_background(theme.activity_bar_active_border),
                    );
                }

                let Some(term) = self.manager.terminal(term_id) else {
                    continue;
                };

                scene.push_clip(*pane_rect);
                self.render_single_pane(
                    term,
                    *pane_rect,
                    is_active_pane,
                    theme,
                    font,
                    scene,
                    &mut all_targets,
                    &mut decoration_hits,
                );
                scene.pop_clip();
            }

            // Draggable split divider lines
            for &(_, div_idx, div_rect, orientation) in &layout.divider_rects {
                let is_dragging = self
                    .divider_drag
                    .is_some_and(|d| d.divider_index == div_idx);
                let div_color = if is_dragging {
                    theme.activity_bar_active_border
                } else {
                    theme.terminal.border
                };
                let line_rect = match orientation {
                    SplitOrientation::Horizontal => Rect::from_xywh(
                        div_rect.min_x() + div_rect.width() * 0.5,
                        div_rect.min_y(),
                        if is_dragging { 2.0 } else { 1.0 },
                        div_rect.height(),
                    ),
                    SplitOrientation::Vertical => Rect::from_xywh(
                        div_rect.min_x(),
                        div_rect.min_y() + div_rect.height() * 0.5,
                        div_rect.width(),
                        if is_dragging { 2.0 } else { 1.0 },
                    ),
                };
                scene.push_finite_quad(Quad::new(line_rect).with_background(div_color));
            }
        }

        // Right-side Terminal Tabs sidebar
        if let Some(sidebar_rect) = layout.sidebar_rect {
            render_overlays::render_tabs_sidebar(
                sidebar_rect,
                &self.tabs_sidebar,
                &self.manager,
                &stale_badges,
                theme,
                ui_font,
                scene,
                &mut all_targets,
            );
        }

        // Floating overlays (pushed last so their click targets win hit-testing)
        render_overlays::render_find_bar(
            &self.find,
            layout.pane_area_rect,
            theme,
            ui_font,
            scene,
            &mut all_targets,
        );
        render_overlays::render_quick_fix_menu(
            &self.quick_fix_menu,
            layout.pane_area_rect,
            theme,
            ui_font,
            scene,
            &mut all_targets,
        );
        render_overlays::render_suggest_popup(
            &self.suggest,
            layout.pane_area_rect,
            theme,
            ui_font,
            scene,
            &mut all_targets,
        );
        let default_prof_id = self
            .profile_registry
            .default_profile()
            .map(|p| p.id.as_str());
        render_overlays::render_profile_dropdown(
            &self.profile_dropdown,
            self.profile_registry.profiles(),
            default_prof_id,
            layout.profile_btn_rect,
            bounds,
            theme,
            ui_font,
            scene,
            &mut all_targets,
        );
        render_overlays::render_more_actions_menu(
            self.more_menu_open,
            self.tabs_sidebar_visible(),
            layout.more_btn_rect,
            bounds,
            theme,
            ui_font,
            scene,
            &mut all_targets,
        );

        *self.last_decoration_hits.write() = decoration_hits;
        *self.click_targets.write() = all_targets;
        theme.push_contrast_outline(scene, bounds, self.is_focused);
    }

    fn handle_pane_mouse_down(
        &mut self,
        id: &str,
        mouse: &rustcode_platform::render::MouseEvent,
        pane_rect: Rect,
        font: &FontMetrics,
    ) -> EventResult {
        if self.manager.set_active_terminal(id) {
            self.is_focused = true;
            self.last_action = Some(TerminalAction::FocusPane { id: id.to_string() });
        }
        self.profile_dropdown.open = false;
        self.quick_fix_menu.close();
        self.suggest.close();

        // Ctrl/Cmd+Click opens hovered URL, file:line:col, or OSC 8 hyperlink
        if mouse.button == MouseButton::Left && (mouse.modifiers.ctrl || mouse.modifiers.meta) {
            if let Some(link) = self.link_at_point(id, mouse.position, pane_rect, font) {
                if self.emit_link_event(link.target) {
                    return EventResult::Consumed;
                }
            }
        }

        // Forward X10 / SGR mouse reporting to PTY apps unless Shift bypasses for selection
        let forward_vt_mouse = self.manager.terminal(id).and_then(|t| {
            let modes = t.input_modes();
            if t.has_pty()
                && !t.exited
                && modes.mouse_protocol != TerminalMouseProtocol::None
                && !mouse.modifiers.shift
            {
                self.point_to_cell(t, mouse.position, pane_rect, font)
                    .map(|(vp_row, col, _)| (vp_row as u16, col as u16))
            } else {
                None
            }
        });
        if let Some((row_0, col_0)) = forward_vt_mouse {
            let btn = mouse_button_to_terminal(mouse.button);
            let mods = modifiers_to_terminal(mouse.modifiers);
            if let Some(term) = self.manager.terminal_mut(id) {
                let _ = term.send_mouse_event(btn, TerminalMouseAction::Press, col_0, row_0, mods);
            }
            self.active_vt_mouse_button = Some(btn);
            return EventResult::Consumed;
        }

        // Cell-range / double-click word / triple-click line / Alt+drag rectangular selection
        if mouse.button == MouseButton::Left {
            let cell_and_line = self.manager.terminal(id).and_then(|term| {
                let (_, col, abs_line) = self.point_to_cell(term, mouse.position, pane_rect, font)?;
                let lines = term.all_text_lines();
                let line_text = lines.get(abs_line).cloned().unwrap_or_default();
                Some((abs_line, col, line_text))
            });
            if let Some((abs_line, col, line_text)) = cell_and_line {
                if mouse.is_triple_click() {
                    let sel = TerminalSelection::full_line(abs_line, line_text.chars().count());
                    self.selections.insert(id.to_string(), sel);
                    self.selection_drag = None;
                    if self.copy_on_selection {
                        self.copy_selection(Some(id));
                    }
                } else if mouse.is_double_click() {
                    let sel = TerminalSelection::word_at(
                        abs_line,
                        &line_text,
                        col,
                        &self.word_separators,
                    );
                    self.selections.insert(id.to_string(), sel);
                    self.selection_drag = None;
                    if self.copy_on_selection {
                        self.copy_selection(Some(id));
                    }
                } else if mouse.modifiers.shift {
                    let focus = TerminalGridPoint::new(abs_line, col);
                    let anchor = self
                        .selections
                        .get(id)
                        .map(|s| s.anchor)
                        .unwrap_or(focus);
                    let mode = if mouse.modifiers.alt {
                        TerminalSelectionMode::Rectangular
                    } else {
                        TerminalSelectionMode::Normal
                    };
                    self.selections
                        .insert(id.to_string(), TerminalSelection::new(anchor, focus, mode));
                    self.selection_drag = Some(TerminalSelectionDragState {
                        terminal_id: id.to_string(),
                        anchor,
                        mode,
                    });
                } else {
                    let anchor = TerminalGridPoint::new(abs_line, col);
                    let mode = if mouse.modifiers.alt {
                        TerminalSelectionMode::Rectangular
                    } else {
                        TerminalSelectionMode::Normal
                    };
                    self.selections.remove(id);
                    self.selection_drag = Some(TerminalSelectionDragState {
                        terminal_id: id.to_string(),
                        anchor,
                        mode,
                    });
                }
            }
        }
        EventResult::Consumed
    }

    fn cleanup_closed_terminal_state(&mut self, id: &str) {
        self.scroll_offsets.remove(id);
        self.auto_scroll.remove(id);
        self.selections.remove(id);
        self.command_nav_cursor.remove(id);
        if self.tabs_sidebar.inline_rename_id.as_deref() == Some(id) {
            self.tabs_sidebar.cancel_rename();
        }
        if self.tabs_sidebar.appearance_picker_id.as_deref() == Some(id) {
            self.tabs_sidebar.appearance_picker_id = None;
        }
    }
}

impl View for TerminalPanelView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        self.render_with_fonts(bounds, theme, font, font, scene);
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }

        match event {
            InputEvent::MouseDown(mouse) => {
                if !mouse.position.x.is_finite() || !mouse.position.y.is_finite() {
                    return EventResult::Ignored;
                }
                let ui_font = self.last_ui_font.read().clone();
                let layout = self.compute_layout(bounds, &ui_font);
                // The toolbar may sit in the host's title bar, above `bounds`.
                if !bounds.contains(mouse.position) && !layout.header_rect.contains(mouse.position)
                {
                    return EventResult::Ignored;
                }

                let term_font = self.last_font.read().clone();
                let prev_bounds = *self.last_layout_bounds.read();
                let mut targets = self.build_click_targets(&layout);
                // Preserve overlay & sidebar click targets captured during render when bounds match.
                if prev_bounds == Some(bounds) {
                    let cached = self.click_targets.read().clone();
                    for (r, t) in cached {
                        if !matches!(
                            t,
                            TerminalClickTarget::NewButton
                                | TerminalClickTarget::ProfileDropdownButton
                                | TerminalClickTarget::SplitButton
                                | TerminalClickTarget::KillButton
                                | TerminalClickTarget::MoreActionsButton
                                | TerminalClickTarget::SelectTab(_)
                                | TerminalClickTarget::CloseTab(_)
                                | TerminalClickTarget::FocusPane(_)
                                | TerminalClickTarget::SplitDivider { .. }
                        ) {
                            targets.push((r, t));
                        }
                    }
                }
                *self.last_layout_bounds.write() = Some(bounds);
                self.cursor_blink_visible = true;

                for (rect, target) in targets.into_iter().rev() {
                    if rect.contains(mouse.position) {
                        // Any click closes the `...` menu; its own button toggles it below.
                        let more_was_open = std::mem::take(&mut self.more_menu_open);
                        match target {
                            TerminalClickTarget::NewButton => {
                                self.profile_dropdown.open = false;
                                self.create_terminal(Some("sh"), None, None);
                            }
                            TerminalClickTarget::ProfileDropdownButton => {
                                self.profile_dropdown.open = !self.profile_dropdown.open;
                                self.profile_dropdown.selected_index = 0;
                            }
                            TerminalClickTarget::MoreActionsButton => {
                                self.profile_dropdown.open = false;
                                self.more_menu_open = !more_was_open;
                            }
                            TerminalClickTarget::SelectProfile(profile_id) => {
                                let _ = self.create_terminal_from_profile(&profile_id, None);
                            }
                            TerminalClickTarget::ToggleTabsSidebar => {
                                self.toggle_tabs_sidebar();
                                self.resize_to_bounds(bounds);
                            }
                            TerminalClickTarget::SplitButton => {
                                self.profile_dropdown.open = false;
                                self.split_active_terminal();
                            }
                            TerminalClickTarget::ClearButton => {
                                if let Some(term) = self.manager.active_terminal_mut() {
                                    let id = term.id.clone();
                                    term.clear();
                                    self.scroll_offsets.insert(id.clone(), 0.0);
                                    self.auto_scroll.insert(id.clone(), true);
                                    self.selections.remove(&id);
                                    self.last_action = Some(TerminalAction::ClearTerminal { id });
                                }
                            }
                            TerminalClickTarget::KillButton => {
                                if let Some(closed) = self.kill_active_terminal() {
                                    self.cleanup_closed_terminal_state(&closed);
                                }
                            }
                            TerminalClickTarget::CloseTab(idx) => {
                                self.close_tab_and_cleanup(idx);
                            }
                            TerminalClickTarget::SelectTab(idx) => {
                                if self.manager.set_active_tab(idx) {
                                    self.is_focused = true;
                                    self.last_action =
                                        Some(TerminalAction::SelectTab { tab_index: idx });
                                }
                            }
                            TerminalClickTarget::SplitDivider {
                                tab_index,
                                divider_index,
                            } => {
                                self.divider_drag = Some(TerminalDividerDragState {
                                    tab_index,
                                    divider_index,
                                    last_pos: mouse.position,
                                });
                            }
                            TerminalClickTarget::StickyScrollJump {
                                terminal_id,
                                abs_line,
                            } => {
                                self.scroll_terminal_to_abs_line(&terminal_id, abs_line);
                            }
                            TerminalClickTarget::CommandQuickFix {
                                terminal_id,
                                abs_line,
                            } => {
                                self.open_quick_fixes(Some(&terminal_id), Some(abs_line));
                            }
                            TerminalClickTarget::ApplyQuickFix(idx) => {
                                self.apply_quick_fix(idx);
                            }
                            TerminalClickTarget::AcceptSuggest(idx) => {
                                self.accept_suggest(Some(idx));
                            }
                            TerminalClickTarget::FindToggleCase => {
                                self.find.options.case_sensitive = !self.find.options.case_sensitive;
                                self.recompute_find_matches();
                            }
                            TerminalClickTarget::FindToggleWord => {
                                self.find.options.whole_word = !self.find.options.whole_word;
                                self.recompute_find_matches();
                            }
                            TerminalClickTarget::FindToggleRegex => {
                                self.find.options.regex = !self.find.options.regex;
                                self.recompute_find_matches();
                            }
                            TerminalClickTarget::FindPrev => {
                                self.find_prev();
                            }
                            TerminalClickTarget::FindNext => {
                                self.find_next();
                            }
                            TerminalClickTarget::FindClose => {
                                self.close_find();
                            }
                            TerminalClickTarget::SidebarSelectTerminal {
                                tab_index,
                                terminal_id,
                            } => {
                                self.manager.set_active_tab(tab_index);
                                if self.manager.set_active_terminal(&terminal_id) {
                                    self.is_focused = true;
                                    self.last_action =
                                        Some(TerminalAction::FocusPane { id: terminal_id });
                                }
                            }
                            TerminalClickTarget::SidebarKillTerminal(tid) => {
                                if self.manager.close_terminal(&tid) {
                                    self.cleanup_closed_terminal_state(&tid);
                                    self.last_action = Some(TerminalAction::CloseTerminal { id: tid });
                                }
                            }
                            TerminalClickTarget::SidebarBeginRename(tid) => {
                                if self.tabs_sidebar_visible() && layout.sidebar_rect.is_some() {
                                    if let Some(title) = self
                                        .manager
                                        .terminal(&tid)
                                        .map(|t| t.display_title().to_string())
                                    {
                                        self.tabs_sidebar.begin_rename(tid, title);
                                        self.is_focused = true;
                                    }
                                }
                            }
                            TerminalClickTarget::SidebarToggleAppearance(tid) => {
                                self.tabs_sidebar.toggle_appearance_picker(&tid);
                            }
                            TerminalClickTarget::SidebarSetIcon { terminal_id, icon } => {
                                self.set_terminal_icon(&terminal_id, icon);
                                self.tabs_sidebar.appearance_picker_id = None;
                            }
                            TerminalClickTarget::SidebarSetColor { terminal_id, color } => {
                                self.set_terminal_color(&terminal_id, color);
                                self.tabs_sidebar.appearance_picker_id = None;
                            }
                            TerminalClickTarget::SidebarMoveToEditor(tid) => {
                                self.move_terminal_to_editor(&tid);
                            }
                            TerminalClickTarget::SidebarMoveToPanel(tid) => {
                                self.move_terminal_to_panel(&tid);
                            }
                            TerminalClickTarget::RelaunchStaleEnv(tid) => {
                                let _ = self.relaunch_terminal_with_fresh_env(&tid);
                            }
                            TerminalClickTarget::FocusPane(id) => {
                                let pane_rect = layout
                                    .pane_rects
                                    .iter()
                                    .find(|(pid, _)| pid == &id)
                                    .map(|(_, r)| *r)
                                    .unwrap_or(rect);
                                self.handle_pane_mouse_down(&id, mouse, pane_rect, &term_font);
                            }
                        }
                        let updated_layout = self.compute_layout(bounds, &ui_font);
                        *self.click_targets.write() = self.build_click_targets(&updated_layout);
                        return EventResult::Consumed;
                    }
                }

                self.more_menu_open = false;
                self.is_focused = true;
                EventResult::Consumed
            }
            InputEvent::MouseMove(mv) => {
                if !mv.position.x.is_finite() || !mv.position.y.is_finite() {
                    return EventResult::Ignored;
                }
                let ui_font = self.last_ui_font.read().clone();
                let term_font = self.last_font.read().clone();
                let layout = self.compute_layout(bounds, &ui_font);

                if let Some(mut drag) = self.divider_drag {
                    let area = layout.pane_area_rect;
                    let orientation = self
                        .manager
                        .tabs()
                        .get(drag.tab_index)
                        .map(|t| t.split_orientation)
                        .unwrap_or(SplitOrientation::Horizontal);
                    let frac = match orientation {
                        SplitOrientation::Horizontal if area.width() > 0.0 => {
                            ((mv.position.x - area.min_x()) / area.width()).clamp(0.05, 0.95)
                        }
                        SplitOrientation::Vertical if area.height() > 0.0 => {
                            ((mv.position.y - area.min_y()) / area.height()).clamp(0.05, 0.95)
                        }
                        _ => 0.5,
                    };
                    if self
                        .manager
                        .set_tab_divider_position(drag.tab_index, drag.divider_index, frac)
                    {
                        drag.last_pos = mv.position;
                        self.divider_drag = Some(drag);
                        self.resize_to_bounds(bounds);
                    }
                    return EventResult::Consumed;
                }

                if let Some(drag) = self.selection_drag.clone() {
                    if let Some((_, pane_rect)) = layout
                        .pane_rects
                        .iter()
                        .find(|(pid, _)| pid == &drag.terminal_id)
                    {
                        let clamped = Point::new(
                            mv.position.x.clamp(pane_rect.min_x(), (pane_rect.max_x() - 1.0).max(pane_rect.min_x())),
                            mv.position.y.clamp(pane_rect.min_y(), (pane_rect.max_y() - 1.0).max(pane_rect.min_y())),
                        );
                        if let Some(term) = self.manager.terminal(&drag.terminal_id) {
                            if let Some((_, col, abs_line)) =
                                self.point_to_cell(term, clamped, *pane_rect, &term_font)
                            {
                                self.selections.insert(
                                    drag.terminal_id,
                                    TerminalSelection::new(
                                        drag.anchor,
                                        TerminalGridPoint::new(abs_line, col),
                                        drag.mode,
                                    ),
                                );
                                return EventResult::Consumed;
                            }
                        }
                    }
                }

                if !bounds.contains(mv.position) {
                    self.hovered_link = None;
                    self.hovered_decoration = None;
                    return EventResult::Ignored;
                }

                // Forward VT mouse motion for AnyEvent / ButtonEvent tracking modes
                if let Some((pid, pane_rect)) = layout
                    .pane_rects
                    .iter()
                    .find(|(_, r)| r.contains(mv.position))
                {
                    let motion_target = self.manager.terminal(pid).and_then(|t| {
                        let modes = t.input_modes();
                        let should_send = match modes.mouse_protocol {
                            TerminalMouseProtocol::AnyEvent => true,
                            TerminalMouseProtocol::ButtonEvent => {
                                self.active_vt_mouse_button.is_some()
                            }
                            _ => false,
                        };
                        if t.has_pty() && !t.exited && should_send {
                            self.point_to_cell(t, mv.position, *pane_rect, &term_font)
                                .map(|(r, c, _)| (r as u16, c as u16))
                        } else {
                            None
                        }
                    });
                    if let Some((row_0, col_0)) = motion_target {
                        let btn = self
                            .active_vt_mouse_button
                            .unwrap_or(TerminalMouseButton::None);
                        if let Some(term) = self.manager.terminal_mut(pid) {
                            let _ = term.send_mouse_event(
                                btn,
                                TerminalMouseAction::Move,
                                col_0,
                                row_0,
                                TerminalKeyModifiers::none(),
                            );
                        }
                        return EventResult::Consumed;
                    }

                    // Hover link & command decoration tooltip detection
                    self.hovered_link =
                        self.link_at_point(pid, mv.position, *pane_rect, &term_font);
                } else {
                    self.hovered_link = None;
                }

                self.hovered_decoration = self
                    .last_decoration_hits
                    .read()
                    .iter()
                    .find(|(r, _)| r.contains(mv.position))
                    .map(|(_, h)| h.clone());

                EventResult::Ignored
            }
            InputEvent::MouseUp(mouse) => {
                if self.divider_drag.take().is_some() {
                    return EventResult::Consumed;
                }
                if let Some(drag) = self.selection_drag.take() {
                    if self.copy_on_selection {
                        self.copy_selection(Some(&drag.terminal_id));
                    }
                    return EventResult::Consumed;
                }
                if let Some(btn) = self.active_vt_mouse_button.take() {
                    let ui_font = self.last_ui_font.read().clone();
                    let term_font = self.last_font.read().clone();
                    let layout = self.compute_layout(bounds, &ui_font);
                    if let Some(active_id) = self.manager.active_terminal().map(|t| t.id.clone()) {
                        let pane_rect = layout
                            .pane_rects
                            .iter()
                            .find(|(pid, _)| pid == &active_id)
                            .map(|(_, r)| *r)
                            .unwrap_or(layout.pane_area_rect);
                        let clamped = Point::new(
                            mouse.position.x.clamp(pane_rect.min_x(), (pane_rect.max_x() - 1.0).max(pane_rect.min_x())),
                            mouse.position.y.clamp(pane_rect.min_y(), (pane_rect.max_y() - 1.0).max(pane_rect.min_y())),
                        );
                        let coords = self
                            .manager
                            .terminal(&active_id)
                            .and_then(|t| self.point_to_cell(t, clamped, pane_rect, &term_font))
                            .map(|(r, c, _)| (r as u16, c as u16));
                        if let Some((row_0, col_0)) = coords {
                            let mods = modifiers_to_terminal(mouse.modifiers);
                            if let Some(term) = self.manager.terminal_mut(&active_id) {
                                let _ = term.send_mouse_event(
                                    btn,
                                    TerminalMouseAction::Release,
                                    col_0,
                                    row_0,
                                    mods,
                                );
                            }
                        }
                    }
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !bounds.contains(scroll.position)
                    || !scroll.delta_y.is_finite()
                {
                    return EventResult::Ignored;
                }

                let font = self.last_font.read().clone();
                let line_h = font.line_height.max(1.0);
                let layout = self.compute_layout(bounds, &font);
                let target_pair = layout
                    .pane_rects
                    .iter()
                    .find(|(_, r)| r.contains(scroll.position))
                    .map(|(id, r)| (id.clone(), *r))
                    .or_else(|| {
                        self.manager
                            .active_terminal()
                            .map(|t| (t.id.clone(), layout.pane_area_rect))
                    });

                let Some((id, pane_rect)) = target_pair else {
                    return EventResult::Ignored;
                };

                // Forward mouse wheel to PTY apps with mouse reporting enabled (unless Shift held)
                let wheel_vt = self.manager.terminal(&id).and_then(|t| {
                    if t.has_pty()
                        && !t.exited
                        && t.input_modes().mouse_protocol != TerminalMouseProtocol::None
                        && !scroll.modifiers.shift
                        && scroll.delta_y != 0.0
                    {
                        self.point_to_cell(t, scroll.position, pane_rect, &font)
                            .map(|(r, c, _)| (r as u16, c as u16))
                    } else {
                        None
                    }
                });
                if let Some((row_0, col_0)) = wheel_vt {
                    let action = if scroll.delta_y > 0.0 {
                        TerminalMouseAction::WheelUp
                    } else {
                        TerminalMouseAction::WheelDown
                    };
                    let mods = modifiers_to_terminal(scroll.modifiers);
                    if let Some(term) = self.manager.terminal_mut(&id) {
                        let _ = term.send_mouse_event(
                            TerminalMouseButton::None,
                            action,
                            col_0,
                            row_0,
                            mods,
                        );
                    }
                    return EventResult::Consumed;
                }

                if self.manager.terminal(&id).is_some_and(|t| t.has_pty()) {
                    let lines = (scroll.delta_y.abs() / line_h).ceil().max(1.0) as i32;
                    let delta = if scroll.delta_y > 0.0 {
                        lines
                    } else if scroll.delta_y < 0.0 {
                        -lines
                    } else {
                        0
                    };
                    if delta != 0 {
                        if let Some(term) = self.manager.terminal_mut(&id) {
                            term.scroll_display(delta);
                            let at_bottom = term.grid().display_offset() == 0;
                            self.auto_scroll.insert(id, at_bottom);
                        }
                    }
                    return EventResult::Consumed;
                }

                let max_scroll =
                    self.compute_max_scroll_lines(&id, layout.body_rect.height(), line_h);
                let auto = self.auto_scroll.get(&id).copied().unwrap_or(true);
                let base_scroll = if auto {
                    max_scroll
                } else {
                    self.scroll_offsets
                        .get(&id)
                        .copied()
                        .unwrap_or(max_scroll)
                        .clamp(0.0, max_scroll)
                };
                let line_delta = -scroll.delta_y / line_h;
                let next_scroll = (base_scroll + line_delta).clamp(0.0, max_scroll);
                self.scroll_offsets.insert(id.clone(), next_scroll);

                if scroll.delta_y > 0.0 {
                    self.auto_scroll.insert(id, false);
                } else if scroll.delta_y < 0.0 && (max_scroll == 0.0 || next_scroll >= max_scroll - 0.1) {
                    self.auto_scroll.insert(id, true);
                }

                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                if !self.is_focused {
                    return EventResult::Ignored;
                }
                self.cursor_blink_visible = true;

                // 1. Inline rename inside right-side Terminal Tabs sidebar — only active when
                // the sidebar is genuinely rendered (`tabs_sidebar_rendered(bounds)`), so a
                // hidden rename buffer can never steal shell keys.
                if self.tabs_sidebar.inline_rename_id.is_some() {
                    if !self.tabs_sidebar_rendered(bounds) {
                        self.tabs_sidebar.cancel_rename();
                    } else if let Some(rename_id) = self.tabs_sidebar.inline_rename_id.clone() {
                        match key.key {
                            KeyCode::Escape => {
                                self.tabs_sidebar.cancel_rename();
                            }
                            KeyCode::Enter => {
                                let buf = self.tabs_sidebar.inline_rename_buffer.clone();
                                self.tabs_sidebar.cancel_rename();
                                self.rename_terminal(&rename_id, Some(buf));
                            }
                            KeyCode::Backspace => {
                                self.tabs_sidebar.inline_rename_buffer.pop();
                            }
                            _ => {
                                if let Some(ch) = key_event_to_char(key) {
                                    self.tabs_sidebar.inline_rename_buffer.push(ch);
                                }
                            }
                        }
                        return EventResult::Consumed;
                    }
                }

                // 2. Find in Terminal bar (`Ctrl+F`)
                if self.find.open {
                    if key.modifiers.alt && !key.modifiers.ctrl && !key.modifiers.meta {
                        match key.key {
                            KeyCode::Char('c') | KeyCode::Char('C') => {
                                self.find.options.case_sensitive = !self.find.options.case_sensitive;
                                self.recompute_find_matches();
                                return EventResult::Consumed;
                            }
                            KeyCode::Char('w') | KeyCode::Char('W') => {
                                self.find.options.whole_word = !self.find.options.whole_word;
                                self.recompute_find_matches();
                                return EventResult::Consumed;
                            }
                            KeyCode::Char('r') | KeyCode::Char('R') => {
                                self.find.options.regex = !self.find.options.regex;
                                self.recompute_find_matches();
                                return EventResult::Consumed;
                            }
                            _ => {}
                        }
                    }
                    match key.key {
                        KeyCode::Escape => {
                            self.close_find();
                            return EventResult::Consumed;
                        }
                        KeyCode::Enter | KeyCode::F3 => {
                            if key.modifiers.shift {
                                self.find_prev();
                            } else {
                                self.find_next();
                            }
                            return EventResult::Consumed;
                        }
                        KeyCode::Backspace => {
                            self.find.query.pop();
                            self.recompute_find_matches();
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('f') | KeyCode::Char('F')
                            if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta =>
                        {
                            self.open_find(None);
                            return EventResult::Consumed;
                        }
                        _ => {
                            if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta {
                                if let Some(ref text) = key.text {
                                    let clean: String = text
                                        .chars()
                                        .filter(|c| !c.is_control() && *c != '\0')
                                        .collect();
                                    if !clean.is_empty() {
                                        self.find.query.push_str(&clean);
                                        self.recompute_find_matches();
                                        if let Some(m) = self.find.active_match() {
                                            if let Some(id) = self
                                                .manager
                                                .active_terminal()
                                                .map(|t| t.id.clone())
                                            {
                                                self.scroll_terminal_to_abs_line(
                                                    &id,
                                                    m.abs_line.saturating_sub(1),
                                                );
                                            }
                                        }
                                        return EventResult::Consumed;
                                    }
                                }
                                if let Some(ch) = key_event_to_char(key) {
                                    self.find.query.push(ch);
                                    self.recompute_find_matches();
                                    return EventResult::Consumed;
                                }
                            }
                        }
                    }
                }

                // 3. Quick Fix popup menu navigation
                if self.quick_fix_menu.open {
                    match key.key {
                        KeyCode::Escape => {
                            self.quick_fix_menu.close();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown => {
                            self.quick_fix_menu.select_next();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowUp => {
                            self.quick_fix_menu.select_prev();
                            return EventResult::Consumed;
                        }
                        KeyCode::Enter => {
                            let idx = self.quick_fix_menu.selected_index;
                            self.apply_quick_fix(idx);
                            return EventResult::Consumed;
                        }
                        _ => {
                            self.quick_fix_menu.close();
                        }
                    }
                }

                // 4. Inline Terminal Suggest popup navigation
                if self.suggest.visible {
                    match key.key {
                        KeyCode::Escape => {
                            self.suggest.close();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown => {
                            self.suggest.select_next();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowUp => {
                            self.suggest.select_prev();
                            return EventResult::Consumed;
                        }
                        KeyCode::Tab | KeyCode::Enter => {
                            self.accept_suggest(None);
                            return EventResult::Consumed;
                        }
                        _ => {
                            self.suggest.close();
                        }
                    }
                }

                let Some((term_id, has_pty, exited, in_alt_screen, has_si_prompts)) =
                    self.manager.active_terminal().map(|t| {
                        (
                            t.id.clone(),
                            t.has_pty(),
                            t.exited,
                            t.grid().is_alt_screen(),
                            t.shell_integration().active
                                && !t.shell_integration().command_prompt_lines().is_empty(),
                        )
                    })
                else {
                    return EventResult::Ignored;
                };

                // 5. Global workbench terminal shortcuts (Copy/Paste, Find, Quick Fix, Suggest, Command Nav)
                if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta {
                    match key.key {
                        KeyCode::Char('f') | KeyCode::Char('F') if !key.modifiers.shift => {
                            self.open_find(None);
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('c') | KeyCode::Char('C') if key.modifiers.shift => {
                            let _ = self.copy_selection(Some(&term_id));
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('v') | KeyCode::Char('V') if key.modifiers.shift => {
                            self.pending_events.push(TerminalPanelEvent::RequestPaste {
                                terminal_id: term_id,
                            });
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('c') | KeyCode::Char('C') if !key.modifiers.shift => {
                            if self.get_selected_text(Some(&term_id)).is_some() {
                                self.copy_selection(Some(&term_id));
                                self.selections.remove(&term_id);
                                return EventResult::Consumed;
                            }
                        }
                        KeyCode::Char('.') if !key.modifiers.shift => {
                            if self.open_quick_fixes(Some(&term_id), None) {
                                return EventResult::Consumed;
                            }
                        }
                        KeyCode::Space if !key.modifiers.shift && self.suggest_enabled && !in_alt_screen => {
                            if self.trigger_suggest() {
                                return EventResult::Consumed;
                            }
                        }
                        KeyCode::ArrowUp if !in_alt_screen && has_si_prompts => {
                            if key.modifiers.shift {
                                self.select_to_previous_command();
                            } else {
                                self.navigate_previous_command();
                            }
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown if !in_alt_screen && has_si_prompts => {
                            if key.modifiers.shift {
                                self.select_to_next_command();
                            } else {
                                self.navigate_next_command();
                            }
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }

                // 6. Live PTY keyboard & TUI input forwarding (DECCKM, Alt+key, F1–F12, Shift+Tab, Ctrl+Arrows)
                if has_pty {
                    if exited {
                        return EventResult::Ignored;
                    }
                    if key.modifiers.meta {
                        return EventResult::Ignored;
                    }
                    let Some(term) = self.manager.active_terminal_mut() else {
                        return EventResult::Ignored;
                    };
                    if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.shift {
                        match key.key {
                            KeyCode::Char('c') | KeyCode::Char('C') => {
                                let _ = term.send_ctrl_c();
                                self.auto_scroll.insert(term_id, true);
                                return EventResult::Consumed;
                            }
                            KeyCode::Char('l') | KeyCode::Char('L') => {
                                let _ = term.send_pty_input(&[0x0c]);
                                term.clear();
                                self.scroll_offsets.insert(term_id.clone(), 0.0);
                                self.auto_scroll.insert(term_id.clone(), true);
                                self.selections.remove(&term_id);
                                self.last_action =
                                    Some(TerminalAction::ClearTerminal { id: term_id });
                                return EventResult::Consumed;
                            }
                            _ => {}
                        }
                    }
                    // IME / shifted-punctuation UTF-8 text takes precedence when no Ctrl/Alt held
                    if !key.modifiers.ctrl
                        && !key.modifiers.alt
                        && matches!(key.key, KeyCode::Char(_) | KeyCode::Space)
                    {
                        if let Some(ref text) = key.text {
                            let filtered: String = text
                                .chars()
                                .filter(|&c| c != '\0' && !c.is_control())
                                .collect();
                            if !filtered.is_empty() {
                                let _ = term.send_pty_str(&filtered);
                                term.grid_mut().scroll_to_bottom();
                                self.selections.remove(&term_id);
                                self.command_nav_cursor.remove(&term_id);
                                self.auto_scroll.insert(term_id, true);
                                return EventResult::Consumed;
                            }
                        }
                    }
                    let tkey = key_code_to_terminal_key(&key.key);
                    let tmods = modifiers_to_terminal(key.modifiers);
                    if let Ok(Some(_)) = term.send_encoded_key(tkey, tmods) {
                        term.grid_mut().scroll_to_bottom();
                        let _ = term.poll_pty();
                        self.selections.remove(&term_id);
                        self.command_nav_cursor.remove(&term_id);
                        self.auto_scroll.insert(term_id, true);
                        return EventResult::Consumed;
                    }
                    if !key.modifiers.ctrl && !key.modifiers.alt {
                        if let Some(ref text) = key.text {
                            let filtered: String = text.chars().filter(|&c| c != '\0').collect();
                            if !filtered.is_empty() {
                                let _ = term.send_pty_str(&filtered);
                                term.grid_mut().scroll_to_bottom();
                                self.auto_scroll.insert(term_id, true);
                                return EventResult::Consumed;
                            }
                        }
                    }
                    return EventResult::Ignored;
                }

                // 7. Non-PTY headless mode keyboard handling
                let Some(term) = self.manager.active_terminal_mut() else {
                    return EventResult::Ignored;
                };

                if key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta {
                    match key.key {
                        KeyCode::Char('l') | KeyCode::Char('L') => {
                            if term.exited {
                                return EventResult::Ignored;
                            }
                            term.clear();
                            self.scroll_offsets.insert(term_id.clone(), 0.0);
                            self.auto_scroll.insert(term_id.clone(), true);
                            self.selections.remove(&term_id);
                            self.last_action = Some(TerminalAction::ClearTerminal { id: term_id });
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('c') | KeyCode::Char('C') => {
                            if term.exited {
                                return EventResult::Ignored;
                            }
                            let line = format!("{}{}^C", term.prompt_prefix(), term.input_buffer);
                            term.lines.push(line);
                            term.trim_scrollback();
                            term.clear_input();
                            self.auto_scroll.insert(term_id, true);
                            return EventResult::Consumed;
                        }
                        KeyCode::Char('u') | KeyCode::Char('U') => {
                            term.clear_input();
                            self.auto_scroll.insert(term_id, true);
                            return EventResult::Consumed;
                        }
                        _ => return EventResult::Ignored,
                    }
                }

                if key.modifiers.alt || key.modifiers.meta {
                    return EventResult::Ignored;
                }

                // Shift+Arrow keyboard selection across output lines in headless mode
                if key.modifiers.shift
                    && matches!(
                        key.key,
                        KeyCode::ArrowLeft
                            | KeyCode::ArrowRight
                            | KeyCode::ArrowUp
                            | KeyCode::ArrowDown
                    )
                    && !term.lines.is_empty()
                {
                    let last_line = term.lines.len() - 1;
                    let cur = self.selections.get(&term_id).copied().unwrap_or_else(|| {
                        let c = term.lines[last_line].chars().count();
                        let pt = TerminalGridPoint::new(last_line, c);
                        TerminalSelection::new(pt, pt, TerminalSelectionMode::Normal)
                    });
                    let mut focus = cur.focus;
                    match key.key {
                        KeyCode::ArrowLeft => {
                            if focus.col > 0 {
                                focus.col -= 1;
                            } else if focus.abs_line > 0 {
                                focus.abs_line -= 1;
                                focus.col = term.lines[focus.abs_line].chars().count();
                            }
                        }
                        KeyCode::ArrowRight => {
                            let len = term.lines.get(focus.abs_line).map(|l| l.chars().count()).unwrap_or(0);
                            if focus.col < len {
                                focus.col += 1;
                            } else if focus.abs_line < last_line {
                                focus.abs_line += 1;
                                focus.col = 0;
                            }
                        }
                        KeyCode::ArrowUp => {
                            focus.abs_line = focus.abs_line.saturating_sub(1);
                            let len = term.lines.get(focus.abs_line).map(|l| l.chars().count()).unwrap_or(0);
                            focus.col = focus.col.min(len);
                        }
                        KeyCode::ArrowDown => {
                            focus.abs_line = (focus.abs_line + 1).min(last_line);
                            let len = term.lines.get(focus.abs_line).map(|l| l.chars().count()).unwrap_or(0);
                            focus.col = focus.col.min(len);
                        }
                        _ => {}
                    }
                    self.selections.insert(
                        term_id,
                        TerminalSelection::new(cur.anchor, focus, TerminalSelectionMode::Normal),
                    );
                    return EventResult::Consumed;
                }

                match key.key {
                    KeyCode::Enter => {
                        let cmd = term.input_buffer.clone();
                        let res = term.submit_input();
                        self.selections.remove(&term_id);
                        self.auto_scroll.insert(term_id.clone(), true);
                        self.last_action = Some(TerminalAction::CommandExecuted {
                            terminal_id: term_id,
                            command: cmd,
                            exit_code: res.exit_code,
                        });
                        EventResult::Consumed
                    }
                    KeyCode::Backspace => {
                        term.backspace();
                        self.auto_scroll.insert(term_id, true);
                        EventResult::Consumed
                    }
                    KeyCode::Delete => {
                        term.delete();
                        self.auto_scroll.insert(term_id, true);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowLeft => {
                        term.move_cursor_left();
                        EventResult::Consumed
                    }
                    KeyCode::ArrowRight => {
                        term.move_cursor_right();
                        EventResult::Consumed
                    }
                    KeyCode::Home => {
                        term.move_cursor_home();
                        EventResult::Consumed
                    }
                    KeyCode::End => {
                        term.move_cursor_end();
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp => {
                        term.history_up();
                        self.auto_scroll.insert(term_id, true);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowDown => {
                        term.history_down();
                        self.auto_scroll.insert(term_id, true);
                        EventResult::Consumed
                    }
                    _ => {
                        if !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.meta {
                            if let Some(ref text) = key.text {
                                let filtered: String = text
                                    .chars()
                                    .filter(|&c| c != '\0' && c != '\r' && c != '\n' && !c.is_control())
                                    .collect();
                                if !filtered.is_empty() {
                                    term.insert_str(&filtered);
                                    self.auto_scroll.insert(term_id, true);
                                    return EventResult::Consumed;
                                }
                            }
                        }
                        if let Some(ch) = key_event_to_char(key) {
                            term.insert_char(ch);
                            self.auto_scroll.insert(term_id, true);
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                }
            }
            InputEvent::ImeEnabled => {
                self.ime_enabled = true;
                if self.is_focused {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ImeDisabled => {
                self.ime_enabled = false;
                self.ime_composition = None;
                if self.is_focused {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ImePreedit { text, cursor } => {
                if !self.is_focused {
                    return EventResult::Ignored;
                }
                self.ime_composition = if text.is_empty() {
                    None
                } else {
                    Some(ImeComposition::new(text.clone(), *cursor))
                };
                EventResult::Consumed
            }
            InputEvent::ImeCommit(text) => {
                self.ime_composition = None;
                if !self.is_focused {
                    return EventResult::Ignored;
                }
                if !text.is_empty() {
                    if let Some(term) = self.manager.active_terminal_mut() {
                        let term_id = term.id.clone();
                        if term.has_pty() {
                            if !term.exited {
                                let _ = term.send_pty_str(text);
                                term.grid_mut().scroll_to_bottom();
                                let _ = term.poll_pty();
                                self.auto_scroll.insert(term_id, true);
                                return EventResult::Consumed;
                            }
                        } else {
                            term.insert_str(text);
                            self.auto_scroll.insert(term_id, true);
                            return EventResult::Consumed;
                        }
                    }
                }
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{MouseButton, MouseEvent, SceneNode, ScrollEvent, Size};

    #[test]
    fn test_terminal_panel_render_and_key_input() {
        let mut panel = TerminalPanelView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 220.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for ch in "echo term_ok".chars() {
            let res = panel.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
            assert_eq!(res, EventResult::Consumed);
        }
        assert_eq!(
            panel.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(matches!(
            panel.last_action,
            Some(TerminalAction::CommandExecuted { .. })
        ));

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("term_ok"));

        // History up, left, backspace, delete, Ctrl+L
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            panel.manager.active_terminal().unwrap().input_buffer,
            "echo term_ok"
        );
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, Modifiers::none())),
            bounds,
        );
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
            bounds,
        );
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Delete, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            panel.manager.active_terminal().unwrap().input_buffer,
            "echo term_"
        );

        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('l'),
                Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );
        assert!(panel.manager.active_terminal().unwrap().lines.is_empty());
    }

    #[test]
    fn test_terminal_panel_tabs_split_and_mouse_hit_testing() {
        let mut panel = TerminalPanelView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 240.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        let targets = panel.click_targets.read().clone();

        let new_rect = targets
            .iter()
            .find(|(_, t)| *t == TerminalClickTarget::NewButton)
            .unwrap()
            .0;
        let new_center = Point::new(
            new_rect.min_x() + new_rect.width() / 2.0,
            new_rect.min_y() + new_rect.height() / 2.0,
        );
        assert_eq!(
            panel.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(new_center, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(panel.manager.tabs().len(), 2);

        scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        let targets = panel.click_targets.read().clone();
        let split_rect = targets
            .iter()
            .find(|(_, t)| *t == TerminalClickTarget::SplitButton)
            .unwrap()
            .0;
        let split_center = Point::new(
            split_rect.min_x() + split_rect.width() / 2.0,
            split_rect.min_y() + split_rect.height() / 2.0,
        );
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(split_center, MouseButton::Left)),
            bounds,
        );
        assert_eq!(panel.manager.active_tab_terminals().len(), 2);

        scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        let targets = panel.click_targets.read().clone();
        let pane_targets: Vec<(Rect, String)> = targets
            .iter()
            .filter_map(|(r, t)| match t {
                TerminalClickTarget::FocusPane(id) => Some((*r, id.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(pane_targets.len(), 2);

        // Click left pane and type
        let left_center = Point::new(
            pane_targets[0].0.min_x() + 10.0,
            pane_targets[0].0.min_y() + 10.0,
        );
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(left_center, MouseButton::Left)),
            bounds,
        );
        assert_eq!(
            panel.manager.active_terminal().unwrap().id,
            pane_targets[0].1
        );
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('a'), Modifiers::none())),
            bounds,
        );

        // Click right pane and type
        let right_center = Point::new(
            pane_targets[1].0.min_x() + 10.0,
            pane_targets[1].0.min_y() + 10.0,
        );
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(right_center, MouseButton::Left)),
            bounds,
        );
        assert_eq!(
            panel.manager.active_terminal().unwrap().id,
            pane_targets[1].1
        );
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('b'), Modifiers::none())),
            bounds,
        );
        assert_eq!(
            panel.manager.terminal(&pane_targets[0].1).unwrap().input_buffer,
            "a"
        );
        assert_eq!(
            panel.manager.terminal(&pane_targets[1].1).unwrap().input_buffer,
            "b"
        );

        // Kill active pane, then close tab 0
        let kill_rect = targets
            .iter()
            .find(|(_, t)| *t == TerminalClickTarget::KillButton)
            .unwrap()
            .0;
        let kill_center = Point::new(
            kill_rect.min_x() + kill_rect.width() / 2.0,
            kill_rect.min_y() + kill_rect.height() / 2.0,
        );
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(kill_center, MouseButton::Left)),
            bounds,
        );
        assert_eq!(panel.manager.active_tab_terminals().len(), 1);

        // Terminals are listed once: the tabs list shows, so the toolbar has no tab buttons.
        scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        assert!(!panel
            .click_targets
            .read()
            .iter()
            .any(|(_, t)| matches!(t, TerminalClickTarget::SelectTab(_))));
        assert!(panel.close_tab_and_cleanup(0));
        assert_eq!(panel.manager.tabs().len(), 1);
    }

    #[test]
    fn test_terminal_panel_scroll_wheel_and_auto_scroll() {
        let mut panel = TerminalPanelView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 140.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let term_id = {
            let term = panel.manager.active_terminal_mut().unwrap();
            for i in 0..50 {
                term.write_output(&format!("line_{:02}", i));
            }
            term.id.clone()
        };

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("line_49"));
        assert!(!scene.contains_text("line_00"));

        // Scroll up (delta_y > 0) pauses auto_scroll
        let res = panel.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 80.0), 0.0, 2000.0)),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(panel.auto_scroll.get(&term_id), Some(&false));

        let mut scrolled_scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scrolled_scene);
        assert!(scrolled_scene.contains_text("line_00"));

        // Press Enter snaps back to bottom
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(panel.auto_scroll.get(&term_id), Some(&true));
    }

    #[test]
    fn test_terminal_panel_non_finite_bounds_and_accessibility() {
        let panel = TerminalPanelView::new();
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for bad_bounds in [
            Rect::new(Point::new(f32::NAN, 0.0), Size::new(400.0, 200.0)),
            Rect::from_xywh(0.0, 0.0, f32::INFINITY, 200.0),
        ] {
            let mut scene = Scene::new();
            panel.render(bad_bounds, &theme, &font, &mut scene);
            assert!(scene.nodes().is_empty());
        }

        let max_font = FontMetrics {
            font_family: "mono".to_string(),
            font_size: f32::MAX,
            line_height: f32::MAX,
            char_width: f32::MAX,
            ascent: f32::MAX,
            descent: 0.0,
            ..FontMetrics::default_monospace()
        };
        let valid_bounds = Rect::from_xywh(0.0, 0.0, 600.0, 200.0);
        let mut scene = Scene::new();
        panel.render(valid_bounds, &theme, &max_font, &mut scene);
        assert!(scene.nodes().is_empty());

        let mut ok_scene = Scene::new();
        panel.render(valid_bounds, &theme, &font, &mut ok_scene);
        let mut clip_depth = 0isize;
        for node in ok_scene.nodes() {
            match node {
                SceneNode::PushClip(_) => clip_depth += 1,
                SceneNode::PopClip => clip_depth -= 1,
                _ => {}
            }
            assert!(clip_depth >= 0);
        }
        assert_eq!(clip_depth, 0);

        let a11y = panel.accessibility_node(valid_bounds, true);
        assert_eq!(a11y.id, "workbench.panel.terminal");
        let focused = a11y.find_focused().unwrap();
        assert!(focused.id.starts_with("terminal.pane."));
        assert_eq!(focused.role, AccessibleRole::TextInput);
    }

    #[test]
    fn test_terminal_panel_resize_before_render_mousedown_and_close_tab_cleanup() {
        let mut panel = TerminalPanelView::new();
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Render at 800px width
        let mut scene = Scene::new();
        panel.render(Rect::from_xywh(0.0, 0.0, 800.0, 240.0), &theme, &font, &mut scene);

        // Immediately resize to 400px and click NewButton at the 400px layout position without re-rendering
        let narrow_bounds = Rect::from_xywh(0.0, 0.0, 400.0, 240.0);
        let narrow_layout = panel.compute_layout(narrow_bounds, &font);
        let new_center = Point::new(
            narrow_layout.new_btn_rect.min_x() + narrow_layout.new_btn_rect.width() / 2.0,
            narrow_layout.new_btn_rect.min_y() + narrow_layout.new_btn_rect.height() / 2.0,
        );
        assert_eq!(
            panel.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(new_center, MouseButton::Left)),
                narrow_bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(panel.manager.tabs().len(), 2);

        // Split tab 1 so it has 2 panes, track their scroll state, then close tab 1 via CloseTab click
        panel.split_active_terminal();
        let tab1_pane_ids = panel.manager.tabs()[1].pane_ids.clone();
        assert_eq!(tab1_pane_ids.len(), 2);
        for pid in &tab1_pane_ids {
            panel.scroll_offsets.insert(pid.clone(), 4.0);
            panel.auto_scroll.insert(pid.clone(), false);
        }

        assert!(panel.close_tab_and_cleanup(1));
        assert_eq!(panel.manager.tabs().len(), 1);
        for pid in &tab1_pane_ids {
            assert!(!panel.scroll_offsets.contains_key(pid));
            assert!(!panel.auto_scroll.contains_key(pid));
        }
    }

    #[test]
    fn test_terminal_panel_tiny_height_ime_multichar_post_exit_and_a11y_overflow() {
        let mut panel = TerminalPanelView::new();
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Active terminal at tiny height (<= 26.0) must NOT emit "No active terminal session"
        let mut tiny_scene = Scene::new();
        panel.render(Rect::from_xywh(0.0, 0.0, 600.0, 26.0), &theme, &font, &mut tiny_scene);
        assert!(!tiny_scene.contains_text("No active terminal session"));

        // Empty manager at tiny height (< header + line_height) must also stay clipped/suppressed
        let empty_panel = TerminalPanelView::empty();
        let mut empty_tiny_scene = Scene::new();
        empty_panel.render(
            Rect::from_xywh(0.0, 0.0, 600.0, 30.0),
            &theme,
            &font,
            &mut empty_tiny_scene,
        );
        assert!(!empty_tiny_scene.contains_text("No active terminal session"));

        // Multi-char IME KeyEvent.text inserts full UTF-8 string instead of 1-char fallback
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 200.0);
        let ime_key =
            KeyEvent::new(KeyCode::Char('a'), Modifiers::none()).with_text("é🚀中".to_string());
        assert_eq!(
            panel.handle_event(&InputEvent::KeyDown(ime_key), bounds),
            EventResult::Consumed
        );
        assert_eq!(panel.manager.active_terminal().unwrap().input_buffer, "é🚀中");

        // Post-exit Ctrl+C and Ctrl+L do not mutate lines or clear "[Process exited]"
        panel.manager.active_terminal_mut().unwrap().clear_input();
        let exit_res = panel.manager.active_terminal_mut().unwrap().execute_command("exit 7");
        assert!(exit_res.exited);
        let lines_after_exit = panel.manager.active_terminal().unwrap().lines.clone();

        let ctrl_mod = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        };
        assert_eq!(
            panel.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl_mod)),
                bounds,
            ),
            EventResult::Ignored
        );
        assert_eq!(
            panel.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('l'), ctrl_mod)),
                bounds,
            ),
            EventResult::Ignored
        );
        assert_eq!(panel.manager.active_terminal().unwrap().lines, lines_after_exit);

        // Non-finite and f32::MAX overflow bounds must produce safe zero-bounds accessibility & empty scene
        for bad_bounds in [
            Rect::new(Point::new(f32::NAN, 0.0), Size::new(400.0, 200.0)),
            Rect::new(Point::new(f32::MAX, 0.0), Size::new(100.0, 200.0)),
        ] {
            let mut bad_scene = Scene::new();
            panel.render(bad_bounds, &theme, &font, &mut bad_scene);
            assert!(bad_scene.nodes().is_empty());

            let bad_a11y = panel.accessibility_node(bad_bounds, true);
            assert_eq!(bad_a11y.bounds, Rect::zero());
            assert!(bad_a11y.children.is_empty());
        }
    }

    #[test]
    fn test_terminal_panel_vt_grid_rendering_colors_styles_and_cursor() {
        use rustcode_terminal::HeadlessPtyBackend;

        let mut panel = TerminalPanelView::new();
        let backend = HeadlessPtyBackend::new(24, 80);
        backend.push_output(b"\x1b[1;4;31;44mALERT\x1b[0m \x1b[38;2;10;20;30mRGB\x1b[0m\r\n");

        {
            let term = panel.manager.active_terminal_mut().unwrap();
            term.attach_pty(Box::new(backend));
        }
        let updated = panel.poll_all_ptys();
        assert_eq!(updated.len(), 1);

        let bounds = Rect::from_xywh(0.0, 0.0, 700.0, 260.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);

        let alert_run = scene
            .glyph_runs()
            .into_iter()
            .find(|g| g.text == "ALERT")
            .expect("ALERT glyph run should be rendered from VT grid");
        assert!(alert_run.bold);
        assert!(alert_run.underline);
        assert!(alert_run.color.r > 0.7 && alert_run.color.g < 0.3);

        let rgb_run = scene
            .glyph_runs()
            .into_iter()
            .find(|g| g.text == "RGB")
            .expect("RGB glyph run should be rendered from VT grid");
        assert!((rgb_run.color.r - 10.0 / 255.0).abs() < 0.02);
        assert!((rgb_run.color.g - 20.0 / 255.0).abs() < 0.02);
        assert!((rgb_run.color.b - 30.0 / 255.0).abs() < 0.02);

        // Background quad for SGR 44 (blue) should be emitted
        assert!(scene.quads().iter().any(|q| {
            q.background
                .is_some_and(|bg| bg.b > 0.7 && bg.r < 0.25 && bg.g > 0.35 && bg.g < 0.55)
        }));

        // Cursor quad on row 1, col 0 should be emitted
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_cursor)));
    }

    #[test]
    fn test_terminal_panel_pty_key_forwarding_ctrl_c_resize_and_actions() {
        use rustcode_terminal::{HeadlessPtyBackend, TerminalSignal};

        let mut panel = TerminalPanelView::new();
        let backend = HeadlessPtyBackend::new(24, 80);
        let backend_handle = backend.clone();
        {
            let term = panel.manager.active_terminal_mut().unwrap();
            term.attach_pty(Box::new(backend));
        }

        let bounds = Rect::from_xywh(0.0, 0.0, 660.0, 240.0);
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        panel.render(bounds, &WorkbenchThemeStyles::dark_default(), &font, &mut scene);

        // Resize computes rows/cols from FontMetrics & pane Rect and propagates to PTY backend
        let resized = panel.resize_to_bounds(bounds);
        assert_eq!(resized, 1);
        let (expected_rows, expected_cols) =
            TerminalPanelView::compute_grid_size(Rect::from_xywh(0.0, 26.0, 660.0, 214.0), &font);
        assert_eq!(backend_handle.size(), (expected_rows, expected_cols));

        // Forward typed chars, ArrowUp, Enter, and Ctrl+C to PTY backend
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('h'), Modifiers::none())),
            bounds,
        );
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('i'), Modifiers::none())),
            bounds,
        );
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())),
            bounds,
        );
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('c'),
                Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );

        assert_eq!(backend_handle.written_input(), b"hi\x1b[A\r\x03");
        assert_eq!(backend_handle.signals(), vec![TerminalSignal::Interrupt]);

        // send_text_to_terminal routes to send_pty_str when PTY is attached
        let first_id = panel.manager.active_terminal().unwrap().id.clone();
        panel.send_text_to_terminal(&first_id, "pwd", true).unwrap();
        assert!(backend_handle.written_input().ends_with(b"pwd\r"));

        // Action helpers: new_terminal, split_terminal, switch_tab, clear_active, close_terminal
        let second_id = panel.new_terminal();
        assert_eq!(panel.manager.tabs().len(), 2);
        assert!(panel.switch_tab(0));
        assert_eq!(panel.manager.active_terminal().unwrap().id, first_id);
        assert!(panel.clear_active());
        let split_id = panel.split_terminal();
        assert_eq!(panel.manager.active_tab_terminals().len(), 2);
        assert_eq!(panel.close_terminal(), Some(split_id));
        assert!(panel.switch_tab(1));
        assert_eq!(panel.close_terminal(), Some(second_id));
    }

    #[test]
    fn test_pty_mode_and_spawner_wire_all_terminal_creation_paths() {
        use rustcode_terminal::pty::{HeadlessPtyBackend, PtyBackend};
        use std::collections::BTreeMap;
        use std::path::Path;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingHeadlessSpawner {
            spawns: AtomicUsize,
            label: Option<String>,
        }

        impl PtySpawner for CountingHeadlessSpawner {
            fn spawn_pty(
                &self,
                _shell: Option<&str>,
                _cwd: &Path,
                _env: &BTreeMap<String, String>,
                rows: u16,
                cols: u16,
            ) -> Result<Box<dyn PtyBackend>, String> {
                self.spawns.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(HeadlessPtyBackend::new(rows, cols).with_echo(true)))
            }

            fn label(&self) -> Option<String> {
                self.label.clone()
            }
        }

        // Default TerminalPanelView stays headless for deterministic unit tests
        let headless = TerminalPanelView::new();
        assert!(!headless.should_spawn_pty());
        assert!(!headless.manager.active_terminal().unwrap().has_pty());

        // Installing a PtySpawner clears the untouched placeholder and spawns real PTYs
        let spawner = Arc::new(CountingHeadlessSpawner {
            spawns: AtomicUsize::new(0),
            label: None,
        });
        let mut panel = TerminalPanelView::new();
        panel.set_pty_spawner(Some(spawner.clone()));
        assert!(panel.should_spawn_pty());
        assert_eq!(panel.manager.terminal_count(), 0);

        let default_id = panel.ensure_default_terminal(Some(PathBuf::from(".")));
        assert!(panel.manager.terminal(&default_id).unwrap().has_pty());
        assert_eq!(spawner.spawns.load(Ordering::SeqCst), 1);

        // create_terminal and split_active_terminal both attach PTYs through the spawner
        let second_id = panel.create_terminal(Some("custom"), None, None);
        assert!(panel.manager.terminal(&second_id).unwrap().has_pty());
        assert_eq!(spawner.spawns.load(Ordering::SeqCst), 2);

        let split_id = panel.split_active_terminal();
        assert!(panel.manager.terminal(&split_id).unwrap().has_pty());
        assert_eq!(spawner.spawns.load(Ordering::SeqCst), 3);

        // RemotePtySpawner installed directly on manager (with label) also activates PTY wiring
        let remote_spawner = Arc::new(CountingHeadlessSpawner {
            spawns: AtomicUsize::new(0),
            label: Some("SSH: devbox".to_string()),
        });
        let mut remote_panel = TerminalPanelView::new();
        remote_panel
            .manager
            .set_pty_spawner(Some(remote_spawner.clone()));
        assert!(remote_panel.should_spawn_pty());
        // Calling ensure_default_terminal upgrades the untouched initial placeholder to a PTY
        let upgraded_id = remote_panel.ensure_default_terminal(Some(PathBuf::from("/remote")));
        assert!(remote_panel.manager.terminal(&upgraded_id).unwrap().has_pty());
        assert_eq!(remote_spawner.spawns.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_terminal_panel_maps_all_16_theme_ansi_colors() {
        let mut theme = WorkbenchThemeStyles::dark_default();
        theme.terminal.ansi_red = Rgba::from_hex("#e06c75").unwrap();
        theme.terminal.ansi_bright_cyan = Rgba::from_hex("#56b6c2").unwrap();
        theme.terminal.foreground = Rgba::from_hex("#abb2bf").unwrap();
        theme.terminal.background = Rgba::from_hex("#282c34").unwrap();

        // Standard red (index 1) and bright cyan (index 14) map directly to theme palette.
        assert_eq!(
            resolve_terminal_theme_color([205, 49, 49, 255], false, &theme),
            theme.terminal.ansi_red
        );
        assert_eq!(
            resolve_terminal_theme_color([41, 184, 219, 255], false, &theme),
            theme.terminal.ansi_bright_cyan
        );
        // Default foreground and background map to theme.terminal.{foreground,background}.
        assert_eq!(
            resolve_terminal_theme_color([212, 212, 212, 255], false, &theme),
            theme.terminal.foreground
        );
        assert_eq!(
            resolve_terminal_theme_color([30, 30, 30, 255], true, &theme),
            theme.terminal.background
        );

        // Verify all 16 standard ANSI palette entries round-trip through resolve_terminal_theme_color.
        let palette = theme.terminal.ansi_palette();
        let default_vt_rgb: [[u8; 4]; 16] = [
            [0, 0, 0, 255],
            [205, 49, 49, 255],
            [13, 188, 121, 255],
            [229, 229, 16, 255],
            [36, 114, 200, 255],
            [188, 63, 188, 255],
            [17, 168, 205, 255],
            [229, 229, 229, 255],
            [102, 102, 102, 255],
            [241, 76, 76, 255],
            [35, 209, 139, 255],
            [245, 245, 67, 255],
            [59, 142, 234, 255],
            [214, 112, 214, 255],
            [41, 184, 219, 255],
            [255, 255, 255, 255],
        ];
        for (idx, rgba) in default_vt_rgb.iter().enumerate() {
            assert_eq!(
                resolve_terminal_theme_color(*rgba, false, &theme),
                palette[idx],
                "ANSI index {} mismatch",
                idx
            );
        }
    }

    #[test]
    fn test_shell_integration_decorations_sticky_scroll_and_command_navigation() {
        use rustcode_terminal::{CommandDecorationState, HeadlessPtyBackend};

        let mut panel = TerminalPanelView::new();
        let backend = HeadlessPtyBackend::new(6, 60);
        let stream = concat!(
            "\x1b]633;A\x07$ \x1b]633;B\x07\x1b]633;E;echo first\x07\x1b]633;C\x07first_out\r\n\x1b]633;D;0\x07",
            "\x1b]633;A\x07$ \x1b]633;B\x07\x1b]633;E;cargo build\x07\x1b]633;C\x07",
            "l1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7\r\nl8\r\n",
            "error: no such command: `biuld`\r\nDid you mean `build`?\r\n",
            "\x1b]633;D;101\x07",
            "\x1b]633;A\x07$ \x1b]633;B\x07",
        );
        backend.push_output(stream.as_bytes());
        {
            let term = panel.manager.active_terminal_mut().unwrap();
            term.resize(6, 60).unwrap();
            term.attach_pty(Box::new(backend));
        }
        panel.poll_all_ptys();

        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 140.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Scroll mid-way through cargo build output -> sticky scroll pins `cargo build`
        let tid = panel.manager.active_terminal().unwrap().id.clone();
        panel.scroll_terminal_to_abs_line(&tid, 4);
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("cargo build"), "sticky scroll header should render active command");

        // Click sticky scroll jumps back to prompt start line
        let sticky_target = panel
            .click_targets
            .read()
            .iter()
            .find(|(_, t)| matches!(t, TerminalClickTarget::StickyScrollJump { .. }))
            .cloned()
            .expect("sticky scroll click target");
        let sc = Point::new(
            sticky_target.0.min_x() + 20.0,
            sticky_target.0.min_y() + 6.0,
        );
        assert_eq!(
            panel.handle_event(&InputEvent::MouseDown(MouseEvent::new(sc, MouseButton::Left)), bounds),
            EventResult::Consumed
        );
        let top_after_jump = panel.manager.terminal(&tid).unwrap().grid().viewport_top_abs_line();
        assert_eq!(top_after_jump, 1);

        // Render at top -> both pass (line 0) and fail (line 1) command decorations are visible
        panel.scroll_terminal_to_abs_line(&tid, 0);
        let mut top_scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut top_scene);
        let decs = panel.visible_command_decorations();
        assert!(decs.iter().any(|d| d.state == CommandDecorationState::Success && d.exit_code == Some(0)));
        assert!(decs.iter().any(|d| d.state == CommandDecorationState::Error && d.exit_code == Some(101) && d.tooltip.contains("101")));

        // Ctrl+Up / Ctrl+Down command navigation + Ctrl+Shift+Up selection
        let ctrl = Modifiers { ctrl: true, shift: false, alt: false, meta: false };
        let ctrl_shift = Modifiers { ctrl: true, shift: true, alt: false, meta: false };
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, ctrl)), bounds);
        let jumped = panel.navigate_next_command();
        assert!(jumped.is_some());
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, ctrl_shift)), bounds);
        assert!(panel.get_selected_text(None).is_some());
    }

    #[test]
    fn test_quick_fixes_and_inline_suggest_workflow() {
        use rustcode_terminal::HeadlessPtyBackend;

        let mut panel = TerminalPanelView::new();
        let backend = HeadlessPtyBackend::new(12, 80);
        let handle = backend.clone();
        let fail_stream = concat!(
            "\x1b]633;A\x07$ \x1b]633;B\x07\x1b]633;E;git push\x07\x1b]633;C\x07",
            "fatal: The current branch feat/x has no upstream branch.\r\n",
            "    git push --set-upstream origin feat/x\r\n",
            "\x1b]633;D;128\x07",
        );
        backend.push_output(fail_stream.as_bytes());
        panel.manager.active_terminal_mut().unwrap().attach_pty(Box::new(backend));
        panel.poll_all_ptys();

        let bounds = Rect::from_xywh(0.0, 0.0, 640.0, 240.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Ctrl+. opens quick-fix menu, Enter applies fix to PTY stdin
        let ctrl = Modifiers { ctrl: true, shift: false, alt: false, meta: false };
        assert_eq!(
            panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('.'), ctrl)), bounds),
            EventResult::Consumed
        );
        assert!(panel.quick_fix_menu.open);
        let mut qf_scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut qf_scene);
        assert!(qf_scene.contains_text("Quick Fixes"));

        assert_eq!(
            panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())), bounds),
            EventResult::Consumed
        );
        assert!(!panel.quick_fix_menu.open);
        let sent = String::from_utf8_lossy(&handle.written_input()).to_string();
        assert!(sent.contains("git push --set-upstream origin feat/x\r"));
        assert!(panel
            .take_pending_events()
            .iter()
            .any(|e| matches!(e, TerminalPanelEvent::QuickFixApplied { .. })));

        // Inline suggest popup in headless prompt mode with history + workspace paths
        let mut hpanel = TerminalPanelView::new();
        hpanel.workspace_paths = vec!["src/main.rs".to_string(), "src/lib.rs".to_string()];
        hpanel.manager.active_terminal_mut().unwrap().command_history =
            vec!["cargo clippy --all-targets".to_string()];
        hpanel.manager.active_terminal_mut().unwrap().insert_str("car");
        assert_eq!(
            hpanel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Space, ctrl)), bounds),
            EventResult::Consumed
        );
        assert!(hpanel.suggest.visible);
        let mut s_scene = Scene::new();
        hpanel.render(bounds, &theme, &font, &mut s_scene);
        assert!(s_scene.contains_text("cargo clippy --all-targets"));
        hpanel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none())), bounds);
        assert_eq!(
            hpanel.manager.active_terminal().unwrap().input_buffer,
            "cargo clippy --all-targets"
        );
    }

    #[test]
    fn test_selection_clipboard_ctrl_c_and_bracketed_paste() {
        use rustcode_platform::render::MouseMoveEvent;
        use rustcode_terminal::HeadlessPtyBackend;

        let mut panel = TerminalPanelView::new();
        let backend = HeadlessPtyBackend::new(10, 60);
        let handle = backend.clone();
        backend.push_output(b"\x1b[?2004halpha beta_word gamma\r\nsecond line here\r\n");
        panel.manager.active_terminal_mut().unwrap().attach_pty(Box::new(backend));
        panel.poll_all_ptys();

        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 220.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);

        // Double-click inside `beta_word` (row 0, col ~8)
        let word_pt = Point::new(10.0 + 8.0 * font.char_width + 1.0, 26.0 + 4.0 + 2.0);
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(word_pt, MouseButton::Left).with_click_count(2)),
            bounds,
        );
        assert_eq!(panel.get_selected_text(None).as_deref(), Some("beta_word"));

        // Ctrl+C copies selection WITHOUT sending SIGINT (\x03)
        let ctrl = Modifiers { ctrl: true, shift: false, alt: false, meta: false };
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl)), bounds);
        assert_eq!(panel.last_copied_text.as_deref(), Some("beta_word"));
        assert!(handle.signals().is_empty(), "Ctrl+C with selection must not send SIGINT");
        assert!(panel.get_selected_text(None).is_none());

        // Second Ctrl+C with empty selection sends SIGINT (\x03)
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl)), bounds);
        assert_eq!(handle.signals(), vec![TerminalSignal::Interrupt]);

        // Triple-click selects whole line; Ctrl+Shift+C copies without clearing or SIGINT
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(word_pt, MouseButton::Left).with_click_count(3)),
            bounds,
        );
        assert_eq!(
            panel.get_selected_text(None).as_deref(),
            Some("alpha beta_word gamma")
        );
        let ctrl_shift = Modifiers { ctrl: true, shift: true, alt: false, meta: false };
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl_shift)), bounds);
        assert_eq!(handle.signals().len(), 1);
        assert_eq!(
            panel.last_copied_text.as_deref(),
            Some("alpha beta_word gamma")
        );

        // Alt+drag rectangular selection across rows 0..=1, cols 0..5
        let alt = Modifiers { ctrl: false, shift: false, alt: true, meta: false };
        let p0 = Point::new(10.0 + 0.1, 26.0 + 4.0 + 1.0);
        let p1 = Point::new(10.0 + 5.0 * font.char_width + 0.1, 26.0 + 4.0 + font.line_height + 1.0);
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(p0, MouseButton::Left).with_modifiers(alt)),
            bounds,
        );
        panel.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: p1 }), bounds);
        panel.handle_event(&InputEvent::MouseUp(MouseEvent::new(p1, MouseButton::Left)), bounds);
        assert_eq!(panel.get_selected_text(None).as_deref(), Some("alpha\nsecon"));

        // Ctrl+Shift+V requests paste; paste_text wraps with DECSET 2004 bracketed paste markers
        panel.take_pending_events();
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('v'), ctrl_shift)), bounds);
        assert!(panel
            .take_pending_events()
            .iter()
            .any(|e| matches!(e, TerminalPanelEvent::RequestPaste { .. })));

        let _ = handle.take_written_input();
        panel.paste_text("line1\nline2").unwrap();
        assert_eq!(handle.written_input(), b"\x1b[200~line1\nline2\x1b[201~");
    }

    #[test]
    fn test_find_in_terminal_and_hyperlinks_and_tui_modes() {
        use rustcode_platform::render::MouseMoveEvent;
        use rustcode_terminal::HeadlessPtyBackend;

        let mut panel = TerminalPanelView::new();
        let backend = HeadlessPtyBackend::new(10, 80);
        let handle = backend.clone();
        backend.push_output(
            b"Error Foo foo foobar at src/lib.rs:14:2\r\nVisit https://rust-lang.org/learn.\r\n\x1b]8;id=l1;https://example.com\x07link\x1b]8;;\x07\r\n",
        );
        panel.manager.active_terminal_mut().unwrap().attach_pty(Box::new(backend));
        panel.poll_all_ptys();

        let bounds = Rect::from_xywh(0.0, 0.0, 720.0, 240.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);

        // Ctrl+F opens Find bar, types `foo`, checks case/whole-word/regex modes
        let ctrl = Modifiers { ctrl: true, shift: false, alt: false, meta: false };
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('f'), ctrl)), bounds);
        assert!(panel.find.open);
        for ch in "foo".chars() {
            panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())), bounds);
        }
        assert_eq!(panel.find.matches.len(), 3);
        let alt = Modifiers { ctrl: false, shift: false, alt: true, meta: false };
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), alt)), bounds);
        assert_eq!(panel.find.matches.len(), 2);
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('w'), alt)), bounds);
        assert_eq!(panel.find.matches.len(), 1);
        // Regex mode
        panel.find.options.whole_word = false;
        panel.find.options.regex = true;
        panel.find.query = r"lib\.rs:\d+:\d+".to_string();
        panel.recompute_find_matches();
        assert_eq!(panel.find.matches.len(), 1);
        let mut find_scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut find_scene);
        assert!(find_scene.contains_text("1/1"));
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())), bounds);
        assert!(!panel.find.open);

        // Hover and Ctrl+Click file:line:col link (row 0, col 26 -> `src/lib.rs:14:2`)
        let file_pt = Point::new(10.0 + 26.0 * font.char_width + 1.0, 26.0 + 4.0 + 2.0);
        panel.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: file_pt }), bounds);
        assert!(panel.hovered_link.is_some());
        assert_eq!(panel.cursor_shape_at(file_pt, bounds), CursorShape::Pointer);
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(file_pt, MouseButton::Left).with_modifiers(ctrl)),
            bounds,
        );
        let evs = panel.take_pending_events();
        assert!(evs.iter().any(|e| matches!(
            e,
            TerminalPanelEvent::OpenFileLink { path, line: Some(14), column: Some(2) } if path == "src/lib.rs"
        )));

        // Ctrl+Click OSC 8 link (row 2, col 1 -> `https://example.com`)
        let osc8_pt = Point::new(10.0 + 1.0 * font.char_width + 1.0, 26.0 + 4.0 + 2.0 * font.line_height + 2.0);
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(osc8_pt, MouseButton::Left).with_modifiers(ctrl)),
            bounds,
        );
        assert!(panel.take_pending_events().iter().any(|e| matches!(
            e,
            TerminalPanelEvent::OpenUrl { url } if url == "https://example.com"
        )));

        // Enable DECCKM + SGR mouse mode and verify Alt+x, F12, Shift+Tab, ArrowUp, Ctrl+Right, mouse press/wheel
        handle.push_output(b"\x1b[?1h\x1b[?1000h\x1b[?1006h");
        panel.poll_all_ptys();
        let _ = handle.take_written_input();
        let shift = Modifiers { ctrl: false, shift: true, alt: false, meta: false };
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())), bounds);
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, ctrl)), bounds);
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, shift)), bounds);
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('x'), alt)), bounds);
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::F12, Modifiers::none())), bounds);
        assert_eq!(handle.take_written_input(), b"\x1bOA\x1b[1;5C\x1b[Z\x1bx\x1b[24~");

        // Send Insert via send_terminal_key
        panel.send_terminal_key(TerminalKey::Insert, TerminalKeyModifiers::none()).unwrap();
        assert_eq!(handle.take_written_input(), b"\x1b[2~");

        // Mouse press + release + wheel encoded as SGR 1006
        let cell_pt = Point::new(10.0 + 3.0 * font.char_width + 1.0, 26.0 + 4.0 + font.line_height + 2.0);
        panel.handle_event(&InputEvent::MouseDown(MouseEvent::new(cell_pt, MouseButton::Left)), bounds);
        panel.handle_event(&InputEvent::MouseUp(MouseEvent::new(cell_pt, MouseButton::Left)), bounds);
        panel.handle_event(&InputEvent::ScrollWheel(ScrollEvent::new(cell_pt, 0.0, 20.0)), bounds);
        assert_eq!(
            handle.take_written_input(),
            b"\x1b[<0;4;2M\x1b[<0;4;2m\x1b[<64;4;2M"
        );
    }

    /// Hand-test note P7: with one terminal there is no list; the toolbar shows its icon and name.
    #[test]
    fn single_terminal_shows_its_icon_and_name_in_the_toolbar() {
        let mut panel = TerminalPanelView::new();
        assert!(!panel.tabs_sidebar_visible());
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 260.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        let title = panel.manager.active_terminal().unwrap().display_title().to_string();
        let terminal_icon = rustcode_platform::render::codicon("terminal").unwrap().to_string();
        let header_runs: Vec<_> = scene
            .glyph_runs()
            .into_iter()
            .filter(|r| r.origin.y < 26.0)
            .collect();
        assert!(header_runs.iter().any(|r| r.text == terminal_icon));
        assert!(header_runs.iter().any(|r| r.text.trim() == title));
        assert!(!header_runs.iter().any(|r| r.text.starts_with("1:")));
        let targets = panel.click_targets.read();
        assert_eq!(
            targets
                .iter()
                .filter(|(_, t)| matches!(t, TerminalClickTarget::SelectTab(_)))
                .count(),
            1
        );
        assert!(!targets
            .iter()
            .any(|(r, t)| matches!(t, TerminalClickTarget::CloseTab(_)) && r.width() > 0.0));
        drop(targets);
        panel.create_terminal(Some("sh"), None, None);
        assert!(panel.tabs_sidebar_visible());
    }

    #[test]
    fn tabs_list_cuts_long_titles_and_shows_actions_on_the_selected_row() {
        let mut panel = TerminalPanelView::new();
        let first = panel.create_terminal(Some("sh"), None, None);
        let second = panel.create_terminal(Some("sh"), None, None);
        let long_title = "a terminal title far too long to fit beside the row actions";
        panel.rename_terminal(&first, Some(long_title.to_string()));
        panel.manager.set_active_terminal(&second);
        assert!(panel.tabs_sidebar_visible());

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 260.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);

        // The list row's long title ends in "..." instead of running under the buttons.
        assert!(!scene.contains_text(long_title));
        assert!(scene.contains_text("a terminal"));
        // Rows show the terminal codicon, not a text stand-in such as `>_`.
        let terminal_icon = rustcode_platform::render::codicon("terminal").unwrap().to_string();
        assert!(scene.glyph_runs().iter().any(|r| r.text == terminal_icon));
        assert!(!scene.contains_text(">_"));
        // With the list showing, the toolbar lists no terminals.
        assert!(!panel
            .click_targets
            .read()
            .iter()
            .any(|(_, t)| matches!(t, TerminalClickTarget::SelectTab(_))));
        assert!(scene.contains_text("..."));
        // Only the selected row carries the inline actions.
        let targets = panel.click_targets.read();
        let kill_targets: Vec<&String> = targets
            .iter()
            .filter_map(|(_, t)| match t {
                TerminalClickTarget::SidebarKillTerminal(id) => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(kill_targets, vec![&second]);
    }

    #[test]
    fn terminal_is_open_ignores_the_startup_placeholder() {
        let mut panel = TerminalPanelView::new();
        panel.pty_mode = true;
        // Only the placeholder that stands in until a shell starts: no terminal yet.
        assert_eq!(panel.manager.terminals().len(), 1);
        assert!(!panel.has_open_terminal());
        panel.pty_mode = false;
        assert!(panel.has_open_terminal());
        assert!(!TerminalPanelView::empty().has_open_terminal());
    }

    fn target_center(panel: &TerminalPanelView, want: &TerminalClickTarget) -> Point {
        let rect = panel
            .click_targets
            .read()
            .iter()
            .find(|(_, t)| t == want)
            .map(|(r, _)| *r)
            .unwrap_or_else(|| panic!("no {want:?} target"));
        Point::new(
            rect.min_x() + rect.width() / 2.0,
            rect.min_y() + rect.height() / 2.0,
        )
    }

    /// Hand-test note P7: in the panel the toolbar sits in the panel title bar, not a row of its own.
    #[test]
    fn panel_hosted_toolbar_sits_in_the_title_bar_and_gives_the_terminal_its_full_height() {
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        // The panel's title bar is the 26 px row above the terminal's bounds.
        let bounds = Rect::from_xywh(0.0, 526.0, 900.0, 214.0);
        let slot = TerminalTitleBarSlot {
            height: 26.0,
            min_x: 300.0,
            max_x: 846.0,
            hover: None,
        };

        let mut own_row = TerminalPanelView::new();
        let own_rows = own_row.compute_layout(bounds, &font).pane_area_rect.height();
        own_row.resize_to_bounds(bounds);
        let mut panel = TerminalPanelView::new();
        panel.set_title_bar_slot(Some(slot));
        let layout = panel.compute_layout(bounds, &font);
        assert_eq!(layout.body_rect, bounds);
        assert_eq!(layout.pane_area_rect.min_y(), bounds.min_y());
        assert_eq!(layout.pane_area_rect.height(), own_rows + 26.0);
        assert_eq!(layout.header_rect.max_y(), bounds.min_y());
        for btn in [
            layout.new_btn_rect,
            layout.profile_btn_rect,
            layout.split_btn_rect,
            layout.kill_btn_rect,
            layout.more_btn_rect,
        ] {
            assert!(btn.max_y() <= bounds.min_y() && btn.min_y() >= bounds.min_y() - 26.0);
            assert!(btn.min_x() >= slot.min_x && btn.max_x() <= slot.max_x);
        }
        // Order as in VS Code: + v split trash ..., right-aligned before the panel's own actions.
        assert!(layout.new_btn_rect.max_x() <= layout.profile_btn_rect.min_x());
        assert!(layout.profile_btn_rect.max_x() <= layout.split_btn_rect.min_x());
        assert!(layout.split_btn_rect.max_x() <= layout.kill_btn_rect.min_x());
        assert!(layout.kill_btn_rect.max_x() <= layout.more_btn_rect.min_x());
        assert!(layout.more_btn_rect.max_x() > slot.max_x - 10.0);
        // With one terminal its icon and name sit just left of `+`.
        let (_, label_rect, _) = layout.tab_rects[0];
        assert!(label_rect.max_x() <= layout.new_btn_rect.min_x());
        assert!(label_rect.min_x() >= slot.min_x);
        // The grid gets the row back.
        panel.resize_to_bounds(bounds);
        assert!(
            panel.manager.active_terminal().unwrap().rows
                > own_row.manager.active_terminal().unwrap().rows
        );

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        let title = panel.manager.active_terminal().unwrap().display_title().to_string();
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.trim() == title && r.origin.y < bounds.min_y()));
        let ellipsis = rustcode_platform::render::codicon("ellipsis").unwrap().to_string();
        assert!(scene.glyph_runs().iter().any(|r| r.text == ellipsis));
        assert!(!scene
            .glyph_runs()
            .iter()
            .any(|r| r.text == rustcode_platform::render::codicon("clear-all").unwrap().to_string()));

        // `+` in the title bar is clicked through the terminal's own bounds.
        let new_pt = target_center(&panel, &TerminalClickTarget::NewButton);
        assert!(new_pt.y < bounds.min_y());
        assert_eq!(
            panel.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(new_pt, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(panel.manager.tabs().len(), 2);
        // Clicks elsewhere above the terminal are not its business.
        assert_eq!(
            panel.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(
                    Point::new(100.0, bounds.min_y() - 10.0),
                    MouseButton::Left
                )),
                bounds,
            ),
            EventResult::Ignored
        );
    }

    #[test]
    fn toolbar_more_menu_clears_the_terminal_and_toggles_the_tabs_list() {
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 260.0);
        let mut panel = TerminalPanelView::new();
        panel.manager.active_terminal_mut().unwrap().write_output("some output\n");
        let click = |panel: &mut TerminalPanelView, pt: Point| {
            panel.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(pt, MouseButton::Left)),
                bounds,
            )
        };

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        let more = target_center(&panel, &TerminalClickTarget::MoreActionsButton);
        click(&mut panel, more);
        assert!(panel.more_menu_open);
        scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Clear Terminal"));
        assert!(scene.contains_text("Show Tabs"));
        let clear = target_center(&panel, &TerminalClickTarget::ClearButton);
        click(&mut panel, clear);
        assert!(!panel.more_menu_open);
        assert!(matches!(
            panel.last_action,
            Some(TerminalAction::ClearTerminal { .. })
        ));

        // Show Tabs turns the list on even with one terminal.
        assert!(!panel.tabs_sidebar_visible());
        scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        click(&mut panel, more);
        scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        let show_tabs = target_center(&panel, &TerminalClickTarget::ToggleTabsSidebar);
        click(&mut panel, show_tabs);
        assert!(panel.tabs_sidebar_visible());

        // Escape or a click elsewhere closes the menu.
        panel.more_menu_open = true;
        let escape = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
        assert!(panel.dismiss_profile_dropdown_for(&escape));
        assert!(!panel.more_menu_open);
        panel.more_menu_open = true;
        let away = InputEvent::MouseDown(MouseEvent::new(
            Point::new(20.0, 200.0),
            MouseButton::Left,
        ));
        assert!(!panel.dismiss_profile_dropdown_for(&away));
        assert!(!panel.more_menu_open);
    }

    #[test]
    fn shell_list_closes_on_escape_and_on_clicks_outside_it() {
        let mut panel = TerminalPanelView::new();
        let button = Rect::from_xywh(300.0, 0.0, 20.0, 20.0);
        let row = Rect::from_xywh(100.0, 22.0, 220.0, 24.0);
        *panel.click_targets.write() = vec![
            (button, TerminalClickTarget::ProfileDropdownButton),
            (row, TerminalClickTarget::SelectProfile("bash".into())),
        ];
        let escape = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
        let click =
            |x, y| InputEvent::MouseDown(MouseEvent::new(Point::new(x, y), MouseButton::Left));

        // Closed: nothing is used up.
        assert!(!panel.dismiss_profile_dropdown_for(&escape));

        panel.profile_dropdown.open = true;
        assert!(panel.dismiss_profile_dropdown_for(&escape));
        assert!(!panel.profile_dropdown.open);

        // Clicks on the list or its button are left to the list; others close it and go on.
        panel.profile_dropdown.open = true;
        assert!(!panel.dismiss_profile_dropdown_for(&click(150.0, 30.0)));
        assert!(panel.profile_dropdown.open);
        assert!(!panel.dismiss_profile_dropdown_for(&click(305.0, 5.0)));
        assert!(panel.profile_dropdown.open);
        assert!(!panel.dismiss_profile_dropdown_for(&click(50.0, 200.0)));
        assert!(!panel.profile_dropdown.open);

        // Another shortcut (such as Run Task) closes it too and is not swallowed.
        panel.profile_dropdown.open = true;
        let other = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('b'), Modifiers::none()));
        assert!(!panel.dismiss_profile_dropdown_for(&other));
        assert!(!panel.profile_dropdown.open);
    }

    #[test]
    fn new_terminal_opens_the_profile_marked_default() {
        let mut panel = TerminalPanelView::new();
        panel.profile_registry = TerminalProfileRegistry::detect_for_platform_with_probe(
            rustcode_terminal::profiles::TerminalProfilePlatform::Windows,
            |key| (key == "COMSPEC").then(|| r"C:\Windows\system32\cmd.exe".to_string()),
            |candidate| {
                candidate == r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
                    || candidate == r"C:\Windows\system32\cmd.exe"
            },
        );
        let default = panel.default_profile().expect("default profile").clone();
        assert_eq!(default.name, "PowerShell");

        // `+` and Terminal: New Terminal start the shell the dropdown marks "(default)".
        let id = panel.create_terminal(Some("sh"), None, None);
        assert_eq!(panel.manager.terminal(&id).unwrap().shell, default.path);

        // Picking another default in settings moves both together.
        panel.configure_profiles_from_json(None, Some("Command Prompt".to_string()));
        let id = panel.create_terminal(Some("sh"), None, None);
        assert_eq!(
            panel.manager.terminal(&id).unwrap().shell,
            r"C:\Windows\system32\cmd.exe"
        );

        // The legacy `terminal.integrated.shell.<os>` setting still wins when set.
        panel.default_shell = Some("/bin/sh".to_string());
        let id = panel.create_terminal(Some("sh"), None, None);
        assert_eq!(panel.manager.terminal(&id).unwrap().shell, "/bin/sh");
    }

    #[test]
    fn test_profiles_sidebar_resizable_splits_editor_area_and_stale_env() {
        use rustcode_ext_host::env::{EnvVarMutator, EnvVarMutatorOptions, EnvVarMutatorType};
        use rustcode_platform::render::MouseMoveEvent;

        let mut panel = TerminalPanelView::new();
        let env_mgr = Arc::new(ExtHostEnvVarManager::new());
        panel.set_env_var_manager(Some(env_mgr.clone()));

        // Configure custom profile and verify spawn applies icon/color/name
        let profiles_json = serde_json::json!({
            "Custom Shell": {
                "path": "sh",
                "args": ["-i"],
                "icon": "beaker",
                "color": "terminal.ansiGreen",
                "overrideName": true
            }
        });
        panel.configure_profiles_from_json(Some(&profiles_json), Some("Custom Shell".to_string()));
        let prof_tid = panel.create_terminal_from_profile("Custom Shell", None).unwrap();
        let pt = panel.manager.terminal(&prof_tid).unwrap();
        assert_eq!(pt.icon.as_deref(), Some("beaker"));
        assert_eq!(pt.color.as_deref(), Some("terminal.ansiGreen"));
        assert_eq!(pt.display_title(), "Custom Shell");

        // Mutating extension env makes existing terminal stale; relaunch clears badge
        env_mgr.upsert_mutator(
            "ext.env",
            None,
            true,
            EnvVarMutator {
                variable: "DEMO_VAR".to_string(),
                mutator_type: EnvVarMutatorType::Replace,
                value: "42".to_string(),
                options: EnvVarMutatorOptions::default(),
            },
        );
        let badge = panel.stale_env_badge(&prof_tid).expect("stale env badge");
        assert!(badge.affected_variables.contains(&"DEMO_VAR".to_string()));
        panel.relaunch_terminal_with_fresh_env(&prof_tid).unwrap();
        assert!(panel.stale_env_badge(&prof_tid).is_none());

        // Right-side Terminal Tabs sidebar shows automatically with >1 terminal
        assert!(panel.tabs_sidebar_visible());
        panel.split_active_terminal();
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 260.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);

        // Drag horizontal split divider to ~70%
        let div_rect = panel
            .click_targets
            .read()
            .iter()
            .find(|(_, t)| matches!(t, TerminalClickTarget::SplitDivider { .. }))
            .unwrap()
            .0;
        let div_center = Point::new(div_rect.min_x() + div_rect.width() * 0.5, div_rect.min_y() + 40.0);
        assert_eq!(panel.cursor_shape_at(div_center, bounds), CursorShape::ColResize);
        panel.handle_event(&InputEvent::MouseDown(MouseEvent::new(div_center, MouseButton::Left)), bounds);
        let pane_area_w = 900.0 - panel.tabs_sidebar.width;
        let drag_to = Point::new(pane_area_w * 0.7, div_center.y);
        panel.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: drag_to }), bounds);
        panel.handle_event(&InputEvent::MouseUp(MouseEvent::new(drag_to, MouseButton::Left)), bounds);
        let ratio0 = panel.manager.active_tab().unwrap().normalized_ratios()[0];
        assert!((ratio0 - 0.7).abs() < 0.05, "ratio0={ratio0}");

        // Inline rename via sidebar state
        panel.tabs_sidebar.begin_rename(prof_tid.clone(), "Old".to_string());
        for _ in 0..3 {
            panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())), bounds);
        }
        for ch in "API".chars() {
            panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())), bounds);
        }
        panel.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())), bounds);
        assert_eq!(panel.manager.terminal(&prof_tid).unwrap().display_title(), "API");

        // Move terminal to editor area, render standalone editor terminal, and move back
        assert!(panel.move_terminal_to_editor(&prof_tid));
        assert_eq!(panel.editor_terminal_descriptors().len(), 1);
        let mut ed_scene = Scene::new();
        assert!(panel.render_editor_terminal(&prof_tid, bounds, true, &theme, &font, &mut ed_scene));
        assert!(!ed_scene.nodes().is_empty());
        assert!(panel.move_terminal_to_panel(&prof_tid));
        assert!(panel.editor_terminal_descriptors().is_empty());

        // Toggle tabs sidebar off
        assert!(!panel.toggle_tabs_sidebar());

        // Windows & case-insensitive `file://` OSC 8 URI normalization
        assert_eq!(
            normalize_file_uri_to_path("file:///C:/Users/dev/my%20file.rs").as_deref(),
            Some("C:/Users/dev/my file.rs")
        );
        assert_eq!(
            normalize_file_uri_to_path("FILE://localhost/D:/work/app.rs").as_deref(),
            Some("D:/work/app.rs")
        );
        assert_eq!(
            normalize_file_uri_to_path("file:///workspace/src/main.rs").as_deref(),
            Some("/workspace/src/main.rs")
        );
        assert_eq!(normalize_file_uri_to_path("https://example.com"), None);
    }

    #[test]
    fn inline_rename_ignored_and_cancelled_when_tabs_sidebar_hidden() {
        let mut panel = TerminalPanelView::empty();
        let (tid, pty) = panel.create_extension_pty_terminal("ext-1", "bash", Some(24), Some(80));
        panel.manager.set_active_terminal(&tid);
        panel.is_focused = true;
        let wide_bounds = Rect::from_xywh(0.0, 0.0, 900.0, 260.0);
        let narrow_bounds = Rect::from_xywh(0.0, 0.0, 300.0, 260.0);

        // Single terminal (default hideCondition = SingleTerminal): sidebar stays hidden even
        // when begin_rename is called directly, and typed keys cancel rename and reach the PTY.
        panel.tabs_sidebar.begin_rename(tid.clone(), "bash".to_string());
        assert!(!panel.tabs_sidebar_visible());
        assert!(!panel.tabs_sidebar_rendered(wide_bounds));
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('x'), Modifiers::none())),
            wide_bounds,
        );
        assert!(panel.tabs_sidebar.inline_rename_id.is_none());
        assert_eq!(pty.drain_input().concat(), "x");
        assert_eq!(panel.manager.terminal(&tid).unwrap().display_title(), "bash");

        // Multi-terminal in a narrow panel (< 340 px): sidebar is not rendered, so inline rename
        // must cancel and let keys pass through to the active PTY.
        let _second = panel.create_extension_pty_terminal("ext-2", "zsh", Some(24), Some(80));
        panel.manager.set_active_terminal(&tid);
        assert!(panel.tabs_sidebar_visible());
        assert!(!panel.tabs_sidebar_rendered(narrow_bounds));
        panel.tabs_sidebar.begin_rename(tid.clone(), "bash".to_string());
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('y'), Modifiers::none())),
            narrow_bounds,
        );
        assert!(panel.tabs_sidebar.inline_rename_id.is_none());
        assert_eq!(pty.drain_input().concat(), "y");

        // Multi-terminal in a wide panel (>= 340 px): inline rename works normally.
        assert!(panel.tabs_sidebar_rendered(wide_bounds));
        panel.tabs_sidebar.begin_rename(tid.clone(), String::new());
        for ch in "srv".chars() {
            panel.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                wide_bounds,
            );
        }
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            wide_bounds,
        );
        assert!(pty.drain_input().is_empty());
        assert_eq!(panel.manager.terminal(&tid).unwrap().display_title(), "srv");

        // Toggling the sidebar off while an inline rename is open cancels it immediately.
        panel.tabs_sidebar.begin_rename(tid.clone(), "srv".to_string());
        assert!(!panel.toggle_tabs_sidebar());
        assert!(panel.tabs_sidebar.inline_rename_id.is_none());
        panel.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('z'), Modifiers::none())),
            wide_bounds,
        );
        assert_eq!(pty.drain_input().concat(), "z");
    }
}
