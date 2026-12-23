//! Custom Title Bar & Menu Bar view for RustCode.
//!
//! Renders complete top-level VS Code menus (`File`, `Edit`, `Selection`, `View`, `Go`, `Run`,
//! `Terminal`, `Help`) with separators, nested submenus (`File > Open Recent`, `File > Preferences`,
//! `View > Appearance`, `View > Editor Layout`, `Run > New Breakpoint`), keyboard accelerators
//! (`Alt+F`, `Alt+E`, etc.), dynamic checkmarks/enabled states, Windows/Linux custom title-bar
//! rendering, layout control toggles, command center, window controls, and Windows 11 Snap Layouts
//! maximize button rect accessor (`maximize_button_rect()`).

use parking_lot::RwLock;
use rustcode_platform::render::{
    push_label_glyph_runs, CursorShape, Edges, EventResult, FontMetrics, GlyphRun, InputEvent,
    KeyCode, MouseButton, Point, Quad, Rect, Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use std::collections::HashMap;
use std::path::PathBuf;

/// The label of `workbench.action.toggleMultiCursorModifier`: it names the modifier that a
/// click would switch to.
fn multi_cursor_modifier_label(ctrl_now: bool) -> &'static str {
    match (ctrl_now, cfg!(target_os = "macos")) {
        (false, false) => "Switch to Ctrl+Click for Multi-Cursor",
        (false, true) => "Switch to Cmd+Click for Multi-Cursor",
        (true, false) => "Switch to Alt+Click for Multi-Cursor",
        (true, true) => "Switch to Option+Click for Multi-Cursor",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuBarEntry {
    pub label: String,
    pub command_id: String,
    pub shortcut: String,
    pub is_separator: bool,
    pub submenu: Vec<MenuBarEntry>,
    pub checked: Option<bool>,
    pub enabled: bool,
    pub mnemonic: Option<char>,
}

impl MenuBarEntry {
    pub fn command(label: &str, command_id: &str, shortcut: &str) -> Self {
        Self {
            label: label.to_string(),
            command_id: command_id.to_string(),
            shortcut: shortcut.to_string(),
            is_separator: false,
            submenu: Vec::new(),
            checked: None,
            enabled: true,
            mnemonic: None,
        }
    }

    pub fn separator() -> Self {
        Self {
            label: String::new(),
            command_id: String::new(),
            shortcut: String::new(),
            is_separator: true,
            submenu: Vec::new(),
            checked: None,
            enabled: false,
            mnemonic: None,
        }
    }

    pub fn submenu(label: &str, items: Vec<MenuBarEntry>) -> Self {
        Self {
            label: label.to_string(),
            command_id: String::new(),
            shortcut: String::new(),
            is_separator: false,
            submenu: items,
            checked: None,
            enabled: true,
            mnemonic: None,
        }
    }

    pub fn with_checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn with_mnemonic(mut self, ch: char) -> Self {
        self.mnemonic = Some(ch.to_ascii_lowercase());
        self
    }

    pub fn has_submenu(&self) -> bool {
        !self.submenu.is_empty()
    }

    pub fn is_selectable(&self) -> bool {
        !self.is_separator && self.enabled
    }
}

/// Foreground of a greyed-out menu item (`disabledForeground`, `#cccccc80` in Dark+).
fn disabled_menu_fg(theme: &WorkbenchThemeStyles) -> Rgba {
    let token = theme.interactive.disabled_foreground;
    if token.a > 0.0 {
        token
    } else {
        theme.command_palette_fg.with_alpha(0.5)
    }
}

/// VS Code's `precondition` (a context key expression) for menu commands that can't always
/// run; the item is greyed out and can't be clicked while it is false.
pub fn menu_command_precondition(command_id: &str) -> Option<&'static str> {
    Some(match command_id {
        "workbench.action.debug.stop" | "workbench.action.debug.restart" => "inDebugMode",
        "workbench.action.debug.stepOver"
        | "workbench.action.debug.stepOut"
        | "workbench.action.debug.continue" => "debugState == 'stopped'",
        "workbench.action.debug.stepInto" => "debugState != 'inactive'",
        "workbench.action.debug.pause" => "debugState == 'running'",
        "workbench.action.navigateBack" => "canNavigateBack",
        "workbench.action.navigateForward" => "canNavigateForward",
        "workbench.action.terminal.split" => "terminalIsOpen",
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopLevelMenu {
    pub id: String,
    pub label: String,
    pub accelerator: Option<char>,
    pub items: Vec<MenuBarEntry>,
}

/// Parsed value of the `window.titleBarStyle` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TitleBarStyle {
    #[default]
    Custom,
    Native,
}

impl TitleBarStyle {
    pub fn from_config_str(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("native") {
            Self::Native
        } else {
            Self::Custom
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleBarAction {
    ExecuteCommand(String),
    TogglePrimarySidebar,
    ToggleSecondarySidebar,
    TogglePanel,
    MinimizeWindow,
    MaximizeOrRestoreWindow,
    CloseWindow,
    DragWindow,
}

/// What the bar shows about the window; set while the workbench renders.
#[derive(Debug, Clone, Default)]
pub struct TitleBarState {
    /// Name of the open folder, shown in the command center.
    pub workspace: String,
    pub primary_visible: bool,
    pub panel_visible: bool,
    pub secondary_visible: bool,
}

/// Dynamic layout & editor flags reflected as checkmarks/enabled states inside top-level menus.
#[derive(Debug, Clone, Default)]
pub struct MenuBarDynamicState {
    pub auto_save: bool,
    pub full_screen: bool,
    pub zen_mode: bool,
    pub centered_layout: bool,
    pub primary_sidebar_visible: bool,
    pub secondary_sidebar_visible: bool,
    pub panel_visible: bool,
    pub status_bar_visible: bool,
    pub minimap_visible: bool,
    pub breadcrumbs_visible: bool,
    pub word_wrap: bool,
    pub sticky_scroll: bool,
    pub has_active_editor: bool,
    pub has_workspace: bool,
}

/// Width of the Back and Forward buttons together.
const NAV_W: f32 = 52.0;

#[derive(Debug, Clone)]
struct TitleBarLayout {
    bar_rect: Rect,
    back_rect: Rect,
    forward_rect: Rect,
    command_center_rect: Rect,
    menu_rects: Vec<Rect>,
    toggle_primary_rect: Rect,
    toggle_panel_rect: Rect,
    toggle_secondary_rect: Rect,
    minimize_rect: Rect,
    maximize_rect: Rect,
    close_rect: Rect,
}

pub struct TitleBarView {
    pub menus: Vec<TopLevelMenu>,
    pub title: String,
    pub open_menu_index: Option<usize>,
    pub hovered_menu_index: Option<usize>,
    pub hovered_dropdown_index: Option<usize>,
    /// Index of the parent dropdown item whose nested submenu is currently open.
    pub open_submenu_parent_index: Option<usize>,
    /// Hovered/selected row index inside the open nested submenu.
    pub hovered_submenu_index: Option<usize>,
    /// Dynamic checkmark overrides keyed by command ID.
    pub checked_commands: HashMap<String, bool>,
    /// Dynamic enabled-state overrides keyed by command ID.
    pub enabled_commands: HashMap<String, bool>,
    pub last_action: Option<TitleBarAction>,
    pub localizer: Localizer,
    /// Left horizontal inset reserved for macOS traffic lights under transparent full-size-content titlebars.
    pub traffic_light_inset: f32,
    /// Whether to render and hit-test custom right-hand Min/Max/Close window buttons.
    pub show_window_controls: bool,
    /// Tracks window maximized state for title bar icon display.
    pub is_maximized: bool,
    /// The window does not have keyboard focus.
    pub inactive: bool,
    pub chrome: RwLock<TitleBarState>,
    last_font: RwLock<FontMetrics>,
}

impl Default for TitleBarView {
    fn default() -> Self {
        Self::new()
    }
}

impl TitleBarView {
    pub const HEIGHT: f32 = 32.0;
    pub const MACOS_TRAFFIC_LIGHT_INSET: f32 = 76.0;
    const DROPDOWN_ROW_H: f32 = 24.0;
    const DROPDOWN_SEP_H: f32 = 9.0;
    const DROPDOWN_W: f32 = 290.0;
    const SUBMENU_W: f32 = 260.0;

    pub fn new() -> Self {
        Self {
            menus: Self::default_menus(),
            title: "RustCode".to_string(),
            open_menu_index: None,
            hovered_menu_index: None,
            hovered_dropdown_index: None,
            open_submenu_parent_index: None,
            hovered_submenu_index: None,
            checked_commands: HashMap::new(),
            enabled_commands: HashMap::new(),
            last_action: None,
            localizer: Localizer::default(),
            traffic_light_inset: 0.0,
            show_window_controls: true,
            is_maximized: false,
            inactive: false,
            chrome: RwLock::new(TitleBarState::default()),
            last_font: RwLock::new(FontMetrics::default_monospace()),
        }
    }

    /// Configures the title bar for macOS `window.titleBarStyle = "custom"` (native traffic lights
    /// inset on the left, custom Min/Max/Close buttons hidden).
    pub fn configure_for_macos_custom(&mut self) {
        self.traffic_light_inset = Self::MACOS_TRAFFIC_LIGHT_INSET;
        self.show_window_controls = false;
    }

    /// Restores standard Windows/Linux custom chrome layout (no traffic light inset, custom Min/Max/Close visible).
    pub fn configure_for_standard_custom(&mut self) {
        self.traffic_light_inset = 0.0;
        self.show_window_controls = true;
    }

    /// Returns the custom maximize/restore button rectangle for Windows 11 Snap Layouts
    /// (`WM_NCHITTEST` -> `HTMAXBUTTON`), or `None` when custom window controls are hidden.
    pub fn maximize_button_rect(&self, bounds: Rect) -> Option<Rect> {
        if !self.show_window_controls || !bounds.is_finite_positive() {
            return None;
        }
        let font = self.last_font.read();
        let layout = self.compute_layout(bounds, &font);
        layout
            .maximize_rect
            .is_finite_positive()
            .then_some(layout.maximize_rect)
    }

    /// Set a dynamic checkmark state for a menu command ID (applies recursively to submenus).
    pub fn set_command_checked(&mut self, command_id: &str, checked: bool) {
        self.checked_commands.insert(command_id.to_string(), checked);
        fn apply(entries: &mut [MenuBarEntry], cmd: &str, checked: bool) {
            for entry in entries {
                if entry.command_id == cmd {
                    entry.checked = Some(checked);
                }
                if !entry.submenu.is_empty() {
                    apply(&mut entry.submenu, cmd, checked);
                }
            }
        }
        for menu in &mut self.menus {
            apply(&mut menu.items, command_id, checked);
        }
    }

    /// Set a dynamic enabled/disabled state for a menu command ID (applies recursively to submenus).
    pub fn set_command_enabled(&mut self, command_id: &str, enabled: bool) {
        self.enabled_commands.insert(command_id.to_string(), enabled);
        fn apply(entries: &mut [MenuBarEntry], cmd: &str, enabled: bool) {
            for entry in entries {
                if entry.command_id == cmd {
                    entry.enabled = enabled;
                }
                if !entry.submenu.is_empty() {
                    apply(&mut entry.submenu, cmd, enabled);
                }
            }
        }
        for menu in &mut self.menus {
            apply(&mut menu.items, command_id, enabled);
        }
    }

    /// Enable or disable every menu command that has a [`menu_command_precondition`], using
    /// `is_true` to evaluate the expression against the live context keys.
    pub fn sync_command_preconditions(&mut self, is_true: &dyn Fn(&str) -> bool) {
        fn apply(
            entries: &mut [MenuBarEntry],
            is_true: &dyn Fn(&str) -> bool,
            out: &mut HashMap<String, bool>,
        ) {
            for entry in entries {
                if let Some(expr) = menu_command_precondition(&entry.command_id) {
                    entry.enabled = is_true(expr);
                    out.insert(entry.command_id.clone(), entry.enabled);
                }
                apply(&mut entry.submenu, is_true, out);
            }
        }
        let mut states = HashMap::new();
        for menu in &mut self.menus {
            apply(&mut menu.items, is_true, &mut states);
        }
        // The title bar's Back/Forward buttons follow the same keys.
        for cmd in ["workbench.action.navigateBack", "workbench.action.navigateForward"] {
            if let Some(expr) = menu_command_precondition(cmd) {
                states.insert(cmd.to_string(), is_true(expr));
            }
        }
        self.enabled_commands.extend(states);
    }

    fn is_command_enabled(&self, command_id: &str) -> bool {
        self.enabled_commands.get(command_id) != Some(&false)
    }

    /// Synchronize menu checkmarks and enabled states from live workbench layout/editor state.
    pub fn sync_dynamic_state(&mut self, state: &MenuBarDynamicState) {
        self.set_command_checked("file.autoSave", state.auto_save);
        self.set_command_checked("workbench.action.toggleFullScreen", state.full_screen);
        self.set_command_checked("workbench.action.toggleZenMode", state.zen_mode);
        self.set_command_checked(
            "workbench.action.toggleCenteredLayout",
            state.centered_layout,
        );
        self.set_command_checked(
            "workbench.action.toggleSidebarVisibility",
            state.primary_sidebar_visible,
        );
        self.set_command_checked(
            "workbench.action.toggleAuxiliaryBar",
            state.secondary_sidebar_visible,
        );
        self.set_command_checked("workbench.action.togglePanel", state.panel_visible);
        self.set_command_checked(
            "workbench.action.toggleStatusbarVisibility",
            state.status_bar_visible,
        );
        self.set_command_checked("editor.action.toggleMinimap", state.minimap_visible);
        self.set_command_checked("breadcrumbs.toggle", state.breadcrumbs_visible);
        self.set_command_checked("editor.action.toggleWordWrap", state.word_wrap);
        self.set_command_checked("editor.action.toggleStickyScroll", state.sticky_scroll);
        self.set_command_enabled("workbench.action.files.save", state.has_active_editor);
        self.set_command_enabled(
            "workbench.action.files.saveAs",
            state.has_active_editor,
        );
        self.set_command_enabled("workbench.action.files.revert", state.has_active_editor);
        self.set_command_enabled("workbench.action.closeFolder", state.has_workspace);
    }

    /// Populate `File > New Window with Profile` with the profiles, as `(id, name)`.
    pub fn set_new_window_profiles(&mut self, profiles: &[(String, String)]) {
        let items: Vec<MenuBarEntry> = profiles
            .iter()
            .map(|(id, name)| {
                MenuBarEntry::command(
                    name,
                    &format!("workbench.profiles.actions.newWindowWithProfile:{id}"),
                    "",
                )
            })
            .collect();
        if items.is_empty() {
            return;
        }
        if let Some(entry) = self
            .menus
            .iter_mut()
            .filter(|m| m.id == "File")
            .flat_map(|m| m.items.iter_mut())
            .find(|e| e.label == "New Window with Profile")
        {
            entry.submenu = items;
        }
    }

    /// Name the active profile in `File > Share > Export Profile (<name>)...`.
    pub fn set_export_profile_name(&mut self, name: &str) {
        let label = format!("Export Profile ({name})...");
        if let Some(entry) = self
            .menus
            .iter_mut()
            .filter(|m| m.id == "File")
            .flat_map(|m| m.items.iter_mut())
            .find(|e| e.label == "Share")
            .and_then(|share| {
                share
                    .submenu
                    .iter_mut()
                    .find(|e| e.command_id == "workbench.profiles.actions.exportProfile")
            })
        {
            entry.label = label;
        }
    }

    /// Word `Selection > Switch to ... for Multi-Cursor` for the current
    /// `editor.multiCursorModifier` (`ctrl` is `ctrlCmd`).
    pub fn set_multi_cursor_modifier_ctrl(&mut self, ctrl: bool) {
        let label = multi_cursor_modifier_label(ctrl);
        for menu in self.menus.iter_mut().filter(|m| m.id == "Selection") {
            for entry in &mut menu.items {
                if entry.command_id == "workbench.action.toggleMultiCursorModifier" {
                    entry.label = label.to_string();
                }
            }
        }
    }

    /// Populate `File > Open Recent` submenu entries dynamically from recent folders/workspaces.
    pub fn set_recent_workspaces(&mut self, recent: &[PathBuf]) {
        let mut items = Vec::new();
        items.push(MenuBarEntry::command(
            "Reopen Closed Editor",
            "workbench.action.reopenClosedEditor",
            "Ctrl+Shift+T",
        ));
        items.push(MenuBarEntry::separator());
        if recent.is_empty() {
            items.push(
                MenuBarEntry::command("No Recent Workspaces", "", "").with_enabled(false),
            );
        } else {
            for (idx, path) in recent.iter().take(10).enumerate() {
                let label = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                items.push(MenuBarEntry::command(
                    &label,
                    &format!("workbench.action.openRecent:{idx}"),
                    "",
                ));
            }
        }
        items.push(MenuBarEntry::separator());
        items.push(MenuBarEntry::command(
            "More...",
            "workbench.action.openRecent",
            "Ctrl+R",
        ));
        items.push(MenuBarEntry::command(
            "Clear Recently Opened",
            "workbench.action.clearRecentFiles",
            "",
        ));

        if let Some(file_menu) = self.menus.iter_mut().find(|m| m.id == "File") {
            if let Some(recent_entry) = file_menu
                .items
                .iter_mut()
                .find(|e| e.label == "Open Recent")
            {
                recent_entry.submenu = items;
            }
        }
    }

    pub fn localized_menu_label(&self, menu: &TopLevelMenu) -> String {
        let key = match menu.id.as_str() {
            "File" => Some("menuBar.file"),
            "Edit" => Some("menuBar.edit"),
            "Selection" => Some("menuBar.selection"),
            "View" => Some("menuBar.view"),
            "Go" => Some("menuBar.go"),
            "Run" => Some("menuBar.run"),
            "Terminal" => Some("menuBar.terminal"),
            "Help" => Some("menuBar.help"),
            _ => None,
        };
        match key {
            Some(k) => self.localizer.t(k, &menu.label),
            None => menu.label.clone(),
        }
    }

    pub fn default_menus() -> Vec<TopLevelMenu> {
        let cmd = MenuBarEntry::command;
        let sep = MenuBarEntry::separator;
        let sub = MenuBarEntry::submenu;

        let fullscreen_shortcut = if cfg!(target_os = "macos") {
            "Ctrl+Cmd+F"
        } else {
            "F11"
        };

        let mut file_items = vec![
            cmd("New Untitled File", "workbench.action.files.newUntitledFile", "Ctrl+N")
                .with_mnemonic('n'),
            cmd("New File...", "welcome.showNewFileEntries", "Ctrl+Alt+Win+N"),
            cmd("New Window", "workbench.action.newWindow", "Ctrl+Shift+N"),
            // Filled with the profiles by `set_new_window_profiles`.
            sub(
                "New Window with Profile",
                vec![cmd(
                    "Default",
                    "workbench.profiles.actions.newWindowWithProfile:default",
                    "",
                )],
            ),
            sep(),
            cmd("Open File...", "workbench.action.files.openFile", "Ctrl+O").with_mnemonic('o'),
            cmd("Open Folder...", "workbench.action.files.openFolder", "Ctrl+K Ctrl+O"),
            cmd(
                "Open Workspace from File...",
                "workbench.action.openWorkspace",
                "",
            ),
            sub(
                "Open Recent",
                vec![
                    cmd(
                        "Reopen Closed Editor",
                        "workbench.action.reopenClosedEditor",
                        "Ctrl+Shift+T",
                    ),
                    sep(),
                    cmd("More...", "workbench.action.openRecent", "Ctrl+R"),
                    cmd(
                        "Clear Recently Opened",
                        "workbench.action.clearRecentFiles",
                        "",
                    ),
                ],
            ),
            sep(),
            cmd(
                "Add Folder to Workspace...",
                "workbench.action.addRootFolder",
                "",
            ),
            cmd(
                "Save Workspace As...",
                "workbench.action.saveWorkspaceAs",
                "",
            ),
            cmd(
                "Duplicate Workspace",
                "workbench.action.duplicateWorkspaceInNewWindow",
                "",
            ),
            sep(),
            cmd("Save", "workbench.action.files.save", "Ctrl+S").with_mnemonic('s'),
            cmd("Save As...", "workbench.action.files.saveAs", "Ctrl+Shift+S"),
            cmd("Save All", "workbench.action.files.saveAll", "Ctrl+K S"),
            sep(),
            sub(
                "Share",
                vec![cmd(
                    "Export Profile (Default)...",
                    "workbench.profiles.actions.exportProfile",
                    "",
                )],
            ),
            sep(),
            cmd("Auto Save", "file.autoSave", "").with_checked(false),
            sub(
                "Preferences",
                vec![
                    cmd("Profiles", "workbench.profiles.actions.switchProfile", ""),
                    cmd("Settings", "workbench.action.openSettings", "Ctrl+,"),
                    cmd("Extensions", "workbench.view.extensions", "Ctrl+Shift+X"),
                    cmd(
                        "Keyboard Shortcuts",
                        "workbench.action.openGlobalKeybindings",
                        "Ctrl+K Ctrl+S",
                    ),
                    cmd("Configure Snippets", "workbench.action.openSnippets", ""),
                    sep(),
                    cmd(
                        "Color Theme",
                        "workbench.action.selectTheme",
                        "Ctrl+K Ctrl+T",
                    ),
                    cmd("File Icon Theme", "workbench.action.selectIconTheme", ""),
                ],
            ),
            sep(),
            cmd("Revert File", "workbench.action.files.revert", ""),
            cmd("Close Editor", "workbench.action.closeActiveEditor", "Ctrl+W"),
            cmd("Close Folder", "workbench.action.closeFolder", "Ctrl+K F"),
            cmd("Close Window", "workbench.action.closeWindow", "Alt+F4"),
        ];
        // macOS has Quit in its application menu.
        if !cfg!(target_os = "macos") {
            file_items.push(sep());
            file_items.push(cmd("Exit", "workbench.action.quit", "").with_mnemonic('x'));
        }

        vec![
            TopLevelMenu {
                id: "File".into(),
                label: "File".into(),
                accelerator: Some('f'),
                items: file_items,
            },
            TopLevelMenu {
                id: "Edit".into(),
                label: "Edit".into(),
                accelerator: Some('e'),
                items: vec![
                    cmd("Undo", "editor.action.undo", "Ctrl+Z").with_mnemonic('u'),
                    cmd("Redo", "editor.action.redo", "Ctrl+Y").with_mnemonic('r'),
                    sep(),
                    cmd("Cut", "editor.action.clipboardCutAction", "Ctrl+X"),
                    cmd("Copy", "editor.action.clipboardCopyAction", "Ctrl+C"),
                    cmd("Paste", "editor.action.clipboardPasteAction", "Ctrl+V"),
                    sep(),
                    cmd("Find", "actions.find", "Ctrl+F").with_mnemonic('f'),
                    cmd("Replace", "editor.action.startFindReplaceAction", "Ctrl+H"),
                    sep(),
                    cmd("Find in Files", "workbench.action.findInFiles", "Ctrl+Shift+F"),
                    cmd(
                        "Replace in Files",
                        "workbench.action.replaceInFiles",
                        "Ctrl+Shift+H",
                    ),
                    sep(),
                    cmd("Toggle Line Comment", "editor.action.commentLine", "Ctrl+/"),
                    cmd(
                        "Toggle Block Comment",
                        "editor.action.blockComment",
                        "Shift+Alt+A",
                    ),
                    cmd("Emmet: Expand Abbreviation", "editor.emmet.action.expandAbbreviation", "Tab"),
                ],
            },
            TopLevelMenu {
                id: "Selection".into(),
                label: "Selection".into(),
                accelerator: Some('s'),
                items: vec![
                    cmd("Select All", "editor.action.selectAll", "Ctrl+A"),
                    cmd(
                        "Expand Selection",
                        "editor.action.smartSelect.expand",
                        "Shift+Alt+Right",
                    ),
                    cmd(
                        "Shrink Selection",
                        "editor.action.smartSelect.shrink",
                        "Shift+Alt+Left",
                    ),
                    sep(),
                    cmd(
                        "Copy Line Up",
                        "editor.action.copyLinesUpAction",
                        "Shift+Alt+Up",
                    ),
                    cmd(
                        "Copy Line Down",
                        "editor.action.copyLinesDownAction",
                        "Shift+Alt+Down",
                    ),
                    cmd("Move Line Up", "editor.action.moveLinesUpAction", "Alt+Up"),
                    cmd(
                        "Move Line Down",
                        "editor.action.moveLinesDownAction",
                        "Alt+Down",
                    ),
                    cmd("Duplicate Selection", "editor.action.duplicateSelection", ""),
                    sep(),
                    cmd(
                        "Add Cursor Above",
                        "editor.action.insertCursorAbove",
                        "Ctrl+Alt+Up",
                    ),
                    cmd(
                        "Add Cursor Below",
                        "editor.action.insertCursorBelow",
                        "Ctrl+Alt+Down",
                    ),
                    cmd(
                        "Add Cursors to Line Ends",
                        "editor.action.insertCursorAtEndOfEachLineSelected",
                        "Shift+Alt+I",
                    ),
                    cmd(
                        "Add Next Occurrence",
                        "editor.action.addSelectionToNextFindMatch",
                        "Ctrl+D",
                    ),
                    cmd(
                        "Add Previous Occurrence",
                        "editor.action.addSelectionToPreviousFindMatch",
                        "",
                    ),
                    cmd(
                        "Select All Occurrences",
                        "editor.action.selectHighlights",
                        "Ctrl+Shift+L",
                    ),
                    sep(),
                    cmd(
                        multi_cursor_modifier_label(false),
                        "workbench.action.toggleMultiCursorModifier",
                        "",
                    ),
                    cmd(
                        "Column Selection Mode",
                        "editor.action.toggleColumnSelection",
                        "",
                    )
                    .with_checked(false),
                ],
            },
            TopLevelMenu {
                id: "View".into(),
                label: "View".into(),
                accelerator: Some('v'),
                items: vec![
                    cmd("Command Palette...", "workbench.action.showCommands", "Ctrl+Shift+P"),
                    cmd("Open View...", "workbench.action.openView", ""),
                    sep(),
                    sub(
                        "Appearance",
                        vec![
                            cmd(
                                "Full Screen",
                                "workbench.action.toggleFullScreen",
                                fullscreen_shortcut,
                            )
                            .with_checked(false),
                            cmd("Zen Mode", "workbench.action.toggleZenMode", "Ctrl+K Z")
                                .with_checked(false),
                            cmd(
                                "Centered Layout",
                                "workbench.action.toggleCenteredLayout",
                                "",
                            )
                            .with_checked(false),
                            sep(),
                            cmd("Menu Bar", "workbench.action.toggleMenuBar", ""),
                            cmd(
                                "Primary Side Bar",
                                "workbench.action.toggleSidebarVisibility",
                                "Ctrl+B",
                            )
                            .with_checked(true),
                            cmd(
                                "Secondary Side Bar",
                                "workbench.action.toggleAuxiliaryBar",
                                "Ctrl+Alt+B",
                            )
                            .with_checked(false),
                            cmd(
                                "Status Bar",
                                "workbench.action.toggleStatusbarVisibility",
                                "",
                            )
                            .with_checked(true),
                            cmd("Panel", "workbench.action.togglePanel", "Ctrl+J")
                                .with_checked(false),
                            cmd(
                                "Move Primary Side Bar Right",
                                "workbench.action.toggleSidebarPosition",
                                "",
                            ),
                            sep(),
                            cmd("Minimap", "editor.action.toggleMinimap", "").with_checked(true),
                            cmd("Breadcrumbs", "breadcrumbs.toggle", "").with_checked(true),
                            cmd("Sticky Scroll", "editor.action.toggleStickyScroll", "")
                                .with_checked(true),
                            sep(),
                            cmd("Zoom In", "workbench.action.zoomIn", "Ctrl+="),
                            cmd("Zoom Out", "workbench.action.zoomOut", "Ctrl+-"),
                            cmd("Reset Zoom", "workbench.action.zoomReset", "Ctrl+Numpad0"),
                        ],
                    ),
                    sub(
                        "Editor Layout",
                        vec![
                            cmd("Split Up", "workbench.action.splitEditorUp", ""),
                            cmd("Split Down", "workbench.action.splitEditorDown", ""),
                            cmd("Split Left", "workbench.action.splitEditorLeft", ""),
                            cmd("Split Right", "workbench.action.splitEditorRight", "Ctrl+\\"),
                            sep(),
                            cmd(
                                "Split in Group",
                                "workbench.action.splitEditorInGroup",
                                "Ctrl+K Ctrl+Shift+\\",
                            ),
                            sep(),
                            cmd("Single", "workbench.action.editorLayoutSingle", ""),
                            cmd("Two Columns", "workbench.action.editorLayoutTwoColumns", ""),
                            cmd(
                                "Three Columns",
                                "workbench.action.editorLayoutThreeColumns",
                                "",
                            ),
                            cmd("Grid (2x2)", "workbench.action.editorLayoutTwoByTwoGrid", ""),
                        ],
                    ),
                    sep(),
                    cmd("Explorer", "workbench.view.explorer", "Ctrl+Shift+E"),
                    cmd("Search", "workbench.view.search", "Ctrl+Shift+F"),
                    cmd("Source Control", "workbench.view.scm", "Ctrl+Shift+G"),
                    cmd("Run", "workbench.view.debug", "Ctrl+Shift+D"),
                    cmd("Extensions", "workbench.view.extensions", "Ctrl+Shift+X"),
                    cmd("Testing", "workbench.view.testing", ""),
                    sep(),
                    cmd("Problems", "workbench.actions.view.problems", "Ctrl+Shift+M"),
                    cmd("Output", "workbench.action.output.toggleOutput", "Ctrl+Shift+U"),
                    cmd(
                        "Debug Console",
                        "workbench.debug.action.toggleRepl",
                        "Ctrl+Shift+Y",
                    ),
                    cmd(
                        "Terminal",
                        "workbench.action.terminal.toggleTerminal",
                        "Ctrl+`",
                    ),
                    sep(),
                    cmd("Zen Mode", "workbench.action.toggleZenMode", "Ctrl+K Z")
                        .with_checked(false),
                    cmd("Word Wrap", "editor.action.toggleWordWrap", "Alt+Z")
                        .with_checked(false),
                    cmd("Full Screen", "workbench.action.toggleFullScreen", fullscreen_shortcut)
                        .with_checked(false),
                ],
            },
            TopLevelMenu {
                id: "Go".into(),
                label: "Go".into(),
                accelerator: Some('g'),
                items: vec![
                    cmd("Back", "workbench.action.navigateBack", "Alt+Left"),
                    cmd("Forward", "workbench.action.navigateForward", "Alt+Right"),
                    cmd(
                        "Last Edit Location",
                        "workbench.action.navigateToLastEditLocation",
                        "Ctrl+K Ctrl+Q",
                    ),
                    sep(),
                    sub(
                        "Switch Editor",
                        vec![
                            cmd("Next Editor", "workbench.action.nextEditor", "Ctrl+PageDown"),
                            cmd(
                                "Previous Editor",
                                "workbench.action.previousEditor",
                                "Ctrl+PageUp",
                            ),
                            sep(),
                            cmd(
                                "Next Editor in Group",
                                "workbench.action.nextEditorInGroup",
                                "Ctrl+K Ctrl+PageDown",
                            ),
                            cmd(
                                "Previous Editor in Group",
                                "workbench.action.previousEditorInGroup",
                                "Ctrl+K Ctrl+PageUp",
                            ),
                        ],
                    ),
                    sub(
                        "Switch Group",
                        vec![
                            cmd("Group 1", "workbench.action.focusFirstEditorGroup", "Ctrl+1"),
                            cmd("Group 2", "workbench.action.focusSecondEditorGroup", "Ctrl+2"),
                            cmd("Group 3", "workbench.action.focusThirdEditorGroup", "Ctrl+3"),
                            sep(),
                            cmd("Next Group", "workbench.action.focusNextGroup", ""),
                            cmd("Previous Group", "workbench.action.focusPreviousGroup", ""),
                            sep(),
                            cmd(
                                "Group Left",
                                "workbench.action.focusLeftGroup",
                                "Ctrl+K Ctrl+Left",
                            ),
                            cmd(
                                "Group Right",
                                "workbench.action.focusRightGroup",
                                "Ctrl+K Ctrl+Right",
                            ),
                            cmd(
                                "Group Above",
                                "workbench.action.focusAboveGroup",
                                "Ctrl+K Ctrl+Up",
                            ),
                            cmd(
                                "Group Below",
                                "workbench.action.focusBelowGroup",
                                "Ctrl+K Ctrl+Down",
                            ),
                        ],
                    ),
                    sep(),
                    cmd("Go to File...", "workbench.action.quickOpen", "Ctrl+P"),
                    cmd(
                        "Go to Symbol in Workspace...",
                        "workbench.action.showAllSymbols",
                        "Ctrl+T",
                    ),
                    cmd(
                        "Go to Symbol in Editor...",
                        "workbench.action.gotoSymbol",
                        "Ctrl+Shift+O",
                    ),
                    cmd("Go to Definition", "editor.action.revealDefinition", "F12"),
                    cmd("Go to Declaration", "editor.action.revealDeclaration", ""),
                    cmd(
                        "Go to Type Definition",
                        "editor.action.goToTypeDefinition",
                        "",
                    ),
                    cmd(
                        "Go to Implementations",
                        "editor.action.goToImplementation",
                        "Ctrl+F12",
                    ),
                    cmd("Go to References", "editor.action.goToReferences", "Shift+F12"),
                    sep(),
                    cmd("Go to Line/Column...", "workbench.action.gotoLine", "Ctrl+G"),
                    cmd("Go to Bracket", "editor.action.jumpToBracket", "Ctrl+Shift+\\"),
                    sep(),
                    cmd("Next Problem", "editor.action.marker.nextInFiles", "F8"),
                    cmd(
                        "Previous Problem",
                        "editor.action.marker.prevInFiles",
                        "Shift+F8",
                    ),
                    cmd("Next Change", "workbench.action.editor.nextChange", "Alt+F5"),
                    cmd(
                        "Previous Change",
                        "workbench.action.editor.previousChange",
                        "Shift+Alt+F5",
                    ),
                ],
            },
            TopLevelMenu {
                id: "Run".into(),
                label: "Run".into(),
                accelerator: Some('r'),
                items: vec![
                    cmd("Start Debugging", "workbench.action.debug.start", "F5"),
                    cmd(
                        "Run Without Debugging",
                        "workbench.action.debug.run",
                        "Ctrl+F5",
                    ),
                    cmd("Stop Debugging", "workbench.action.debug.stop", "Shift+F5"),
                    cmd(
                        "Restart Debugging",
                        "workbench.action.debug.restart",
                        "Ctrl+Shift+F5",
                    ),
                    sep(),
                    cmd(
                        "Open Configurations",
                        "workbench.action.debug.configure",
                        "",
                    ),
                    cmd("Add Configuration...", "debug.addConfiguration", ""),
                    sep(),
                    cmd("Step Over", "workbench.action.debug.stepOver", "F10"),
                    cmd("Step Into", "workbench.action.debug.stepInto", "F11"),
                    cmd("Step Out", "workbench.action.debug.stepOut", "Shift+F11"),
                    cmd("Continue", "workbench.action.debug.continue", "F5"),
                    sep(),
                    cmd("Toggle Breakpoint", "editor.debug.action.toggleBreakpoint", "F9"),
                    sub(
                        "New Breakpoint",
                        vec![
                            cmd(
                                "Conditional Breakpoint...",
                                "editor.debug.action.conditionalBreakpoint",
                                "",
                            ),
                            cmd(
                                "Inline Breakpoint",
                                "editor.debug.action.toggleInlineBreakpoint",
                                "Shift+F9",
                            ),
                            cmd(
                                "Function Breakpoint...",
                                "workbench.debug.viewlet.action.addFunctionBreakpointAction",
                                "",
                            ),
                            cmd("Logpoint...", "editor.debug.action.addLogPoint", ""),
                        ],
                    ),
                    sep(),
                    cmd(
                        "Enable All Breakpoints",
                        "workbench.debug.viewlet.action.enableAllBreakpoints",
                        "",
                    ),
                    cmd(
                        "Disable All Breakpoints",
                        "workbench.debug.viewlet.action.disableAllBreakpoints",
                        "",
                    ),
                    cmd(
                        "Remove All Breakpoints",
                        "workbench.debug.viewlet.action.removeAllBreakpoints",
                        "",
                    ),
                    sep(),
                    cmd(
                        "Install Additional Debuggers...",
                        "debug.installAdditionalDebuggers",
                        "",
                    ),
                ],
            },
            TopLevelMenu {
                id: "Terminal".into(),
                label: "Terminal".into(),
                accelerator: Some('t'),
                items: vec![
                    cmd(
                        "New Terminal",
                        "workbench.action.terminal.new",
                        "Ctrl+Shift+`",
                    ),
                    cmd(
                        "Split Terminal",
                        "workbench.action.terminal.split",
                        "Ctrl+Shift+5",
                    ),
                    cmd(
                        "Toggle Terminal",
                        "workbench.action.terminal.toggleTerminal",
                        "Ctrl+`",
                    ),
                    sep(),
                    cmd("Run Task...", "workbench.action.tasks.runTask", ""),
                    cmd(
                        "Run Build Task...",
                        "workbench.action.tasks.build",
                        "Ctrl+Shift+B",
                    ),
                    cmd(
                        "Run Active File",
                        "workbench.action.terminal.runActiveFile",
                        "",
                    ),
                    cmd(
                        "Run Selected Text",
                        "workbench.action.terminal.runSelectedText",
                        "",
                    ),
                    sep(),
                    cmd(
                        "Show Running Tasks...",
                        "workbench.action.tasks.showTasks",
                        "",
                    ),
                    cmd(
                        "Restart Running Task...",
                        "workbench.action.tasks.restartTask",
                        "",
                    ),
                    cmd(
                        "Terminate Task...",
                        "workbench.action.tasks.terminate",
                        "",
                    ),
                    sep(),
                    cmd(
                        "Configure Tasks...",
                        "workbench.action.tasks.configureTaskRunner",
                        "",
                    ),
                    cmd(
                        "Configure Default Build Task...",
                        "workbench.action.tasks.configureDefaultBuildTask",
                        "",
                    ),
                ],
            },
            TopLevelMenu {
                id: "Help".into(),
                label: "Help".into(),
                accelerator: Some('h'),
                items: vec![
                    cmd("Welcome", "workbench.action.openWalkthrough", ""),
                    cmd("Show All Commands", "workbench.action.showCommands", "F1"),
                    cmd("Documentation", "workbench.action.openDocumentationUrl", ""),
                    cmd("Show Release Notes", "update.showCurrentReleaseNotes", ""),
                    sep(),
                    cmd(
                        "Keyboard Shortcuts",
                        "workbench.action.openGlobalKeybindings",
                        "Ctrl+K Ctrl+S",
                    ),
                    cmd("Tips and Tricks", "workbench.action.openTipsAndTricksUrl", ""),
                    sep(),
                    cmd(
                        "Toggle Developer Tools",
                        "workbench.action.toggleDevTools",
                        "Ctrl+Shift+I",
                    ),
                    cmd("Open Process Explorer", "workbench.action.openProcessExplorer", ""),
                    sep(),
                    cmd("Check for Updates...", "update.checkForUpdate", ""),
                    cmd("About", "workbench.action.showAboutDialog", ""),
                ],
            },
        ]
    }

    pub fn close_dropdown(&mut self) {
        self.open_menu_index = None;
        self.hovered_menu_index = None;
        self.hovered_dropdown_index = None;
        self.open_submenu_parent_index = None;
        self.hovered_submenu_index = None;
    }

    pub fn is_dropdown_open(&self) -> bool {
        self.open_menu_index.is_some()
    }

    pub fn take_action(&mut self) -> Option<TitleBarAction> {
        self.last_action.take()
    }

    /// Handle an `Alt+<letter>` menu accelerator (`Alt+F`, `Alt+E`, etc.).
    /// Returns `true` if a matching top-level menu was opened.
    pub fn open_menu_by_accelerator(&mut self, ch: char) -> bool {
        let lower = ch.to_ascii_lowercase();
        if let Some(idx) = self
            .menus
            .iter()
            .position(|m| m.accelerator == Some(lower))
        {
            self.open_menu_index = Some(idx);
            self.hovered_menu_index = None;
            self.hovered_dropdown_index = Self::first_selectable_index(&self.menus[idx].items);
            self.open_submenu_parent_index = None;
            self.hovered_submenu_index = None;
            true
        } else {
            false
        }
    }

    fn first_selectable_index(items: &[MenuBarEntry]) -> Option<usize> {
        items.iter().position(|i| i.is_selectable())
    }

    fn next_selectable_index(
        items: &[MenuBarEntry],
        current: Option<usize>,
        delta: isize,
    ) -> Option<usize> {
        let len = items.len();
        if len == 0 {
            return None;
        }
        let start = current.unwrap_or(if delta >= 0 { len - 1 } else { 0 });
        for step in 1..=len {
            let cand = if delta >= 0 {
                (start + step) % len
            } else {
                (start + len - (step % len)) % len
            };
            if items[cand].is_selectable() {
                return Some(cand);
            }
        }
        None
    }

    fn compute_layout(&self, bounds: Rect, font: &FontMetrics) -> TitleBarLayout {
        let bar_rect = if bounds.is_finite_positive() {
            Rect::from_xywh(
                bounds.min_x(),
                bounds.min_y(),
                bounds.width(),
                Self::HEIGHT.min(bounds.height()),
            )
        } else {
            Rect::zero()
        };

        let mut menu_rects = Vec::with_capacity(self.menus.len());
        let left_inset = self.traffic_light_inset.max(0.0);
        let mut x = bar_rect.min_x() + 10.0 + left_inset;
        let btn_w = 28.0;
        let control_count = if self.show_window_controls { 6.0 } else { 3.0 };
        let right_controls_w = btn_w * control_count + 14.0;
        let menu_limit_x =
            (bar_rect.max_x() - right_controls_w).max(bar_rect.min_x() + left_inset);

        for menu in &self.menus {
            let label = self.localized_menu_label(menu);
            let w = (font.text_width(&label) + 14.0).max(32.0);
            if x + w <= menu_limit_x {
                menu_rects.push(Rect::from_xywh(
                    x,
                    bar_rect.min_y() + 2.0,
                    w,
                    bar_rect.height() - 4.0,
                ));
            } else {
                menu_rects.push(Rect::zero());
            }
            x += w + 2.0;
        }

        let mut rx = bar_rect.max_x();
        let make_right_btn = |rx: &mut f32| {
            *rx -= btn_w;
            Rect::from_xywh(
                rx.max(bar_rect.min_x()),
                bar_rect.min_y(),
                btn_w.min(bar_rect.width()),
                bar_rect.height(),
            )
        };
        let (close_rect, maximize_rect, minimize_rect) = if self.show_window_controls {
            let c = make_right_btn(&mut rx);
            let m = make_right_btn(&mut rx);
            let n = make_right_btn(&mut rx);
            rx -= 8.0;
            (c, m, n)
        } else {
            (Rect::zero(), Rect::zero(), Rect::zero())
        };
        let toggle_secondary_rect = make_right_btn(&mut rx);
        let toggle_panel_rect = make_right_btn(&mut rx);
        let toggle_primary_rect = make_right_btn(&mut rx);

        let menus_end = menu_rects
            .iter()
            .filter(|r| r.is_finite_positive())
            .map(|r| r.max_x())
            .fold(bar_rect.min_x() + left_inset, f32::max);
        let free_left = menus_end + 8.0;
        let free_right = toggle_primary_rect.min_x() - 8.0;
        let width = (bar_rect.width() * 0.38)
            .clamp(200.0, 600.0)
            .min(free_right - free_left - NAV_W);
        let (back_rect, forward_rect, command_center_rect) = if width >= 140.0 {
            let centered = bar_rect.min_x() + (bar_rect.width() - width) * 0.5;
            let x = centered.max(free_left + NAV_W).min(free_right - width);
            let y = bar_rect.min_y() + 4.0;
            let h = (bar_rect.height() - 8.0).max(0.0);
            (
                Rect::from_xywh(x - NAV_W, y, 24.0, h),
                Rect::from_xywh(x - NAV_W + 24.0, y, 24.0, h),
                Rect::from_xywh(x, y, width, h),
            )
        } else {
            (Rect::zero(), Rect::zero(), Rect::zero())
        };

        TitleBarLayout {
            bar_rect,
            back_rect,
            forward_rect,
            command_center_rect,
            menu_rects,
            toggle_primary_rect,
            toggle_panel_rect,
            toggle_secondary_rect,
            minimize_rect,
            maximize_rect,
            close_rect,
        }
    }

    fn entries_total_height(items: &[MenuBarEntry]) -> f32 {
        items
            .iter()
            .map(|i| {
                if i.is_separator {
                    Self::DROPDOWN_SEP_H
                } else {
                    Self::DROPDOWN_ROW_H
                }
            })
            .sum::<f32>()
            + 8.0
    }

    fn entries_row_rects(items: &[MenuBarEntry], container: Rect) -> Vec<(usize, Rect)> {
        let mut out = Vec::with_capacity(items.len());
        let mut y = container.min_y() + 4.0;
        for (idx, item) in items.iter().enumerate() {
            let h = if item.is_separator {
                Self::DROPDOWN_SEP_H
            } else {
                Self::DROPDOWN_ROW_H
            };
            if y + h > container.max_y() + 1.0 {
                break;
            }
            out.push((
                idx,
                Rect::from_xywh(container.min_x() + 4.0, y, container.width() - 8.0, h),
            ));
            y += h;
        }
        out
    }

    pub fn dropdown_rect(
        &self,
        bar_bounds: Rect,
        window_bounds: Rect,
        menu_idx: usize,
        font: &FontMetrics,
    ) -> Option<Rect> {
        let menu = self.menus.get(menu_idx)?;
        if menu.items.is_empty() || !bar_bounds.is_finite_positive() {
            return None;
        }
        let layout = self.compute_layout(bar_bounds, font);
        let anchor = layout
            .menu_rects
            .get(menu_idx)
            .copied()
            .unwrap_or(bar_bounds);
        let max_w = window_bounds.width().max(Self::DROPDOWN_W);
        let w = Self::DROPDOWN_W.min(max_w);
        let h = Self::entries_total_height(&menu.items);
        let x = anchor
            .min_x()
            .min((window_bounds.max_x() - w).max(window_bounds.min_x()));
        let y = bar_bounds.max_y();
        let clamped_h = h.min((window_bounds.max_y() - y).max(Self::DROPDOWN_ROW_H));
        Some(Rect::from_xywh(x, y, w, clamped_h))
    }

    /// Compute the viewport-clamped rectangle of the open nested submenu, if any.
    pub fn submenu_rect(
        &self,
        bar_bounds: Rect,
        window_bounds: Rect,
        font: &FontMetrics,
    ) -> Option<Rect> {
        let menu_idx = self.open_menu_index?;
        let parent_idx = self.open_submenu_parent_index?;
        let menu = self.menus.get(menu_idx)?;
        let parent = menu.items.get(parent_idx)?;
        if !parent.has_submenu() {
            return None;
        }
        let dd_rect = self.dropdown_rect(bar_bounds, window_bounds, menu_idx, font)?;
        let row_rect = Self::entries_row_rects(&menu.items, dd_rect)
            .into_iter()
            .find(|(idx, _)| *idx == parent_idx)
            .map(|(_, r)| r)?;

        let w = Self::SUBMENU_W.min(window_bounds.width().max(160.0));
        let h = Self::entries_total_height(&parent.submenu)
            .min((window_bounds.height() - 16.0).max(Self::DROPDOWN_ROW_H));

        // Open to the right of the parent dropdown, flipping left if near the right edge.
        let right_x = dd_rect.max_x() - 2.0;
        let x = if right_x + w <= window_bounds.max_x() {
            right_x
        } else {
            (dd_rect.min_x() - w + 2.0).max(window_bounds.min_x() + 2.0)
        };
        let y = (row_rect.min_y() - 4.0)
            .min((window_bounds.max_y() - h - 4.0).max(window_bounds.min_y()))
            .max(window_bounds.min_y());
        Some(Rect::from_xywh(x, y, w, h))
    }

    fn render_menu_panel(
        items: &[MenuBarEntry],
        panel_rect: Rect,
        hovered_index: Option<usize>,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        scene.push_shadow(Shadow {
            bounds: panel_rect,
            offset: Point::new(0.0, 2.0),
            blur: 10.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.4),
        });
        // VS Code menus: 5 px corners, rounded item highlights, codicon check and chevron.
        scene.push_finite_quad(
            Quad::new(panel_rect)
                .with_background(theme.command_palette_bg)
                .with_border(theme.command_palette_border, 1.0)
                .with_corner_radius(crate::context_menu::MENU_CORNER_RADIUS),
        );

        let rows = Self::entries_row_rects(items, panel_rect);
        for (idx, row_rect) in rows {
            let Some(item) = items.get(idx) else {
                continue;
            };
            if item.is_separator {
                let sep_y = row_rect.min_y() + row_rect.height() * 0.5;
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(
                        row_rect.min_x() + 8.0,
                        sep_y,
                        (row_rect.width() - 16.0).max(0.0),
                        1.0,
                    ))
                    .with_background(theme.panel_border),
                );
                continue;
            }
            if hovered_index == Some(idx) && item.enabled {
                scene.push_finite_quad(
                    Quad::new(row_rect)
                        .with_background(theme.command_palette_selected_bg)
                        .with_corner_radius(3.0),
                );
            }
            let text_y = row_rect.min_y() + ((Self::DROPDOWN_ROW_H - font.line_height) * 0.5).max(0.0);
            let fg = if item.enabled {
                theme.command_palette_fg
            } else {
                disabled_menu_fg(theme)
            };
            if item.checked == Some(true) {
                crate::hover::push_centered_codicon(
                    scene,
                    "$(check)",
                    Rect::from_xywh(row_rect.min_x() + 3.0, row_rect.min_y(), 18.0, row_rect.height()),
                    16.0,
                    fg,
                    font,
                );
            }
            scene.push_finite_text(
                GlyphRun::new(
                    item.label.clone(),
                    Point::new(row_rect.min_x() + crate::context_menu::MENU_LABEL_PAD_LEFT, text_y),
                    row_rect,
                    fg,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
            if item.has_submenu() {
                crate::hover::push_centered_codicon(
                    scene,
                    "$(chevron-right)",
                    Rect::from_xywh(
                        (row_rect.max_x() - 26.0).max(row_rect.min_x()),
                        row_rect.min_y(),
                        20.0,
                        row_rect.height(),
                    ),
                    16.0,
                    fg,
                    font,
                );
            } else if !item.shortcut.is_empty() {
                let sw = font.text_width_sized(&item.shortcut, font.font_size * 0.9);
                scene.push_finite_text(
                    GlyphRun::new(
                        item.shortcut.clone(),
                        Point::new((row_rect.max_x() - sw - 10.0).max(row_rect.min_x()), text_y),
                        row_rect,
                        if item.enabled {
                            theme.breadcrumb_fg
                        } else {
                            disabled_menu_fg(theme)
                        },
                        font.font_size * 0.9,
                    )
                    .with_font_metrics(font),
                );
            }
        }
    }

    pub fn render_bar(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() {
            return;
        }
        *self.last_font.write() = font.clone();
        let layout = self.compute_layout(bounds, font);
        let (bar_bg, bar_fg) = if self.inactive {
            (
                theme.chrome.title_bar_inactive_bg,
                theme.chrome.title_bar_inactive_fg,
            )
        } else {
            (theme.chrome.title_bar_bg, theme.chrome.title_bar_fg)
        };
        scene.push_finite_quad(
            Quad::new(layout.bar_rect)
                .with_background(bar_bg)
                .with_border_edges(
                    theme.titlebar_border.unwrap_or(theme.panel_border),
                    // The Modern UI's cards start right below the bar, with no line between.
                    Edges::new(0.0, 0.0, if theme.modern.enabled { 0.0 } else { 1.0 }, 0.0),
                ),
        );

        let text_y =
            layout.bar_rect.min_y() + ((layout.bar_rect.height() - font.line_height) * 0.5).max(0.0);
        let mut menus_end_x = layout.bar_rect.min_x() + 10.0 + self.traffic_light_inset.max(0.0);

        for (idx, (menu, rect)) in self.menus.iter().zip(layout.menu_rects.iter()).enumerate() {
            if !rect.is_finite_positive() {
                continue;
            }
            menus_end_x = rect.max_x();
            let is_active =
                self.open_menu_index == Some(idx) || self.hovered_menu_index == Some(idx);
            if is_active {
                scene.push_finite_quad(
                    Quad::new(*rect)
                        .with_background(theme.chrome.menubar_selection_bg)
                        .with_corner_radius(theme.modern.item_radius()),
                );
            }
            scene.push_finite_text(
                GlyphRun::new(
                    self.localized_menu_label(menu),
                    Point::new(rect.min_x() + 7.0, text_y),
                    *rect,
                    if is_active {
                        theme.chrome.menubar_selection_fg
                    } else {
                        bar_fg
                    },
                    font.font_size,
                )
                .with_font_metrics(font),
            );
        }

        let state = self.chrome.read().clone();
        let icon = |scene: &mut Scene, name: &str, rect: Rect, fg: Rgba| {
            if !rect.is_finite_positive() {
                return;
            }
            let size = font.font_size * 1.15;
            let origin = Point::new(
                rect.min_x() + ((rect.width() - size) * 0.5).max(0.0),
                rect.min_y() + ((rect.height() - font.line_height) * 0.5).max(0.0),
            );
            let _ = push_label_glyph_runs(
                scene,
                &format!("$({name})"),
                origin,
                rect,
                font,
                size,
                fg,
                false,
                false,
                false,
            );
        };

        let center = layout.command_center_rect;
        let gap_left = menus_end_x + 12.0;
        let gap_right = layout.toggle_primary_rect.min_x() - 12.0;
        if center.is_finite_positive() {
            // Greyed out with no history, as VS Code's title bar navigation.
            let nav_fg = |cmd: &str| {
                if self.is_command_enabled(cmd) {
                    bar_fg
                } else {
                    bar_fg.with_alpha(bar_fg.a * 0.5)
                }
            };
            icon(
                scene,
                "arrow-left",
                layout.back_rect,
                nav_fg("workbench.action.navigateBack"),
            );
            icon(
                scene,
                "arrow-right",
                layout.forward_rect,
                nav_fg("workbench.action.navigateForward"),
            );
            scene.push_finite_quad(
                Quad::new(center)
                    .with_background(theme.chrome.command_center_bg)
                    .with_border(theme.chrome.command_center_border, 1.0)
                    .with_corner_radius(6.0),
            );
            let name = if state.workspace.is_empty() {
                self.title.as_str()
            } else {
                state.workspace.as_str()
            };
            let text = format!("$(search) {name}");
            let text_w = font.text_width(name) + font.font_size * 1.8;
            let x = center.min_x() + ((center.width() - text_w) * 0.5).max(8.0);
            let _ = push_label_glyph_runs(
                scene,
                &text,
                Point::new(x, text_y),
                center,
                font,
                font.font_size,
                if self.inactive {
                    bar_fg
                } else {
                    theme.chrome.command_center_fg
                },
                false,
                false,
                false,
            );
        } else if gap_right > gap_left + 40.0 {
            let title_w = font.text_width(&self.title);
            let title_x = (gap_left + (gap_right - gap_left - title_w) * 0.5).max(gap_left);
            let title_rect = Rect::from_xywh(
                gap_left,
                layout.bar_rect.min_y(),
                gap_right - gap_left,
                layout.bar_rect.height(),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    self.title.clone(),
                    Point::new(title_x, text_y),
                    title_rect,
                    bar_fg,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
        }

        let pick = |visible: bool, on: &'static str, off: &'static str| {
            if visible {
                on
            } else {
                off
            }
        };
        for (rect, name) in [
            (
                layout.toggle_primary_rect,
                pick(
                    state.primary_visible,
                    "layout-sidebar-left",
                    "layout-sidebar-left-off",
                ),
            ),
            (
                layout.toggle_panel_rect,
                pick(state.panel_visible, "layout-panel", "layout-panel-off"),
            ),
            (
                layout.toggle_secondary_rect,
                pick(
                    state.secondary_visible,
                    "layout-sidebar-right",
                    "layout-sidebar-right-off",
                ),
            ),
            (layout.minimize_rect, "chrome-minimize"),
            (
                layout.maximize_rect,
                pick(self.is_maximized, "chrome-restore", "chrome-maximize"),
            ),
            (layout.close_rect, "chrome-close"),
        ] {
            icon(scene, name, rect, bar_fg);
        }
    }

    pub fn render_dropdown(
        &self,
        bar_bounds: Rect,
        window_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let Some(menu_idx) = self.open_menu_index else {
            return;
        };
        *self.last_font.write() = font.clone();
        let Some(menu) = self.menus.get(menu_idx) else {
            return;
        };
        let Some(dd_rect) = self.dropdown_rect(bar_bounds, window_bounds, menu_idx, font) else {
            return;
        };

        Self::render_menu_panel(
            &menu.items,
            dd_rect,
            self.hovered_dropdown_index,
            theme,
            font,
            scene,
        );

        if let (Some(parent_idx), Some(sub_rect)) = (
            self.open_submenu_parent_index,
            self.submenu_rect(bar_bounds, window_bounds, font),
        ) {
            if let Some(parent) = menu.items.get(parent_idx) {
                Self::render_menu_panel(
                    &parent.submenu,
                    sub_rect,
                    self.hovered_submenu_index,
                    theme,
                    font,
                    scene,
                );
            }
        }
    }

    pub fn dispatch_event_with_overlay(
        &mut self,
        event: &InputEvent,
        bar_bounds: Rect,
        window_bounds: Rect,
    ) -> EventResult {
        let font = self.last_font.read().clone();

        // Alt+<letter> keyboard accelerators open top-level menus (Alt+F, Alt+E, Alt+V, ...).
        // Do NOT hijack Shift+Alt+<letter> editor shortcuts (e.g. Shift+Alt+F Format Document).
        if let InputEvent::KeyDown(k) = event {
            if k.modifiers.alt && !k.modifiers.ctrl && !k.modifiers.meta && !k.modifiers.shift {
                if let KeyCode::Char(c) = k.key {
                    if self.open_menu_by_accelerator(c) {
                        return EventResult::Consumed;
                    }
                }
            }
        }

        if let Some(menu_idx) = self.open_menu_index {
            match event {
                InputEvent::KeyDown(k) => match k.key {
                    KeyCode::Escape => {
                        if self.open_submenu_parent_index.is_some() {
                            self.open_submenu_parent_index = None;
                            self.hovered_submenu_index = None;
                        } else {
                            self.close_dropdown();
                        }
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowLeft if !self.menus.is_empty() => {
                        if self.open_submenu_parent_index.is_some() {
                            self.open_submenu_parent_index = None;
                            self.hovered_submenu_index = None;
                            return EventResult::Consumed;
                        }
                        let prev = if menu_idx == 0 {
                            self.menus.len() - 1
                        } else {
                            menu_idx - 1
                        };
                        self.open_menu_index = Some(prev);
                        self.hovered_menu_index = None;
                        self.hovered_dropdown_index =
                            Self::first_selectable_index(&self.menus[prev].items);
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowRight if !self.menus.is_empty() => {
                        if self.open_submenu_parent_index.is_none() {
                            if let Some(item_idx) = self.hovered_dropdown_index {
                                if let Some(item) = self.menus[menu_idx].items.get(item_idx) {
                                    if item.has_submenu() && item.enabled {
                                        self.open_submenu_parent_index = Some(item_idx);
                                        self.hovered_submenu_index =
                                            Self::first_selectable_index(&item.submenu);
                                        return EventResult::Consumed;
                                    }
                                }
                            }
                        }
                        let next = (menu_idx + 1) % self.menus.len();
                        self.open_menu_index = Some(next);
                        self.hovered_menu_index = None;
                        self.hovered_dropdown_index =
                            Self::first_selectable_index(&self.menus[next].items);
                        self.open_submenu_parent_index = None;
                        self.hovered_submenu_index = None;
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowDown => {
                        if let Some(parent_idx) = self.open_submenu_parent_index {
                            if let Some(parent) = self.menus[menu_idx].items.get(parent_idx) {
                                self.hovered_submenu_index = Self::next_selectable_index(
                                    &parent.submenu,
                                    self.hovered_submenu_index,
                                    1,
                                );
                            }
                        } else {
                            self.hovered_dropdown_index = Self::next_selectable_index(
                                &self.menus[menu_idx].items,
                                self.hovered_dropdown_index,
                                1,
                            );
                        }
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowUp => {
                        if let Some(parent_idx) = self.open_submenu_parent_index {
                            if let Some(parent) = self.menus[menu_idx].items.get(parent_idx) {
                                self.hovered_submenu_index = Self::next_selectable_index(
                                    &parent.submenu,
                                    self.hovered_submenu_index,
                                    -1,
                                );
                            }
                        } else {
                            self.hovered_dropdown_index = Self::next_selectable_index(
                                &self.menus[menu_idx].items,
                                self.hovered_dropdown_index,
                                -1,
                            );
                        }
                        return EventResult::Consumed;
                    }
                    KeyCode::Enter => {
                        if let (Some(parent_idx), Some(sub_idx)) =
                            (self.open_submenu_parent_index, self.hovered_submenu_index)
                        {
                            if let Some(sub_item) = self.menus[menu_idx]
                                .items
                                .get(parent_idx)
                                .and_then(|p| p.submenu.get(sub_idx))
                            {
                                if sub_item.is_selectable() && !sub_item.command_id.is_empty() {
                                    self.last_action = Some(TitleBarAction::ExecuteCommand(
                                        sub_item.command_id.clone(),
                                    ));
                                    self.close_dropdown();
                                }
                            }
                            return EventResult::Consumed;
                        }
                        if let Some(item_idx) = self.hovered_dropdown_index {
                            if let Some(item) = self.menus[menu_idx].items.get(item_idx) {
                                if item.has_submenu() && item.enabled {
                                    self.open_submenu_parent_index = Some(item_idx);
                                    self.hovered_submenu_index =
                                        Self::first_selectable_index(&item.submenu);
                                    return EventResult::Consumed;
                                }
                                if item.is_selectable() && !item.command_id.is_empty() {
                                    self.last_action = Some(TitleBarAction::ExecuteCommand(
                                        item.command_id.clone(),
                                    ));
                                }
                            }
                        }
                        self.close_dropdown();
                        return EventResult::Consumed;
                    }
                    _ => {}
                },
                InputEvent::MouseMove(mm) => {
                    if let (Some(parent_idx), Some(sub_rect)) = (
                        self.open_submenu_parent_index,
                        self.submenu_rect(bar_bounds, window_bounds, &font),
                    ) {
                        if sub_rect.contains(mm.position) {
                            if let Some(parent) = self.menus[menu_idx].items.get(parent_idx) {
                                let rows = Self::entries_row_rects(&parent.submenu, sub_rect);
                                if let Some((idx, _)) =
                                    rows.into_iter().find(|(_, r)| r.contains(mm.position))
                                {
                                    if parent.submenu[idx].is_selectable() {
                                        self.hovered_submenu_index = Some(idx);
                                    }
                                }
                            }
                            return EventResult::Consumed;
                        }
                    }
                    if let Some(dd_rect) =
                        self.dropdown_rect(bar_bounds, window_bounds, menu_idx, &font)
                    {
                        if dd_rect.contains(mm.position) {
                            let rows =
                                Self::entries_row_rects(&self.menus[menu_idx].items, dd_rect);
                            if let Some((idx, _)) =
                                rows.into_iter().find(|(_, r)| r.contains(mm.position))
                            {
                                let item = &self.menus[menu_idx].items[idx];
                                if item.is_selectable() {
                                    self.hovered_dropdown_index = Some(idx);
                                    if item.has_submenu() {
                                        self.open_submenu_parent_index = Some(idx);
                                        self.hovered_submenu_index =
                                            Self::first_selectable_index(&item.submenu);
                                    } else {
                                        self.open_submenu_parent_index = None;
                                        self.hovered_submenu_index = None;
                                    }
                                }
                            }
                            return EventResult::Consumed;
                        }
                    }
                    let layout = self.compute_layout(bar_bounds, &font);
                    for (idx, r) in layout.menu_rects.iter().enumerate() {
                        if r.contains(mm.position) {
                            self.open_menu_index = Some(idx);
                            self.hovered_menu_index = Some(idx);
                            self.hovered_dropdown_index =
                                Self::first_selectable_index(&self.menus[idx].items);
                            self.open_submenu_parent_index = None;
                            self.hovered_submenu_index = None;
                            return EventResult::Consumed;
                        }
                    }
                }
                InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                    // 1. Check open nested submenu first
                    if let (Some(parent_idx), Some(sub_rect)) = (
                        self.open_submenu_parent_index,
                        self.submenu_rect(bar_bounds, window_bounds, &font),
                    ) {
                        if sub_rect.contains(mouse.position) {
                            if let Some(parent) = self.menus[menu_idx].items.get(parent_idx) {
                                let rows = Self::entries_row_rects(&parent.submenu, sub_rect);
                                if let Some((idx, _)) =
                                    rows.into_iter().find(|(_, r)| r.contains(mouse.position))
                                {
                                    let sub_item = &parent.submenu[idx];
                                    if sub_item.is_selectable() && !sub_item.command_id.is_empty() {
                                        self.last_action = Some(TitleBarAction::ExecuteCommand(
                                            sub_item.command_id.clone(),
                                        ));
                                        self.close_dropdown();
                                    }
                                }
                            }
                            return EventResult::Consumed;
                        }
                    }
                    // 2. Check primary dropdown
                    if let Some(dd_rect) =
                        self.dropdown_rect(bar_bounds, window_bounds, menu_idx, &font)
                    {
                        if dd_rect.contains(mouse.position) {
                            let rows =
                                Self::entries_row_rects(&self.menus[menu_idx].items, dd_rect);
                            if let Some((idx, _)) =
                                rows.into_iter().find(|(_, r)| r.contains(mouse.position))
                            {
                                let item = &self.menus[menu_idx].items[idx];
                                if item.has_submenu() && item.enabled {
                                    self.open_submenu_parent_index = Some(idx);
                                    self.hovered_submenu_index =
                                        Self::first_selectable_index(&item.submenu);
                                    return EventResult::Consumed;
                                }
                                if item.is_selectable() && !item.command_id.is_empty() {
                                    self.last_action = Some(TitleBarAction::ExecuteCommand(
                                        item.command_id.clone(),
                                    ));
                                }
                            }
                            self.close_dropdown();
                            return EventResult::Consumed;
                        }
                    }
                    // Clicking the same top-level menu header toggles closed
                    let layout = self.compute_layout(bar_bounds, &font);
                    if let Some(r) = layout.menu_rects.get(menu_idx) {
                        if r.contains(mouse.position) {
                            self.close_dropdown();
                            self.hovered_menu_index = Some(menu_idx);
                            return EventResult::Consumed;
                        }
                    }
                    self.close_dropdown();
                    if !bar_bounds.contains(mouse.position) {
                        return EventResult::Consumed;
                    }
                }
                _ => {}
            }
        }

        if !bar_bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        let layout = self.compute_layout(bar_bounds, &font);

        match event {
            InputEvent::MouseMove(mm) => {
                if !bar_bounds.contains(mm.position) {
                    self.hovered_menu_index = None;
                    return EventResult::Ignored;
                }
                self.hovered_menu_index = layout
                    .menu_rects
                    .iter()
                    .position(|r| r.is_finite_positive() && r.contains(mm.position));
                EventResult::Consumed
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !bar_bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                for (idx, r) in layout.menu_rects.iter().enumerate() {
                    if r.is_finite_positive() && r.contains(mouse.position) {
                        if self.open_menu_index == Some(idx) {
                            self.close_dropdown();
                        } else {
                            self.open_menu_index = Some(idx);
                            self.hovered_dropdown_index =
                                Self::first_selectable_index(&self.menus[idx].items);
                            self.open_submenu_parent_index = None;
                            self.hovered_submenu_index = None;
                        }
                        return EventResult::Consumed;
                    }
                }
                for (rect, command) in [
                    (layout.back_rect, "workbench.action.navigateBack"),
                    (layout.forward_rect, "workbench.action.navigateForward"),
                    (
                        layout.command_center_rect,
                        "workbench.action.quickOpenWithModes",
                    ),
                ] {
                    if rect.is_finite_positive() && rect.contains(mouse.position) {
                        self.close_dropdown();
                        if self.is_command_enabled(command) {
                            self.last_action =
                                Some(TitleBarAction::ExecuteCommand(command.to_string()));
                        }
                        return EventResult::Consumed;
                    }
                }
                if layout.toggle_primary_rect.is_finite_positive()
                    && layout.toggle_primary_rect.contains(mouse.position)
                {
                    self.last_action = Some(TitleBarAction::TogglePrimarySidebar);
                    return EventResult::Consumed;
                }
                if layout.toggle_panel_rect.is_finite_positive()
                    && layout.toggle_panel_rect.contains(mouse.position)
                {
                    self.last_action = Some(TitleBarAction::TogglePanel);
                    return EventResult::Consumed;
                }
                if layout.toggle_secondary_rect.is_finite_positive()
                    && layout.toggle_secondary_rect.contains(mouse.position)
                {
                    self.last_action = Some(TitleBarAction::ToggleSecondarySidebar);
                    return EventResult::Consumed;
                }
                if layout.minimize_rect.is_finite_positive()
                    && layout.minimize_rect.contains(mouse.position)
                {
                    self.last_action = Some(TitleBarAction::MinimizeWindow);
                    return EventResult::Consumed;
                }
                if layout.maximize_rect.is_finite_positive()
                    && layout.maximize_rect.contains(mouse.position)
                {
                    self.last_action = Some(TitleBarAction::MaximizeOrRestoreWindow);
                    return EventResult::Consumed;
                }
                if layout.close_rect.is_finite_positive()
                    && layout.close_rect.contains(mouse.position)
                {
                    self.last_action = Some(TitleBarAction::CloseWindow);
                    return EventResult::Consumed;
                }
                if mouse.is_double_click() {
                    self.last_action = Some(TitleBarAction::MaximizeOrRestoreWindow);
                } else {
                    self.last_action = Some(TitleBarAction::DragWindow);
                }
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }

    /// Returns the appropriate mouse cursor shape for `pos` over the title bar or its open dropdown/submenu.
    pub fn cursor_shape_at(
        &self,
        pos: Point,
        bar_bounds: Rect,
        window_bounds: Rect,
    ) -> CursorShape {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return CursorShape::Default;
        }
        let font = self.last_font.read();
        if let Some(sub_rect) = self.submenu_rect(bar_bounds, window_bounds, &font) {
            if sub_rect.contains(pos) {
                return CursorShape::Pointer;
            }
        }
        if let Some(menu_idx) = self.open_menu_index {
            if let Some(dd_rect) =
                self.dropdown_rect(bar_bounds, window_bounds, menu_idx, &font)
            {
                if dd_rect.contains(pos) {
                    return CursorShape::Pointer;
                }
            }
        }
        if !bar_bounds.is_finite_positive() || !bar_bounds.contains(pos) {
            return CursorShape::Default;
        }
        let layout = self.compute_layout(bar_bounds, &font);
        if layout
            .menu_rects
            .iter()
            .any(|r| r.is_finite_positive() && r.contains(pos))
        {
            return CursorShape::Pointer;
        }
        for rect in [
            layout.back_rect,
            layout.forward_rect,
            layout.command_center_rect,
            layout.toggle_primary_rect,
            layout.toggle_panel_rect,
            layout.toggle_secondary_rect,
            layout.minimize_rect,
            layout.maximize_rect,
            layout.close_rect,
        ] {
            if rect.is_finite_positive() && rect.contains(pos) {
                return CursorShape::Pointer;
            }
        }
        CursorShape::Default
    }
}

impl View for TitleBarView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        self.render_bar(bounds, theme, font, scene);
        self.render_dropdown(bounds, bounds, theme, font, scene);
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        self.dispatch_event_with_overlay(event, bounds, bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseEvent};

    #[test]
    fn test_titlebar_menus_dropdown_layout_and_window_controls() {
        let mut tb = TitleBarView::new();
        let font = FontMetrics::default_monospace();
        let bar_bounds = Rect::from_xywh(0.0, 0.0, 1200.0, TitleBarView::HEIGHT);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);

        let layout = tb.compute_layout(bar_bounds, &font);
        assert_eq!(layout.menu_rects.len(), 8);

        // Open "View" menu (index 3)
        let view_center = Point::new(
            (layout.menu_rects[3].min_x() + layout.menu_rects[3].max_x()) * 0.5,
            (layout.menu_rects[3].min_y() + layout.menu_rects[3].max_y()) * 0.5,
        );
        assert_eq!(
            tb.dispatch_event_with_overlay(
                &InputEvent::MouseDown(MouseEvent::new(view_center, MouseButton::Left)),
                bar_bounds,
                win_bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(tb.open_menu_index, Some(3));

        // Render bar & dropdown into Scene
        let mut scene = Scene::new();
        let theme = WorkbenchThemeStyles::dark_default();
        tb.render_bar(bar_bounds, &theme, &font, &mut scene);
        tb.render_dropdown(bar_bounds, win_bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("File"));
        assert!(scene.contains_text("Zen Mode"));

        // Click first dropdown item ("Command Palette...")
        let dd = tb.dropdown_rect(bar_bounds, win_bounds, 3, &font).unwrap();
        let first_item_pt = Point::new(dd.min_x() + 20.0, dd.min_y() + 12.0);
        assert_eq!(
            tb.dispatch_event_with_overlay(
                &InputEvent::MouseDown(MouseEvent::new(first_item_pt, MouseButton::Left)),
                bar_bounds,
                win_bounds
            ),
            EventResult::Consumed
        );
        assert!(!tb.is_dropdown_open());
        assert_eq!(
            tb.take_action(),
            Some(TitleBarAction::ExecuteCommand(
                "workbench.action.showCommands".to_string()
            ))
        );

        // Keyboard reopen + Escape closes cleanly
        tb.open_menu_index = Some(0);
        tb.dispatch_event_with_overlay(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bar_bounds,
            win_bounds,
        );
        assert!(!tb.is_dropdown_open());

        // Layout toggle & window control clicks
        let sec_center = Point::new(
            (layout.toggle_secondary_rect.min_x() + layout.toggle_secondary_rect.max_x()) * 0.5,
            16.0,
        );
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseDown(MouseEvent::new(sec_center, MouseButton::Left)),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.take_action(), Some(TitleBarAction::ToggleSecondarySidebar));

        let close_center = Point::new(
            (layout.close_rect.min_x() + layout.close_rect.max_x()) * 0.5,
            16.0,
        );
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseDown(MouseEvent::new(close_center, MouseButton::Left)),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.take_action(), Some(TitleBarAction::CloseWindow));

        // The command center sits between the menus and the layout buttons.
        let center = layout.command_center_rect;
        assert!(center.is_finite_positive());
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(center.min_x() + 4.0, 16.0),
                MouseButton::Left,
            )),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(
            tb.take_action(),
            Some(TitleBarAction::ExecuteCommand(
                "workbench.action.quickOpenWithModes".to_string()
            ))
        );

        // Empty bar drag & double-click maximize
        let drag_pt = Point::new(layout.toggle_primary_rect.min_x() - 4.0, 16.0);
        assert_eq!(
            tb.cursor_shape_at(drag_pt, bar_bounds, win_bounds),
            CursorShape::Default
        );
        assert_eq!(
            tb.cursor_shape_at(close_center, bar_bounds, win_bounds),
            CursorShape::Pointer
        );
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseDown(MouseEvent::new(drag_pt, MouseButton::Left)),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.take_action(), Some(TitleBarAction::DragWindow));
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseDown(
                MouseEvent::new(drag_pt, MouseButton::Left).with_click_count(2),
            ),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(
            tb.take_action(),
            Some(TitleBarAction::MaximizeOrRestoreWindow)
        );

        // macOS custom configuration insets menus for traffic lights and hides right min/max/close buttons
        tb.configure_for_macos_custom();
        let mac_layout = tb.compute_layout(bar_bounds, &font);
        assert!(mac_layout.menu_rects[0].min_x() >= TitleBarView::MACOS_TRAFFIC_LIGHT_INSET);
        assert!(!mac_layout.close_rect.is_finite_positive());
        assert!(!mac_layout.maximize_rect.is_finite_positive());
        assert!(!mac_layout.minimize_rect.is_finite_positive());
    }

    #[test]
    fn test_titlebar_accelerators_nested_submenus_checkmarks_and_snap_layouts_rect() {
        let mut tb = TitleBarView::new();
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bar_bounds = Rect::from_xywh(0.0, 0.0, 1200.0, TitleBarView::HEIGHT);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);

        // Windows 11 Snap Layouts maximize button rect accessor
        let max_rect = tb.maximize_button_rect(bar_bounds).expect("maximize rect");
        assert!(max_rect.is_finite_positive());
        assert!(max_rect.max_x() < bar_bounds.max_x());

        // Dynamic checkmarks & disabled states
        tb.sync_dynamic_state(&MenuBarDynamicState {
            zen_mode: true,
            word_wrap: true,
            has_active_editor: false,
            ..Default::default()
        });
        assert_eq!(tb.checked_commands.get("editor.action.toggleWordWrap"), Some(&true));
        assert_eq!(tb.enabled_commands.get("workbench.action.files.save"), Some(&false));

        // Alt+V opens View menu directly via accelerator
        let mut alt = Modifiers::none();
        alt.alt = true;
        assert_eq!(
            tb.dispatch_event_with_overlay(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('v'), alt)),
                bar_bounds,
                win_bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(tb.open_menu_index, Some(3));

        // Navigate down past separator to "Appearance" submenu and open via ArrowRight
        let down = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none()));
        tb.dispatch_event_with_overlay(&down, bar_bounds, win_bounds); // Open View...
        tb.dispatch_event_with_overlay(&down, bar_bounds, win_bounds); // skips separator -> Appearance
        let right = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none()));
        tb.dispatch_event_with_overlay(&right, bar_bounds, win_bounds);
        assert!(tb.open_submenu_parent_index.is_some());

        // Render dropdown + nested submenu -> contains Full Screen and Centered Layout
        let mut scene = Scene::new();
        tb.render_dropdown(bar_bounds, win_bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Appearance"));
        assert!(scene.contains_text("Centered Layout"));

        // Enter executes first item in Appearance submenu ("Full Screen")
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));
        tb.dispatch_event_with_overlay(&enter, bar_bounds, win_bounds);
        assert!(!tb.is_dropdown_open());
        assert_eq!(
            tb.take_action(),
            Some(TitleBarAction::ExecuteCommand(
                "workbench.action.toggleFullScreen".to_string()
            ))
        );

        // Recent workspaces dynamically populate File > Open Recent
        tb.set_recent_workspaces(&[PathBuf::from("/proj/alpha"), PathBuf::from("/proj/beta")]);
        let recent_entry = tb.menus[0]
            .items
            .iter()
            .find(|e| e.label == "Open Recent")
            .unwrap();
        assert!(recent_entry.submenu.iter().any(|e| e.label == "alpha"));
        assert!(recent_entry.submenu.iter().any(|e| e.label == "beta"));
    }

    #[test]
    fn test_titlebar_shift_alt_does_not_hijack_editor_shortcuts() {
        let mut tb = TitleBarView::new();
        let bar_bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 32.0);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        let mut shift_alt = Modifiers::none();
        shift_alt.alt = true;
        shift_alt.shift = true;

        // Shift+Alt+F (Format Document) & Shift+Alt+A (Toggle Block Comment) must NOT open menus
        assert_eq!(
            tb.dispatch_event_with_overlay(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('f'), shift_alt)),
                bar_bounds,
                win_bounds,
            ),
            EventResult::Ignored
        );
        assert_eq!(tb.open_menu_index, None);

        assert_eq!(
            tb.dispatch_event_with_overlay(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('a'), shift_alt)),
                bar_bounds,
                win_bounds,
            ),
            EventResult::Ignored
        );
        assert_eq!(tb.open_menu_index, None);

        // Plain Alt+F still opens File menu
        let mut alt_only = Modifiers::none();
        alt_only.alt = true;
        assert_eq!(
            tb.dispatch_event_with_overlay(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('f'), alt_only)),
                bar_bounds,
                win_bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(tb.open_menu_index, Some(0));
    }

    #[test]
    fn test_titlebar_hit_test_and_cursor_match_rendered_font() {
        use rustcode_platform::render::MouseMoveEvent;

        let mut tb = TitleBarView::new();
        let theme = WorkbenchThemeStyles::dark_default();
        let bar_bounds = Rect::from_xywh(0.0, 0.0, 1920.0, TitleBarView::HEIGHT);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1920.0, 1080.0);

        let default_font = FontMetrics::default_monospace();
        let ui_font = FontMetrics::new("Segoe UI", 10.0);
        let stale_layout = tb.compute_layout(bar_bounds, &default_font);
        let rendered_layout = tb.compute_layout(bar_bounds, &ui_font);
        let help_idx = tb.menus.len() - 1;
        assert_eq!(tb.menus[help_idx].id, "Help");

        let stale_help = stale_layout.menu_rects[help_idx];
        let rendered_help = rendered_layout.menu_rects[help_idx];
        assert!(
            stale_help.min_x() > rendered_help.max_x(),
            "stale monospace Help rect ({stale_help:?}) should sit right of narrower rendered Help rect ({rendered_help:?})"
        );
        assert!(
            stale_help.max_x() < rendered_layout.back_rect.min_x(),
            "stale Help rect ({stale_help:?}) should lie in empty bar space before back button ({:?})",
            rendered_layout.back_rect
        );

        let mut scene = Scene::new();
        tb.render_bar(bar_bounds, &theme, &ui_font, &mut scene);

        // Pointer in the blank area where the stale monospace Help rect used to be.
        let stale_center = Point::new(
            (stale_help.min_x() + stale_help.max_x()) * 0.5,
            (stale_help.min_y() + stale_help.max_y()) * 0.5,
        );
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: stale_center,
            }),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.hovered_menu_index, None);
        assert_eq!(
            tb.cursor_shape_at(stale_center, bar_bounds, win_bounds),
            CursorShape::Default
        );

        // Pointer over the actual rendered Help rect highlights and opens Help.
        let rendered_center = Point::new(
            (rendered_help.min_x() + rendered_help.max_x()) * 0.5,
            (rendered_help.min_y() + rendered_help.max_y()) * 0.5,
        );
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: rendered_center,
            }),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.hovered_menu_index, Some(help_idx));
        assert_eq!(
            tb.cursor_shape_at(rendered_center, bar_bounds, win_bounds),
            CursorShape::Pointer
        );
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseDown(MouseEvent::new(rendered_center, MouseButton::Left)),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.open_menu_index, Some(help_idx));

        // Clicking the open Help header toggles it closed while keeping hover on Help.
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseDown(MouseEvent::new(rendered_center, MouseButton::Left)),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.open_menu_index, None);
        assert_eq!(tb.hovered_menu_index, Some(help_idx));
    }

    #[test]
    fn test_titlebar_hover_clears_on_close_and_keyboard_switch() {
        use rustcode_platform::render::MouseMoveEvent;

        let mut tb = TitleBarView::new();
        let font = FontMetrics::default_monospace();
        let bar_bounds = Rect::from_xywh(0.0, 0.0, 1280.0, TitleBarView::HEIGHT);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let layout = tb.compute_layout(bar_bounds, &font);

        // Hover File, then open Help with Alt+H -> File must not stay hovered.
        let file_center = Point::new(
            (layout.menu_rects[0].min_x() + layout.menu_rects[0].max_x()) * 0.5,
            16.0,
        );
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: file_center,
            }),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.hovered_menu_index, Some(0));

        let mut alt = Modifiers::none();
        alt.alt = true;
        tb.dispatch_event_with_overlay(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('h'), alt)),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.open_menu_index, Some(tb.menus.len() - 1));
        assert_eq!(tb.hovered_menu_index, None);

        // Escape closes without leaving Help highlighted.
        tb.dispatch_event_with_overlay(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.open_menu_index, None);
        assert_eq!(tb.hovered_menu_index, None);

        // Hover + open File, then ArrowRight to Edit clears stale File hover.
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: file_center,
            }),
            bar_bounds,
            win_bounds,
        );
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseDown(MouseEvent::new(file_center, MouseButton::Left)),
            bar_bounds,
            win_bounds,
        );
        tb.dispatch_event_with_overlay(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.open_menu_index, Some(1));
        assert_eq!(tb.hovered_menu_index, None);

        // Clicking outside the bar closes dropdown and clears hover.
        tb.hovered_menu_index = Some(1);
        tb.dispatch_event_with_overlay(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(600.0, 400.0), MouseButton::Left)),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(tb.open_menu_index, None);
        assert_eq!(tb.hovered_menu_index, None);
    }

    #[test]
    fn go_menu_has_switch_editor_and_switch_group() {
        let tb = TitleBarView::new();
        let go_menu = tb.menus.iter().find(|m| m.id == "Go").unwrap();
        let submenu = |label: &str| {
            go_menu
                .items
                .iter()
                .find(|i| i.label == label && !i.submenu.is_empty())
                .map(|i| i.submenu.clone())
                .unwrap_or_else(|| panic!("Go > {label} submenu"))
        };
        let editors = submenu("Switch Editor");
        assert!(editors
            .iter()
            .any(|i| i.command_id == "workbench.action.nextEditor" && i.shortcut == "Ctrl+PageDown"));
        let groups = submenu("Switch Group");
        assert!(groups
            .iter()
            .any(|i| i.command_id == "workbench.action.focusFirstEditorGroup" && i.label == "Group 1"));
    }

    #[test]
    fn test_go_menu_change_navigation_shortcuts_match_vscode() {
        let tb = TitleBarView::new();
        let go_menu = tb
            .menus
            .iter()
            .find(|m| m.id == "Go")
            .expect("Go menu must exist");
        let next = go_menu
            .items
            .iter()
            .find(|i| i.command_id == "workbench.action.editor.nextChange")
            .expect("Go > Next Change item must exist");
        let prev = go_menu
            .items
            .iter()
            .find(|i| i.command_id == "workbench.action.editor.previousChange")
            .expect("Go > Previous Change item must exist");
        assert_eq!(next.label, "Next Change");
        assert_eq!(next.shortcut, "Alt+F5");
        assert_eq!(prev.label, "Previous Change");
        assert_eq!(prev.shortcut, "Shift+Alt+F5");
    }

    fn find_entry<'a>(menus: &'a [TopLevelMenu], command: &str) -> &'a MenuBarEntry {
        fn walk<'a>(entries: &'a [MenuBarEntry], command: &str) -> Option<&'a MenuBarEntry> {
            entries.iter().find_map(|e| {
                if e.command_id == command {
                    Some(e)
                } else {
                    walk(&e.submenu, command)
                }
            })
        }
        menus
            .iter()
            .find_map(|m| walk(&m.items, command))
            .unwrap_or_else(|| panic!("menu entry {command}"))
    }

    #[test]
    fn menu_items_whose_precondition_is_false_are_greyed_out_and_not_selectable() {
        let mut tb = TitleBarView::new();
        // No debug session, no history, no terminal.
        tb.sync_command_preconditions(&|_| false);
        for cmd in [
            "workbench.action.debug.stop",
            "workbench.action.debug.restart",
            "workbench.action.debug.stepOver",
            "workbench.action.debug.stepInto",
            "workbench.action.debug.stepOut",
            "workbench.action.debug.continue",
            "workbench.action.navigateBack",
            "workbench.action.navigateForward",
            "workbench.action.terminal.split",
        ] {
            assert!(!find_entry(&tb.menus, cmd).is_selectable(), "{cmd} must be greyed out");
        }
        // Items without a precondition stay usable.
        assert!(find_entry(&tb.menus, "editor.debug.action.toggleBreakpoint").is_selectable());
        assert!(find_entry(&tb.menus, "workbench.action.debug.start").is_selectable());

        // Disabled rows are drawn in the disabled foreground, enabled ones are not.
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bar_bounds = Rect::from_xywh(0.0, 0.0, 1200.0, TitleBarView::HEIGHT);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);
        assert!(tb.open_menu_by_accelerator('r'));
        let mut scene = Scene::new();
        tb.render_dropdown(bar_bounds, win_bounds, &theme, &font, &mut scene);
        let color_of = |label: &str| {
            scene
                .glyph_runs()
                .into_iter()
                .find(|g| g.text == label)
                .map(|g| g.color)
                .unwrap_or_else(|| panic!("{label} drawn"))
        };
        assert_eq!(color_of("Step Over"), disabled_menu_fg(&theme));
        assert_eq!(color_of("Toggle Breakpoint"), theme.command_palette_fg);
        // Keyboard navigation skips greyed-out rows.
        let run = tb.menus.iter().find(|m| m.accelerator == Some('r')).unwrap();
        let first = TitleBarView::first_selectable_index(&run.items).unwrap();
        assert!(run.items[first].is_selectable());

        // A paused session enables the stepping commands again.
        tb.sync_command_preconditions(&|expr| {
            matches!(expr, "inDebugMode" | "debugState == 'stopped'" | "debugState != 'inactive'")
        });
        assert!(find_entry(&tb.menus, "workbench.action.debug.stepOver").is_selectable());
        assert!(find_entry(&tb.menus, "workbench.action.debug.stop").is_selectable());
        assert!(!find_entry(&tb.menus, "workbench.action.navigateBack").is_selectable());
    }
}
