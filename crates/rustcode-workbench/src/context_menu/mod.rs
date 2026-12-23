//! VS Code `contributes.menus` registry and context menu overlay view.
//!
//! Supports all major VS Code menu locations, fail-closed `ContextKeyExpr` `when`
//! clause evaluation, VS Code `group@order` sorting with auto-inserted separators,
//! and arbitrarily nested viewport-clamped submenus.

use parking_lot::RwLock;
use rustcode_base::context_key::{ContextKeyExpr, ContextKeyService};
use rustcode_ext_host::manifest::{MenuContribution, SubmenuContribution};
use rustcode_platform::render::{
    EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Standard VS Code menu contribution locations plus `Custom(String)` for
/// extension-contributed submenu IDs or custom menu surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MenuLocation {
    EditorContext,
    EditorTitle,
    EditorTitleContext,
    EditorTitleRun,
    EditorLineNumberContext,
    ExplorerContext,
    ScmTitle,
    ScmResourceGroupContext,
    /// Legacy alias for `"scm/resourceState/context"`.
    ScmResourceState,
    ScmResourceStateContext,
    ScmResourceFolderContext,
    ScmChangeTitle,
    ScmSourceControl,
    ViewTitle,
    ViewItemContext,
    TerminalContext,
    TerminalTitleContext,
    DebugCallstackContext,
    DebugVariablesContext,
    DebugWatchContext,
    DebugToolbar,
    TestingItemContext,
    TimelineItemContext,
    PanelTitle,
    StatusBarItemContext,
    CommandPalette,
    MenubarFile,
    MenubarEdit,
    MenubarSelection,
    MenubarView,
    MenubarGo,
    MenubarRun,
    MenubarTerminal,
    MenubarHelp,
    Custom(String),
}

impl MenuLocation {
    pub fn as_id(&self) -> &str {
        match self {
            Self::EditorContext => "editor/context",
            Self::EditorTitle => "editor/title",
            Self::EditorTitleContext => "editor/title/context",
            Self::EditorTitleRun => "editor/title/run",
            Self::EditorLineNumberContext => "editor/lineNumber/context",
            Self::ExplorerContext => "explorer/context",
            Self::ScmTitle => "scm/title",
            Self::ScmResourceGroupContext => "scm/resourceGroup/context",
            Self::ScmResourceState | Self::ScmResourceStateContext => "scm/resourceState/context",
            Self::ScmResourceFolderContext => "scm/resourceFolder/context",
            Self::ScmChangeTitle => "scm/change/title",
            Self::ScmSourceControl => "scm/sourceControl",
            Self::ViewTitle => "view/title",
            Self::ViewItemContext => "view/item/context",
            Self::TerminalContext => "terminal/context",
            Self::TerminalTitleContext => "terminal/title/context",
            Self::DebugCallstackContext => "debug/callstack/context",
            Self::DebugVariablesContext => "debug/variables/context",
            Self::DebugWatchContext => "debug/watch/context",
            Self::DebugToolbar => "debug/toolBar",
            Self::TestingItemContext => "testing/item/context",
            Self::TimelineItemContext => "timeline/item/context",
            Self::PanelTitle => "panel/title",
            Self::StatusBarItemContext => "statusBar/item/context",
            Self::CommandPalette => "commandPalette",
            Self::MenubarFile => "menubar/file",
            Self::MenubarEdit => "menubar/edit",
            Self::MenubarSelection => "menubar/selection",
            Self::MenubarView => "menubar/view",
            Self::MenubarGo => "menubar/go",
            Self::MenubarRun => "menubar/run",
            Self::MenubarTerminal => "menubar/terminal",
            Self::MenubarHelp => "menubar/help",
            Self::Custom(s) => s.as_str(),
        }
    }

    /// Parses a VS Code menu location identifier string into a typed `MenuLocation`.
    pub fn from_id(id: &str) -> Self {
        match id.trim() {
            "editor/context" => Self::EditorContext,
            "editor/title" => Self::EditorTitle,
            "editor/title/context" => Self::EditorTitleContext,
            "editor/title/run" => Self::EditorTitleRun,
            "editor/lineNumber/context" => Self::EditorLineNumberContext,
            "explorer/context" => Self::ExplorerContext,
            "scm/title" => Self::ScmTitle,
            "scm/resourceGroup/context" => Self::ScmResourceGroupContext,
            "scm/resourceState/context" => Self::ScmResourceStateContext,
            "scm/resourceFolder/context" => Self::ScmResourceFolderContext,
            "scm/change/title" => Self::ScmChangeTitle,
            "scm/sourceControl" => Self::ScmSourceControl,
            "view/title" => Self::ViewTitle,
            "view/item/context" => Self::ViewItemContext,
            "terminal/context" => Self::TerminalContext,
            "terminal/title/context" => Self::TerminalTitleContext,
            "debug/callstack/context" => Self::DebugCallstackContext,
            "debug/variables/context" => Self::DebugVariablesContext,
            "debug/watch/context" => Self::DebugWatchContext,
            "debug/toolBar" => Self::DebugToolbar,
            "testing/item/context" => Self::TestingItemContext,
            "timeline/item/context" => Self::TimelineItemContext,
            "panel/title" => Self::PanelTitle,
            "statusBar/item/context" => Self::StatusBarItemContext,
            "commandPalette" => Self::CommandPalette,
            "menubar/file" => Self::MenubarFile,
            "menubar/edit" => Self::MenubarEdit,
            "menubar/selection" => Self::MenubarSelection,
            "menubar/view" => Self::MenubarView,
            "menubar/go" => Self::MenubarGo,
            "menubar/run" => Self::MenubarRun,
            "menubar/terminal" => Self::MenubarTerminal,
            "menubar/help" => Self::MenubarHelp,
            other => Self::Custom(other.to_string()),
        }
    }

    /// Returns every standard VS Code menu location wired into the registry.
    pub fn all_standard() -> Vec<Self> {
        vec![
            Self::EditorContext,
            Self::EditorTitle,
            Self::EditorTitleContext,
            Self::EditorTitleRun,
            Self::EditorLineNumberContext,
            Self::ExplorerContext,
            Self::ScmTitle,
            Self::ScmResourceGroupContext,
            Self::ScmResourceStateContext,
            Self::ScmResourceFolderContext,
            Self::ScmChangeTitle,
            Self::ScmSourceControl,
            Self::ViewTitle,
            Self::ViewItemContext,
            Self::TerminalContext,
            Self::TerminalTitleContext,
            Self::DebugCallstackContext,
            Self::DebugVariablesContext,
            Self::DebugWatchContext,
            Self::DebugToolbar,
            Self::TestingItemContext,
            Self::TimelineItemContext,
            Self::PanelTitle,
            Self::StatusBarItemContext,
            Self::CommandPalette,
            Self::MenubarFile,
            Self::MenubarEdit,
            Self::MenubarSelection,
            Self::MenubarView,
            Self::MenubarGo,
            Self::MenubarRun,
            Self::MenubarTerminal,
            Self::MenubarHelp,
        ]
    }
}

/// Fail-closed evaluation of a menu `when` clause using `ContextKeyExpr`.
///
/// - `None` or whitespace-only evaluates to `true`.
/// - Syntax errors fail closed (`false`).
pub fn evaluate_menu_when(context_keys: &ContextKeyService, when: Option<&str>) -> bool {
    let Some(raw) = when.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    ContextKeyExpr::parse(raw).is_ok_and(|expr| expr.evaluate(context_keys))
}

fn reveal_in_os_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Reveal in Finder"
    }
    #[cfg(target_os = "linux")]
    {
        "Open Containing Folder"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        "Reveal in File Explorer"
    }
}

/// Target editor tab captured when opening `editor/title/context`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabContextTarget {
    pub group_id: usize,
    pub tab_index: usize,
    pub uri: String,
    pub path: Option<PathBuf>,
    pub is_pinned: bool,
    pub is_preview: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredMenuItem {
    pub command: String,
    pub label: String,
    pub shortcut: Option<String>,
    pub when: Option<String>,
    pub group: String,
    pub order: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuDisplayEntry {
    Item {
        command: String,
        label: String,
        shortcut: Option<String>,
    },
    Submenu {
        id: String,
        label: String,
        entries: Vec<MenuDisplayEntry>,
    },
    Separator,
}

impl MenuDisplayEntry {
    pub fn is_selectable(&self) -> bool {
        matches!(self, Self::Item { .. } | Self::Submenu { .. })
    }
}

#[derive(Debug, Clone)]
pub struct ContextMenuRegistry {
    items_by_location: HashMap<String, Vec<RegisteredMenuItem>>,
    submenus: HashMap<String, SubmenuContribution>,
}

/// Fluent builder for registering items and submenus into a single `MenuLocation`.
pub struct ContextMenuBuilder<'a> {
    registry: &'a mut ContextMenuRegistry,
    location: String,
}

impl<'a> ContextMenuBuilder<'a> {
    pub fn item(
        self,
        command: &str,
        label: &str,
        shortcut: Option<&str>,
        when: Option<&str>,
        group_spec: &str,
    ) -> Self {
        self.registry.push_or_update_item(
            &self.location,
            command,
            label,
            shortcut,
            when,
            group_spec,
        );
        self
    }

    pub fn submenu(
        self,
        submenu_id: &str,
        label: &str,
        when: Option<&str>,
        group_spec: &str,
    ) -> Self {
        self.registry.register_submenu_link(
            &MenuLocation::Custom(self.location.clone()),
            submenu_id,
            label,
            when,
            group_spec,
        );
        self
    }
}

impl Default for ContextMenuRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_group_and_order(raw: Option<&str>) -> (String, i32) {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return ("z_extension".to_string(), i32::MAX);
    };
    if let Some((grp, ord_str)) = s.split_once('@') {
        let ord = ord_str.trim().parse::<i32>().unwrap_or(i32::MAX);
        (grp.trim().to_string(), ord)
    } else {
        (s.to_string(), i32::MAX)
    }
}

fn humanize_command_id(command_id: &str) -> String {
    let tail = command_id.rsplit('.').next().unwrap_or(command_id);
    let mut out = String::new();
    for (idx, ch) in tail.chars().enumerate() {
        if idx == 0 {
            for uc in ch.to_uppercase() {
                out.push(uc);
            }
        } else if ch.is_uppercase() && !out.ends_with(' ') {
            out.push(' ');
            out.push(ch);
        } else if ch == '_' || ch == '-' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

impl ContextMenuRegistry {
    pub fn new() -> Self {
        let mut reg = Self {
            items_by_location: HashMap::new(),
            submenus: HashMap::new(),
        };
        reg.seed_builtin_menus();
        reg
    }

    /// Returns a fluent builder targeting `location`.
    pub fn builder(&mut self, location: MenuLocation) -> ContextMenuBuilder<'_> {
        ContextMenuBuilder {
            location: location.as_id().to_string(),
            registry: self,
        }
    }

    /// Returns all currently registered menu location IDs.
    pub fn registered_locations(&self) -> Vec<&str> {
        let mut locs: Vec<&str> = self.items_by_location.keys().map(String::as_str).collect();
        locs.sort_unstable();
        locs
    }

    /// Registers or updates a single command item at `location`.
    pub fn register_item(
        &mut self,
        location: &MenuLocation,
        command: &str,
        label: &str,
        shortcut: Option<&str>,
        when: Option<&str>,
        group_spec: &str,
    ) {
        self.push_or_update_item(location.as_id(), command, label, shortcut, when, group_spec);
    }

    /// Registers a submenu definition and inserts a link to it inside `location`.
    pub fn register_submenu_link(
        &mut self,
        location: &MenuLocation,
        submenu_id: &str,
        label: &str,
        when: Option<&str>,
        group_spec: &str,
    ) {
        let trimmed = submenu_id.trim();
        if trimmed.is_empty() {
            return;
        }
        self.submenus
            .entry(trimmed.to_string())
            .or_insert_with(|| SubmenuContribution {
                id: trimmed.to_string(),
                label: label.to_string(),
                icon: None,
            });
        let cmd_key = format!("submenu:{}", trimmed);
        self.push_or_update_item(location.as_id(), &cmd_key, label, None, when, group_spec);
    }

    pub fn register_submenus(&mut self, submenus: &[SubmenuContribution]) {
        for sm in submenus {
            if !sm.id.trim().is_empty() {
                self.submenus.insert(sm.id.clone(), sm.clone());
            }
        }
    }

    pub fn get_submenu(&self, id: &str) -> Option<&SubmenuContribution> {
        self.submenus.get(id)
    }

    fn push_or_update_item(
        &mut self,
        location: &str,
        command: &str,
        label: &str,
        shortcut: Option<&str>,
        when: Option<&str>,
        group_spec: &str,
    ) {
        let (group, order) = parse_group_and_order(Some(group_spec));
        let bucket = self
            .items_by_location
            .entry(location.to_string())
            .or_default();
        if let Some(existing) = bucket.iter_mut().find(|i| i.command == command) {
            existing.label = label.to_string();
            existing.shortcut = shortcut.map(ToString::to_string);
            existing.when = when.map(ToString::to_string);
            existing.group = group;
            existing.order = order;
        } else {
            bucket.push(RegisteredMenuItem {
                command: command.to_string(),
                label: label.to_string(),
                shortcut: shortcut.map(ToString::to_string),
                when: when.map(ToString::to_string),
                group,
                order,
            });
        }
    }

    fn push_builtin(
        &mut self,
        location: &str,
        command: &str,
        label: &str,
        shortcut: Option<&str>,
        when: Option<&str>,
        group_spec: &str,
    ) {
        self.push_or_update_item(location, command, label, shortcut, when, group_spec);
    }

    fn seed_builtin_menus(&mut self) {
        // Editor context menu (preserve navigation@1..3 ordering for callers/tests)
        self.push_builtin(
            "editor/context",
            "editor.action.revealDefinition",
            "Go to Definition",
            Some("F12"),
            None,
            "navigation@1",
        );
        self.push_builtin(
            "editor/context",
            "editor.action.goToReferences",
            "Find All References",
            Some("Shift+F12"),
            None,
            "navigation@2",
        );
        self.push_builtin(
            "editor/context",
            "editor.action.peekDefinition",
            "Peek Definition",
            Some("Alt+F12"),
            None,
            "navigation@3",
        );
        self.push_builtin(
            "editor/context",
            "editor.action.rename",
            "Rename Symbol",
            Some("F2"),
            Some("!editorReadonly"),
            "1_modification@1",
        );
        self.push_builtin(
            "editor/context",
            "editor.action.formatDocument",
            "Format Document",
            Some("Shift+Alt+F"),
            Some("!editorReadonly"),
            "1_modification@2",
        );
        self.push_builtin(
            "editor/context",
            "editor.action.quickFix",
            "Quick Fix...",
            Some("Ctrl+."),
            None,
            "1_modification@3",
        );
        self.push_builtin(
            "editor/context",
            "editor.action.commentLine",
            "Toggle Line Comment",
            Some("Ctrl+/"),
            None,
            "1_modification@4",
        );
        // VS Code's remaining editor context menu groups: modification, clipboard, commands.
        for (command, label, shortcut, when, group) in [
            (
                "editor.action.changeAll",
                "Change All Occurrences",
                Some("Ctrl+F2"),
                Some("!editorReadonly"),
                "1_modification@5",
            ),
            (
                "editor.action.refactor",
                "Refactor...",
                Some("Ctrl+Shift+R"),
                Some("!editorReadonly"),
                "1_modification@6",
            ),
            (
                "editor.action.sourceAction",
                "Source Action...",
                None,
                Some("!editorReadonly"),
                "1_modification@7",
            ),
            (
                "editor.action.clipboardCutAction",
                "Cut",
                Some("Ctrl+X"),
                Some("!editorReadonly"),
                "9_cutcopypaste@1",
            ),
            ("editor.action.clipboardCopyAction", "Copy", Some("Ctrl+C"), None, "9_cutcopypaste@2"),
            (
                "editor.action.clipboardPasteAction",
                "Paste",
                Some("Ctrl+V"),
                Some("!editorReadonly"),
                "9_cutcopypaste@3",
            ),
            ("actions.find", "Find", Some("Ctrl+F"), None, "9_cutcopypaste@4"),
            (
                "workbench.action.showCommands",
                "Command Palette...",
                Some("Ctrl+Shift+P"),
                None,
                "z_commands@1",
            ),
        ] {
            self.push_builtin("editor/context", command, label, shortcut, when, group);
        }

        // Editor title toolbar & tab title context menu
        self.push_builtin(
            "editor/title",
            "workbench.action.splitEditor",
            "Split Editor Right",
            Some("Ctrl+\\"),
            None,
            "navigation@1",
        );
        self.push_builtin(
            "editor/title",
            "workbench.action.closeAllEditors",
            "Close All Editors",
            None,
            None,
            "1_close@1",
        );
        // Tab context menu (`editor/title/context`) in VS Code's canonical groups and order.
        let reveal_label = reveal_in_os_label();
        for (command, label, shortcut, when, group) in [
            (
                "workbench.action.closeActiveEditor",
                "Close",
                Some("Ctrl+W"),
                None,
                "1_close@10",
            ),
            (
                "workbench.action.closeOtherEditors",
                "Close Others",
                None,
                None,
                "1_close@20",
            ),
            (
                "workbench.action.closeEditorsToTheRight",
                "Close to the Right",
                None,
                None,
                "1_close@30",
            ),
            (
                "workbench.action.closeUnmodifiedEditors",
                "Close Saved",
                Some("Ctrl+K U"),
                None,
                "1_close@40",
            ),
            (
                "workbench.action.closeEditorsInGroup",
                "Close All",
                Some("Ctrl+K W"),
                None,
                "1_close@50",
            ),
            (
                "copyFilePath",
                "Copy Path",
                Some("Shift+Alt+C"),
                None,
                "1_cutcopypaste@10",
            ),
            (
                "copyRelativeFilePath",
                "Copy Relative Path",
                Some("Ctrl+K Ctrl+Shift+C"),
                None,
                "1_cutcopypaste@20",
            ),
            (
                "revealFileInOS",
                reveal_label,
                Some("Shift+Alt+R"),
                None,
                "2_files@10",
            ),
            (
                "revealInExplorer",
                "Reveal in Explorer View",
                None,
                None,
                "2_files@20",
            ),
            (
                "workbench.action.keepEditor",
                "Keep Open",
                Some("Ctrl+K Enter"),
                None,
                "3_preview@10",
            ),
            (
                "workbench.action.pinEditor",
                "Pin",
                Some("Ctrl+K Shift+Enter"),
                Some("!activeEditorIsPinned"),
                "3_preview@20",
            ),
            (
                "workbench.action.unpinEditor",
                "Unpin",
                Some("Ctrl+K Shift+Enter"),
                Some("activeEditorIsPinned"),
                "3_preview@20",
            ),
            (
                "workbench.action.splitEditorUp",
                "Split Up",
                None,
                None,
                "5_split@10",
            ),
            (
                "workbench.action.splitEditorDown",
                "Split Down",
                None,
                None,
                "5_split@20",
            ),
            (
                "workbench.action.splitEditorLeft",
                "Split Left",
                None,
                None,
                "5_split@30",
            ),
            (
                "workbench.action.splitEditorRight",
                "Split Right",
                None,
                None,
                "5_split@40",
            ),
            (
                "workbench.action.moveEditorToNewWindow",
                "Move into New Window",
                None,
                None,
                "6_window@10",
            ),
            (
                "workbench.action.copyEditorToNewWindow",
                "Copy into New Window",
                Some("Ctrl+K O"),
                None,
                "6_window@20",
            ),
        ] {
            self.push_builtin("editor/title/context", command, label, shortcut, when, group);
        }
        self.push_builtin(
            "editor/title/run",
            "workbench.action.debug.start",
            "Start Debugging",
            Some("F5"),
            None,
            "navigation@1",
        );
        self.push_builtin(
            "editor/lineNumber/context",
            "editor.debug.action.toggleBreakpoint",
            "Toggle Breakpoint",
            Some("F9"),
            None,
            "1_debug@1",
        );
        self.push_builtin(
            "editor/lineNumber/context",
            "editor.debug.action.conditionalBreakpoint",
            "Add Conditional Breakpoint...",
            None,
            None,
            "1_debug@2",
        );

        // Explorer context menu
        self.push_builtin(
            "explorer/context",
            "explorer.newFile",
            "New File...",
            None,
            None,
            "navigation@1",
        );
        self.push_builtin(
            "explorer/context",
            "explorer.newFolder",
            "New Folder...",
            None,
            None,
            "navigation@2",
        );
        self.push_builtin(
            "explorer/context",
            "revealFileInOS",
            reveal_label,
            Some("Shift+Alt+R"),
            Some("explorerResourceSelected"),
            "2_files@1",
        );
        for (command, label, shortcut, when, group) in [
            (
                "explorer.openWith",
                "Open With...",
                None,
                Some("explorerResourceSelected && !explorerResourceIsFolder"),
                "navigation@20",
            ),
            (
                "files.openTimeline",
                "Open Timeline",
                None,
                Some("explorerResourceSelected && !explorerResourceIsFolder"),
                "4_timeline@1",
            ),
            (
                "openInTerminal",
                "Open in Integrated Terminal",
                None,
                Some("explorerResourceSelected"),
                "2_files@2",
            ),
            (
                "compareFiles",
                "Compare with Selected",
                None,
                Some("explorerResourceSelected && resourceSelectedForCompare && !explorerResourceIsFolder"),
                "3_compare@2",
            ),
            (
                "selectForCompare",
                "Select for Compare",
                None,
                Some("explorerResourceSelected && !explorerResourceIsFolder"),
                "3_compare@3",
            ),
            (
                "filesExplorer.cut",
                "Cut",
                Some("Ctrl+X"),
                Some("explorerResourceSelected && !explorerResourceIsRoot"),
                "5_cutcopypaste@1",
            ),
            (
                "filesExplorer.copy",
                "Copy",
                Some("Ctrl+C"),
                Some("explorerResourceSelected && !explorerResourceIsRoot"),
                "5_cutcopypaste@2",
            ),
            (
                "filesExplorer.paste",
                "Paste",
                Some("Ctrl+V"),
                Some("filesExplorerCanPaste"),
                "5_cutcopypaste@3",
            ),
        ] {
            self.push_builtin("explorer/context", command, label, shortcut, when, group);
        }
        self.push_builtin(
            "explorer/context",
            "renameFile",
            "Rename",
            Some("F2"),
            Some("explorerResourceSelected && !explorerResourceIsRoot"),
            "2_workspace@1",
        );
        self.push_builtin(
            "explorer/context",
            "deleteFile",
            "Delete",
            Some("Delete"),
            Some("explorerResourceSelected && !explorerResourceIsRoot"),
            "2_workspace@2",
        );
        self.push_builtin(
            "explorer/context",
            "workbench.action.splitEditor",
            "Open to the Side",
            None,
            None,
            "3_compare@1",
        );
        self.push_builtin(
            "explorer/context",
            "copyFilePath",
            "Copy Path",
            Some("Shift+Alt+C"),
            Some("explorerResourceSelected"),
            "6_copypath@1",
        );
        self.push_builtin(
            "explorer/context",
            "copyRelativeFilePath",
            "Copy Relative Path",
            Some("Ctrl+K Ctrl+Shift+C"),
            Some("explorerResourceSelected"),
            "6_copypath@2",
        );

        // SCM menu locations
        self.push_builtin("scm/title", "git.commit", "Commit", None, None, "navigation@1");
        self.push_builtin("scm/title", "git.refresh", "Refresh", None, None, "navigation@2");
        self.push_builtin("scm/title", "git.pull", "Pull", None, None, "1_sync@1");
        self.push_builtin("scm/title", "git.push", "Push", None, None, "1_sync@2");

        self.push_builtin(
            "scm/resourceGroup/context",
            "git.stageAll",
            "Stage All Changes",
            None,
            Some("scmResourceGroup != 'index'"),
            "navigation@1",
        );
        self.push_builtin(
            "scm/resourceGroup/context",
            "git.unstageAll",
            "Unstage All Changes",
            None,
            Some("scmResourceGroup == 'index'"),
            "navigation@1",
        );
        self.push_builtin(
            "scm/resourceGroup/context",
            "git.cleanAll",
            "Discard All Changes",
            None,
            Some("scmResourceGroup != 'index'"),
            "1_modification@1",
        );

        self.push_builtin(
            "scm/resourceState/context",
            "git.openChange",
            "Open Changes",
            None,
            None,
            "navigation@1",
        );
        self.push_builtin(
            "scm/resourceState/context",
            "git.openFile",
            "Open File",
            None,
            None,
            "navigation@2",
        );
        self.push_builtin(
            "scm/resourceState/context",
            "git.stage",
            "Stage Changes",
            None,
            Some("scmResourceGroup != 'index'"),
            "1_modification@1",
        );
        self.push_builtin(
            "scm/resourceState/context",
            "git.unstage",
            "Unstage Changes",
            None,
            Some("scmResourceGroup == 'index'"),
            "1_modification@1",
        );
        self.push_builtin(
            "scm/resourceState/context",
            "git.clean",
            "Discard Changes",
            None,
            Some("scmResourceGroup != 'index'"),
            "1_modification@2",
        );

        self.push_builtin(
            "scm/resourceFolder/context",
            "git.stageAll",
            "Stage Folder Changes",
            None,
            Some("scmResourceGroup != 'index'"),
            "1_modification@1",
        );
        self.push_builtin(
            "scm/resourceFolder/context",
            "git.unstageAll",
            "Unstage Folder Changes",
            None,
            Some("scmResourceGroup == 'index'"),
            "1_modification@1",
        );

        self.push_builtin(
            "scm/change/title",
            "git.stageSelectedRanges",
            "Stage Selected Ranges",
            None,
            None,
            "navigation@1",
        );
        self.push_builtin(
            "scm/change/title",
            "git.revertSelectedRanges",
            "Revert Selected Ranges",
            None,
            None,
            "navigation@2",
        );
        self.push_builtin(
            "scm/sourceControl",
            "git.checkout",
            "Checkout to...",
            None,
            None,
            "navigation@1",
        );

        // View title & item context
        self.push_builtin(
            "view/title",
            "workbench.files.action.refreshFilesExplorer",
            "Refresh Explorer",
            None,
            None,
            "navigation@1",
        );
        self.push_builtin(
            "view/title",
            "workbench.files.action.collapseExplorerFolders",
            "Collapse Folders",
            None,
            None,
            "navigation@2",
        );
        self.push_builtin(
            "view/item/context",
            "workbench.action.copyPath",
            "Copy Path",
            None,
            None,
            "1_clipboard@1",
        );

        // Terminal context & title context
        self.push_builtin(
            "terminal/context",
            "workbench.action.terminal.copySelection",
            "Copy",
            Some("Ctrl+Shift+C"),
            None,
            "1_clipboard@1",
        );
        self.push_builtin(
            "terminal/context",
            "workbench.action.terminal.paste",
            "Paste",
            Some("Ctrl+Shift+V"),
            None,
            "1_clipboard@2",
        );
        self.push_builtin(
            "terminal/context",
            "workbench.action.terminal.clear",
            "Clear",
            None,
            None,
            "2_clear@1",
        );
        self.push_builtin(
            "terminal/context",
            "workbench.action.terminal.split",
            "Split Terminal",
            None,
            None,
            "3_manage@1",
        );

        self.push_builtin(
            "terminal/title/context",
            "workbench.action.terminal.rename",
            "Rename...",
            None,
            None,
            "1_manage@1",
        );
        self.push_builtin(
            "terminal/title/context",
            "workbench.action.terminal.kill",
            "Kill Terminal",
            None,
            None,
            "2_close@1",
        );

        // Debug locations
        self.push_builtin(
            "debug/callstack/context",
            "workbench.action.debug.restartFrame",
            "Restart Frame",
            None,
            None,
            "1_frame@1",
        );
        self.push_builtin(
            "debug/callstack/context",
            "debug.copyStackTrace",
            "Copy Call Stack",
            None,
            None,
            "2_copy@1",
        );

        self.push_builtin(
            "debug/variables/context",
            "debug.setVariable",
            "Set Value",
            None,
            None,
            "1_modify@1",
        );
        self.push_builtin(
            "debug/variables/context",
            "debug.copyValue",
            "Copy Value",
            None,
            None,
            "2_copy@1",
        );
        self.push_builtin(
            "debug/variables/context",
            "debug.addToWatchExpressions",
            "Add to Watch",
            None,
            None,
            "3_watch@1",
        );

        self.push_builtin(
            "debug/watch/context",
            "debug.removeWatchExpression",
            "Remove Expression",
            None,
            None,
            "1_modify@1",
        );

        self.push_builtin(
            "debug/toolBar",
            "workbench.action.debug.continue",
            "Continue",
            Some("F5"),
            None,
            "navigation@1",
        );
        self.push_builtin(
            "debug/toolBar",
            "workbench.action.debug.stepOver",
            "Step Over",
            Some("F10"),
            None,
            "navigation@2",
        );
        self.push_builtin(
            "debug/toolBar",
            "workbench.action.debug.stepInto",
            "Step Into",
            Some("F11"),
            None,
            "navigation@3",
        );
        self.push_builtin(
            "debug/toolBar",
            "workbench.action.debug.stop",
            "Stop",
            Some("Shift+F5"),
            None,
            "1_stop@1",
        );

        // Testing & Timeline item context
        self.push_builtin(
            "testing/item/context",
            "testing.runAtCursor",
            "Run Test",
            None,
            None,
            "navigation@1",
        );
        self.push_builtin(
            "testing/item/context",
            "testing.debugAtCursor",
            "Debug Test",
            None,
            None,
            "navigation@2",
        );
        self.push_builtin(
            "timeline/item/context",
            "timeline.openDiff",
            "Compare with Current",
            None,
            None,
            "navigation@1",
        );

        // Panel title & Status Bar item context
        self.push_builtin(
            "panel/title",
            "workbench.action.toggleMaximizedPanel",
            "Maximize Panel Size",
            None,
            None,
            "navigation@1",
        );
        self.push_builtin(
            "panel/title",
            "workbench.action.closePanel",
            "Close Panel",
            None,
            None,
            "1_close@1",
        );
        self.push_builtin(
            "statusBar/item/context",
            "workbench.action.toggleStatusbarVisibility",
            "Hide Status Bar",
            None,
            None,
            "1_visibility@1",
        );

        // Command Palette
        self.push_builtin(
            "commandPalette",
            "workbench.action.openSettings",
            "Preferences: Open Settings (UI)",
            Some("Ctrl+,"),
            None,
            "navigation@1",
        );

        // Menubar locations (including nested submenu example in MenubarFile)
        self.push_builtin(
            "menubar/file",
            "workbench.action.files.newUntitledFile",
            "New Text File",
            Some("Ctrl+N"),
            None,
            "1_new@1",
        );
        self.push_builtin(
            "menubar/file",
            "workbench.action.files.openFile",
            "Open File...",
            Some("Ctrl+O"),
            None,
            "2_open@1",
        );
        self.push_builtin(
            "menubar/file",
            "workbench.action.files.openFolder",
            "Open Folder...",
            None,
            None,
            "2_open@2",
        );
        self.push_builtin(
            "menubar/file",
            "workbench.action.openWorkspace",
            "Open Workspace from File...",
            None,
            None,
            "2_open@3",
        );
        self.register_submenu_link(
            &MenuLocation::MenubarFile,
            "menubar/file/preferences",
            "Preferences",
            None,
            "4_preferences@1",
        );
        self.push_builtin(
            "menubar/file/preferences",
            "workbench.action.openSettings",
            "Settings",
            Some("Ctrl+,"),
            None,
            "1_settings@1",
        );
        self.push_builtin(
            "menubar/file/preferences",
            "workbench.action.openGlobalKeybindings",
            "Keyboard Shortcuts",
            Some("Ctrl+K Ctrl+S"),
            None,
            "1_settings@2",
        );
        self.push_builtin(
            "menubar/file/preferences",
            "workbench.action.selectTheme",
            "Color Theme",
            None,
            None,
            "2_theme@1",
        );
        self.push_builtin(
            "menubar/file",
            "workbench.action.files.save",
            "Save",
            Some("Ctrl+S"),
            None,
            "3_save@1",
        );

        self.push_builtin("menubar/edit", "undo", "Undo", Some("Ctrl+Z"), None, "1_do@1");
        self.push_builtin("menubar/edit", "redo", "Redo", Some("Ctrl+Y"), None, "1_do@2");
        self.push_builtin(
            "menubar/edit",
            "actions.find",
            "Find",
            Some("Ctrl+F"),
            None,
            "2_find@1",
        );
        self.push_builtin(
            "menubar/selection",
            "editor.action.selectAll",
            "Select All",
            Some("Ctrl+A"),
            None,
            "1_select@1",
        );
        self.push_builtin(
            "menubar/view",
            "workbench.action.showCommands",
            "Command Palette...",
            Some("Ctrl+Shift+P"),
            None,
            "1_open@1",
        );
        self.push_builtin(
            "menubar/go",
            "workbench.action.quickOpen",
            "Go to File...",
            Some("Ctrl+P"),
            None,
            "1_go@1",
        );
        self.push_builtin(
            "menubar/run",
            "workbench.action.debug.start",
            "Start Debugging",
            Some("F5"),
            None,
            "1_debug@1",
        );
        self.push_builtin(
            "menubar/terminal",
            "workbench.action.terminal.new",
            "New Terminal",
            Some("Ctrl+Shift+`"),
            None,
            "1_terminal@1",
        );
        self.push_builtin(
            "menubar/help",
            "workbench.action.openWalkthrough",
            "Welcome",
            None,
            None,
            "1_help@1",
        );
    }

    pub fn register_contributions(
        &mut self,
        menus: &HashMap<String, Vec<MenuContribution>>,
        command_titles: &HashMap<String, String>,
    ) {
        for (location, entries) in menus {
            let bucket = self.items_by_location.entry(location.clone()).or_default();
            for entry in entries {
                let (group, order) = parse_group_and_order(entry.group.as_deref());
                if let Some(submenu_id) = entry.submenu.as_deref().filter(|s| !s.trim().is_empty())
                {
                    let label = self
                        .submenus
                        .get(submenu_id)
                        .map(|sm| sm.label.clone())
                        .unwrap_or_else(|| humanize_command_id(submenu_id));
                    let cmd_key = format!("submenu:{}", submenu_id);
                    if let Some(existing) = bucket.iter_mut().find(|i| i.command == cmd_key) {
                        existing.label = label;
                        existing.when = entry.when.clone();
                        existing.group = group;
                        existing.order = order;
                    } else {
                        bucket.push(RegisteredMenuItem {
                            command: cmd_key,
                            label,
                            shortcut: None,
                            when: entry.when.clone(),
                            group,
                            order,
                        });
                    }
                    continue;
                }
                if entry.command.trim().is_empty() {
                    continue;
                }
                let label = command_titles
                    .get(&entry.command)
                    .cloned()
                    .unwrap_or_else(|| humanize_command_id(&entry.command));
                if let Some(existing) = bucket.iter_mut().find(|i| i.command == entry.command) {
                    existing.label = label;
                    existing.when = entry.when.clone();
                    existing.group = group;
                    existing.order = order;
                } else {
                    bucket.push(RegisteredMenuItem {
                        command: entry.command.clone(),
                        label,
                        shortcut: None,
                        when: entry.when.clone(),
                        group,
                        order,
                    });
                }
            }
        }
    }

    /// Resolves a typed `MenuLocation` against `context_keys`.
    pub fn resolve_location(
        &self,
        location: &MenuLocation,
        context_keys: &ContextKeyService,
    ) -> Vec<MenuDisplayEntry> {
        self.resolve(location.as_id(), context_keys)
    }

    /// Resolves all visible entries (including nested submenus) at `location`,
    /// evaluating `when` clauses fail-closed, sorting by VS Code `group@order`,
    /// and inserting separators between distinct groups.
    pub fn resolve(&self, location: &str, context_keys: &ContextKeyService) -> Vec<MenuDisplayEntry> {
        let mut visited = HashSet::new();
        visited.insert(location.to_string());
        self.resolve_inner(location, context_keys, &mut visited)
    }

    fn resolve_inner(
        &self,
        location: &str,
        context_keys: &ContextKeyService,
        visited: &mut HashSet<String>,
    ) -> Vec<MenuDisplayEntry> {
        let Some(items) = self.items_by_location.get(location) else {
            return Vec::new();
        };

        let mut visible: Vec<&RegisteredMenuItem> = items
            .iter()
            .filter(|item| evaluate_menu_when(context_keys, item.when.as_deref()))
            .collect();

        fn group_rank(g: &str) -> (u8, &str) {
            if g == "navigation" {
                (0, "")
            } else if g.is_empty() {
                (2, "")
            } else {
                (1, g)
            }
        }
        visible.sort_by(|a, b| {
            group_rank(&a.group)
                .cmp(&group_rank(&b.group))
                .then_with(|| a.order.cmp(&b.order))
                .then_with(|| a.label.cmp(&b.label))
        });

        let mut out = Vec::new();
        let mut last_group: Option<&str> = None;
        for item in visible {
            let resolved_entry = if let Some(submenu_id) = item.command.strip_prefix("submenu:") {
                if !visited.insert(submenu_id.to_string()) {
                    // Cycle protection: never infinitely recurse on cyclic submenu references.
                    continue;
                }
                let sub_entries = self.resolve_inner(submenu_id, context_keys, visited);
                visited.remove(submenu_id);
                if sub_entries.is_empty() {
                    continue;
                }
                let label = self
                    .submenus
                    .get(submenu_id)
                    .map(|sm| sm.label.clone())
                    .unwrap_or_else(|| {
                        item.label
                            .trim_end_matches('▶')
                            .trim_end_matches('▸')
                            .trim()
                            .to_string()
                    });
                MenuDisplayEntry::Submenu {
                    id: submenu_id.to_string(),
                    label,
                    entries: sub_entries,
                }
            } else {
                MenuDisplayEntry::Item {
                    command: item.command.clone(),
                    label: item.label.clone(),
                    shortcut: item.shortcut.clone(),
                }
            };

            if let Some(prev) = last_group {
                if prev != item.group {
                    out.push(MenuDisplayEntry::Separator);
                }
            }
            last_group = Some(item.group.as_str());
            out.push(resolved_entry);
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenSubmenuState {
    /// Entry index in the parent level referencing a `MenuDisplayEntry::Submenu`.
    parent_entry_index: usize,
    /// Highlighted entry index within this submenu level.
    selected_item: Option<usize>,
}

pub struct WorkbenchContextMenu {
    pub is_open: bool,
    pub location: String,
    pub anchor: Point,
    pub entries: Vec<MenuDisplayEntry>,
    pub selected_item: Option<usize>,
    pub last_selected_command: Option<String>,
    pub context_path: Option<PathBuf>,
    /// Right-clicked editor tab captured when opening `editor/title/context`.
    pub context_tab: Option<TabContextTarget>,
    /// Canonical VS Code `scmResourceGroup` id (`"index"`, `"workingTree"`, `"untracked"`, `"merge"`).
    pub context_scm_group: Option<String>,
    open_submenus: Vec<OpenSubmenuState>,
    last_font: RwLock<FontMetrics>,
}

impl Default for WorkbenchContextMenu {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkbenchContextMenu {
    const WIDTH: f32 = 250.0;
    const ITEM_HEIGHT: f32 = 24.0;
    const SEPARATOR_HEIGHT: f32 = 7.0;
    const PAD_V: f32 = 4.0;

    pub fn new() -> Self {
        Self {
            is_open: false,
            location: String::new(),
            anchor: Point::zero(),
            entries: Vec::new(),
            selected_item: None,
            last_selected_command: None,
            context_path: None,
            context_tab: None,
            context_scm_group: None,
            open_submenus: Vec::new(),
            last_font: RwLock::new(FontMetrics::default_monospace()),
        }
    }

    pub fn open(
        &mut self,
        location: impl Into<String>,
        anchor: Point,
        entries: Vec<MenuDisplayEntry>,
        context_path: Option<PathBuf>,
    ) {
        if entries.is_empty() {
            self.clear_context_targets();
            self.close();
            return;
        }
        self.is_open = true;
        self.location = location.into();
        self.anchor = anchor;
        self.selected_item = entries.iter().position(MenuDisplayEntry::is_selectable);
        self.entries = entries;
        self.context_path = context_path;
        self.context_tab = None;
        self.context_scm_group = None;
        self.last_selected_command = None;
        self.open_submenus.clear();
    }

    pub fn close(&mut self) {
        self.is_open = false;
        self.entries.clear();
        self.selected_item = None;
        self.open_submenus.clear();
    }

    /// Clear captured target metadata (used when dismissing a menu without picking an item).
    pub fn clear_context_targets(&mut self) {
        self.context_path = None;
        self.context_tab = None;
        self.context_scm_group = None;
    }

    pub fn set_context_tab(&mut self, target: Option<TabContextTarget>) {
        self.context_tab = target;
    }

    pub fn take_context_tab(&mut self) -> Option<TabContextTarget> {
        self.context_tab.take()
    }

    pub fn set_context_scm_group(&mut self, group: Option<String>) {
        self.context_scm_group = group;
    }

    pub fn take_context_scm_group(&mut self) -> Option<String> {
        self.context_scm_group.take()
    }

    pub fn take_selected_command(&mut self) -> Option<String> {
        self.last_selected_command.take()
    }

    /// Number of currently open nested submenu levels (0 means only root menu is open).
    pub fn open_submenu_depth(&self) -> usize {
        self.open_submenus.len()
    }

    fn entries_height(entries: &[MenuDisplayEntry]) -> f32 {
        let mut h = Self::PAD_V * 2.0;
        for e in entries {
            h += match e {
                MenuDisplayEntry::Item { .. } | MenuDisplayEntry::Submenu { .. } => {
                    Self::ITEM_HEIGHT
                }
                MenuDisplayEntry::Separator => Self::SEPARATOR_HEIGHT,
            };
        }
        h
    }

    fn entry_y_offset(entries: &[MenuDisplayEntry], target_idx: usize) -> f32 {
        let mut y = Self::PAD_V;
        for (idx, e) in entries.iter().enumerate() {
            if idx == target_idx {
                return y;
            }
            y += match e {
                MenuDisplayEntry::Item { .. } | MenuDisplayEntry::Submenu { .. } => {
                    Self::ITEM_HEIGHT
                }
                MenuDisplayEntry::Separator => Self::SEPARATOR_HEIGHT,
            };
        }
        y
    }

    pub fn compute_rect(&self, bounds: Rect, _font: &FontMetrics) -> Rect {
        if !self.is_open || self.entries.is_empty() || !bounds.is_finite_positive() {
            return Rect::zero();
        }
        let h = Self::entries_height(&self.entries).min(bounds.height().max(Self::ITEM_HEIGHT));
        let w = Self::WIDTH.min(bounds.width().max(80.0));
        let max_x = (bounds.max_x() - w).max(bounds.min_x());
        let max_y = (bounds.max_y() - h).max(bounds.min_y());
        let x = self.anchor.x.clamp(bounds.min_x(), max_x);
        let y = self.anchor.y.clamp(bounds.min_y(), max_y);
        Rect::from_xywh(x, y, w, h)
    }

    fn entries_at_depth(&self, depth: usize) -> Option<&[MenuDisplayEntry]> {
        let mut current = self.entries.as_slice();
        for sm in self.open_submenus.iter().take(depth) {
            match current.get(sm.parent_entry_index) {
                Some(MenuDisplayEntry::Submenu { entries, .. }) => current = entries.as_slice(),
                _ => return None,
            }
        }
        Some(current)
    }

    fn selected_at_depth(&self, depth: usize) -> Option<usize> {
        if depth == 0 {
            self.selected_item
        } else {
            self.open_submenus.get(depth - 1).and_then(|s| s.selected_item)
        }
    }

    fn set_selected_at_depth(&mut self, depth: usize, idx: Option<usize>) {
        if depth == 0 {
            self.selected_item = idx;
        } else if let Some(sm) = self.open_submenus.get_mut(depth - 1) {
            sm.selected_item = idx;
        }
    }

    /// Computes viewport-clamped rects for the root menu (index 0) and every
    /// currently open nested submenu level (`1..=open_submenu_depth()`).
    pub fn compute_level_rects(&self, bounds: Rect, font: &FontMetrics) -> Vec<Rect> {
        let root = self.compute_rect(bounds, font);
        if !root.is_finite_positive() {
            return Vec::new();
        }
        let mut rects = vec![root];
        let mut parent_entries = self.entries.as_slice();
        for sm in &self.open_submenus {
            let Some(MenuDisplayEntry::Submenu { entries, .. }) =
                parent_entries.get(sm.parent_entry_index)
            else {
                break;
            };
            if entries.is_empty() {
                break;
            }
            let parent_rect = *rects.last().unwrap();
            let row_y = parent_rect.min_y() + Self::entry_y_offset(parent_entries, sm.parent_entry_index);
            let w = Self::WIDTH.min(bounds.width().max(80.0));
            let h = Self::entries_height(entries).min(bounds.height().max(Self::ITEM_HEIGHT));

            // Prefer opening to the right of the parent menu; flip to the left if
            // it overflows the viewport right edge, otherwise clamp inside bounds.
            let right_x = parent_rect.max_x() - 2.0;
            let left_x = parent_rect.min_x() - w + 2.0;
            let x = if right_x + w <= bounds.max_x() {
                right_x.max(bounds.min_x())
            } else if left_x >= bounds.min_x() {
                left_x
            } else {
                let max_x = (bounds.max_x() - w).max(bounds.min_x());
                right_x.clamp(bounds.min_x(), max_x)
            };

            let max_y = (bounds.max_y() - h).max(bounds.min_y());
            let y = (row_y - Self::PAD_V).clamp(bounds.min_y(), max_y);
            rects.push(Rect::from_xywh(x, y, w, h));
            parent_entries = entries.as_slice();
        }
        rects
    }

    /// Returns viewport-clamped rects of only the open nested submenu panels.
    pub fn submenu_rects(&self, bounds: Rect, font: &FontMetrics) -> Vec<Rect> {
        let all = self.compute_level_rects(bounds, font);
        if all.len() > 1 {
            all[1..].to_vec()
        } else {
            Vec::new()
        }
    }

    fn entry_at_y(entries: &[MenuDisplayEntry], rect: Rect, y: f32) -> Option<usize> {
        let mut cur_y = rect.min_y() + Self::PAD_V;
        for (idx, entry) in entries.iter().enumerate() {
            let eh = match entry {
                MenuDisplayEntry::Item { .. } | MenuDisplayEntry::Submenu { .. } => {
                    Self::ITEM_HEIGHT
                }
                MenuDisplayEntry::Separator => Self::SEPARATOR_HEIGHT,
            };
            if y >= cur_y && y < cur_y + eh {
                return entry.is_selectable().then_some(idx);
            }
            cur_y += eh;
        }
        None
    }

    fn move_selection(&mut self, forward: bool) {
        let depth = self.open_submenus.len();
        let Some(entries) = self.entries_at_depth(depth) else {
            return;
        };
        let selectable_indices: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.is_selectable().then_some(i))
            .collect();
        if selectable_indices.is_empty() {
            return;
        }
        let current_sel = self.selected_at_depth(depth);
        let next_pos = match current_sel
            .and_then(|s| selectable_indices.iter().position(|&idx| idx == s))
        {
            Some(pos) => {
                if forward {
                    (pos + 1) % selectable_indices.len()
                } else if pos == 0 {
                    selectable_indices.len() - 1
                } else {
                    pos - 1
                }
            }
            None => 0,
        };
        self.set_selected_at_depth(depth, Some(selectable_indices[next_pos]));
    }

    fn try_open_submenu_at(&mut self, depth: usize, entry_idx: usize, select_first: bool) -> bool {
        let Some(entries) = self.entries_at_depth(depth) else {
            return false;
        };
        let Some(MenuDisplayEntry::Submenu { entries: child, .. }) = entries.get(entry_idx) else {
            return false;
        };
        if child.is_empty() {
            return false;
        }
        let first_sel = if select_first {
            child.iter().position(MenuDisplayEntry::is_selectable)
        } else {
            None
        };
        if let Some(existing) = self.open_submenus.get(depth) {
            if existing.parent_entry_index == entry_idx {
                if select_first {
                    if let Some(sm) = self.open_submenus.get_mut(depth) {
                        if sm.selected_item.is_none() {
                            sm.selected_item = first_sel;
                        }
                    }
                }
                return true;
            }
        }
        self.open_submenus.truncate(depth);
        self.open_submenus.push(OpenSubmenuState {
            parent_entry_index: entry_idx,
            selected_item: first_sel,
        });
        true
    }

    fn render_level(
        entries: &[MenuDisplayEntry],
        rect: Rect,
        selected_item: Option<usize>,
        opened_child_index: Option<usize>,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        scene.push_shadow(Shadow {
            bounds: rect,
            offset: Point::new(0.0, 2.0),
            blur: 10.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.45),
        });
        // VS Code menus: 5 px corners, items inset 4 px with 3 px corners, labels after a
        // 2em check column, and a chevron-right codicon for submenus.
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.widgets.menu_bg)
                .with_border(theme.widgets.menu_border, 1.0)
                .with_corner_radius(MENU_CORNER_RADIUS),
        );

        let mut cur_y = rect.min_y() + Self::PAD_V;
        for (idx, entry) in entries.iter().enumerate() {
            match entry {
                MenuDisplayEntry::Separator => {
                    if cur_y + Self::SEPARATOR_HEIGHT > rect.max_y() {
                        break;
                    }
                    let line_rect = Rect::from_xywh(
                        rect.min_x() + 8.0,
                        cur_y + 3.0,
                        (rect.width() - 16.0).max(0.0),
                        1.0,
                    );
                    scene.push_finite_quad(
                        Quad::new(line_rect).with_background(theme.chrome.menu_separator),
                    );
                    cur_y += Self::SEPARATOR_HEIGHT;
                }
                MenuDisplayEntry::Item {
                    label, shortcut, ..
                } => {
                    if cur_y + Self::ITEM_HEIGHT > rect.max_y() {
                        break;
                    }
                    let row_rect = Rect::from_xywh(
                        rect.min_x() + MENU_ITEM_INSET,
                        cur_y,
                        (rect.width() - MENU_ITEM_INSET * 2.0).max(0.0),
                        Self::ITEM_HEIGHT,
                    );
                    let highlighted = selected_item == Some(idx);
                    if highlighted {
                        scene.push_finite_quad(
                            Quad::new(row_rect)
                                .with_background(theme.widgets.menu_selection_bg)
                                .with_corner_radius(3.0),
                        );
                    }
                    let text_y = cur_y + ((Self::ITEM_HEIGHT - font.line_height) * 0.5).max(0.0);
                    scene.push_finite_text(
                        GlyphRun::new(
                            label.clone(),
                            Point::new(row_rect.min_x() + MENU_LABEL_PAD_LEFT, text_y),
                            row_rect,
                            if highlighted {
                                theme.chrome.menu_selection_fg
                            } else {
                                theme.widgets.menu_fg
                            },
                            font.font_size,
                        )
                        .with_font_metrics(font),
                    );
                    if let Some(sc) = shortcut {
                        let sw = font.text_width_sized(sc, font.font_size * 0.9);
                        scene.push_finite_text(
                            GlyphRun::new(
                                sc.clone(),
                                Point::new(
                                    (row_rect.max_x() - sw - 10.0).max(row_rect.min_x()),
                                    text_y,
                                ),
                                row_rect,
                                theme.breadcrumb_fg,
                                font.font_size * 0.9,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    cur_y += Self::ITEM_HEIGHT;
                }
                MenuDisplayEntry::Submenu { label, .. } => {
                    if cur_y + Self::ITEM_HEIGHT > rect.max_y() {
                        break;
                    }
                    let row_rect = Rect::from_xywh(
                        rect.min_x() + MENU_ITEM_INSET,
                        cur_y,
                        (rect.width() - MENU_ITEM_INSET * 2.0).max(0.0),
                        Self::ITEM_HEIGHT,
                    );
                    let highlighted =
                        selected_item == Some(idx) || opened_child_index == Some(idx);
                    if highlighted {
                        scene.push_finite_quad(
                            Quad::new(row_rect)
                                .with_background(theme.widgets.menu_selection_bg)
                                .with_corner_radius(3.0),
                        );
                    }
                    let text_y = cur_y + ((Self::ITEM_HEIGHT - font.line_height) * 0.5).max(0.0);
                    let fg = if highlighted {
                        theme.chrome.menu_selection_fg
                    } else {
                        theme.widgets.menu_fg
                    };
                    scene.push_finite_text(
                        GlyphRun::new(
                            label.clone(),
                            Point::new(row_rect.min_x() + MENU_LABEL_PAD_LEFT, text_y),
                            row_rect,
                            fg,
                            font.font_size,
                        )
                        .with_font_metrics(font),
                    );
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
                    cur_y += Self::ITEM_HEIGHT;
                }
            }
        }
    }
}

/// Corner radius of VS Code's menus.
pub(crate) const MENU_CORNER_RADIUS: f32 = 5.0;
/// Horizontal inset of a menu item (and its highlight) inside the menu.
pub(crate) const MENU_ITEM_INSET: f32 = 4.0;
/// Space before a menu label: VS Code's 2em check-mark column.
pub(crate) const MENU_LABEL_PAD_LEFT: f32 = 22.0;

impl View for WorkbenchContextMenu {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.is_open {
            return;
        }
        *self.last_font.write() = font.clone();
        let rects = self.compute_level_rects(bounds, font);
        for (depth, rect) in rects.into_iter().enumerate() {
            if !rect.is_finite_positive() {
                continue;
            }
            let Some(entries) = self.entries_at_depth(depth) else {
                break;
            };
            let selected = self.selected_at_depth(depth);
            let opened_child = self.open_submenus.get(depth).map(|s| s.parent_entry_index);
            Self::render_level(entries, rect, selected, opened_child, theme, font, scene);
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !self.is_open {
            return EventResult::Ignored;
        }
        let font = self.last_font.read().clone();
        let rects = self.compute_level_rects(bounds, &font);
        match event {
            InputEvent::KeyDown(k) => match k.key {
                KeyCode::Escape => {
                    self.clear_context_targets();
                    self.close();
                    EventResult::Consumed
                }
                KeyCode::ArrowDown => {
                    self.move_selection(true);
                    EventResult::Consumed
                }
                KeyCode::ArrowUp => {
                    self.move_selection(false);
                    EventResult::Consumed
                }
                KeyCode::ArrowRight => {
                    let depth = self.open_submenus.len();
                    if let Some(sel) = self.selected_at_depth(depth) {
                        let _ = self.try_open_submenu_at(depth, sel, true);
                    }
                    EventResult::Consumed
                }
                KeyCode::ArrowLeft => {
                    if !self.open_submenus.is_empty() {
                        self.open_submenus.pop();
                    }
                    EventResult::Consumed
                }
                KeyCode::Enter => {
                    let depth = self.open_submenus.len();
                    let action = self.selected_at_depth(depth).and_then(|idx| {
                        self.entries_at_depth(depth)
                            .and_then(|entries| entries.get(idx))
                            .map(|entry| match entry {
                                MenuDisplayEntry::Item { command, .. } => {
                                    (Some(command.clone()), None)
                                }
                                MenuDisplayEntry::Submenu { .. } => (None, Some(idx)),
                                MenuDisplayEntry::Separator => (None, None),
                            })
                    });
                    match action {
                        Some((Some(cmd), _)) => {
                            self.last_selected_command = Some(cmd);
                            self.close();
                        }
                        Some((None, Some(sub_idx))) => {
                            let _ = self.try_open_submenu_at(depth, sub_idx, true);
                        }
                        _ => {
                            self.clear_context_targets();
                            self.close();
                        }
                    }
                    EventResult::Consumed
                }
                _ => EventResult::Ignored,
            },
            InputEvent::MouseMove(mm) => {
                for depth in (0..rects.len()).rev() {
                    let rect = rects[depth];
                    if rect.contains(mm.position) {
                        let hovered = self
                            .entries_at_depth(depth)
                            .and_then(|entries| Self::entry_at_y(entries, rect, mm.position.y));
                        self.set_selected_at_depth(depth, hovered);
                        if let Some(idx) = hovered {
                            let is_submenu = self
                                .entries_at_depth(depth)
                                .and_then(|entries| entries.get(idx))
                                .is_some_and(|e| matches!(e, MenuDisplayEntry::Submenu { .. }));
                            if is_submenu {
                                let _ = self.try_open_submenu_at(depth, idx, false);
                            } else {
                                self.open_submenus.truncate(depth);
                            }
                        } else {
                            self.open_submenus.truncate(depth);
                        }
                        return EventResult::Consumed;
                    }
                }
                EventResult::Ignored
            }
            InputEvent::MouseDown(mouse) => {
                if mouse.button == MouseButton::Left {
                    for depth in (0..rects.len()).rev() {
                        let rect = rects[depth];
                        if rect.contains(mouse.position) {
                            let clicked = self.entries_at_depth(depth).and_then(|entries| {
                                let idx = Self::entry_at_y(entries, rect, mouse.position.y)?;
                                entries.get(idx).map(|e| (idx, e.clone()))
                            });
                            match clicked {
                                Some((_, MenuDisplayEntry::Item { command, .. })) => {
                                    self.last_selected_command = Some(command);
                                    self.close();
                                }
                                Some((idx, MenuDisplayEntry::Submenu { .. })) => {
                                    self.set_selected_at_depth(depth, Some(idx));
                                    let _ = self.try_open_submenu_at(depth, idx, true);
                                }
                                _ => {
                                    self.clear_context_targets();
                                    self.close();
                                }
                            }
                            return EventResult::Consumed;
                        }
                    }
                }
                self.clear_context_targets();
                self.close();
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
    use rustcode_platform::render::{KeyEvent, MouseEvent, MouseMoveEvent};

    /// Hand-test note P9: rounded menu, chevron-right codicon for submenus, 2em label padding.
    #[test]
    fn menu_has_rounded_corners_chevron_codicon_and_left_padding() {
        let mut menu = WorkbenchContextMenu::default();
        menu.open(
            "explorer/context",
            Point::new(20.0, 20.0),
            vec![
                MenuDisplayEntry::Item {
                    command: "a".into(),
                    label: "Cut".into(),
                    shortcut: None,
                },
                MenuDisplayEntry::Submenu {
                    id: "s".into(),
                    label: "Share".into(),
                    entries: vec![MenuDisplayEntry::Item {
                        command: "b".into(),
                        label: "Copy Link".into(),
                        shortcut: None,
                    }],
                },
            ],
            None,
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        menu.render(bounds, &theme, &font, &mut scene);
        let rect = menu.compute_level_rects(bounds, &font)[0];
        let radius = scene
            .quads()
            .iter()
            .find(|q| q.bounds == rect)
            .map(|q| q.corner_radii.top_left)
            .expect("menu panel");
        assert_eq!(radius, MENU_CORNER_RADIUS);
        let chevron = rustcode_platform::render::codicon("chevron-right").unwrap().to_string();
        assert!(scene.glyph_runs().iter().any(|r| r.text == chevron));
        assert!(!scene.contains_text("▸"));
        let cut = scene
            .glyph_runs()
            .into_iter()
            .find(|r| r.text == "Cut")
            .cloned()
            .unwrap();
        assert!(cut.origin.x - rect.min_x() >= MENU_ITEM_INSET + MENU_LABEL_PAD_LEFT - 0.01);
    }

    #[test]
    fn test_context_menu_registry_when_clause_group_sort_and_contributions() {
        let mut reg = ContextMenuRegistry::new();
        let mut menus = HashMap::new();
        menus.insert(
            "editor/context".to_string(),
            vec![
                MenuContribution {
                    command: "ext.firstNav".to_string(),
                    submenu: None,
                    when: Some("resourceExtname == '.rs'".to_string()),
                    group: Some("navigation@0".to_string()),
                    alt: None,
                },
                MenuContribution {
                    command: "ext.hidden".to_string(),
                    submenu: None,
                    when: Some("resourceExtname == '.py'".to_string()),
                    group: Some("z_custom@1".to_string()),
                    alt: None,
                },
            ],
        );
        let mut titles = HashMap::new();
        titles.insert("ext.firstNav".to_string(), "Rust Extra Nav".to_string());
        reg.register_contributions(&menus, &titles);

        let ctx = ContextKeyService::new();
        ctx.set_string("resourceExtname", ".rs");
        ctx.set_bool("editorReadonly", false);

        let resolved = reg.resolve(MenuLocation::EditorContext.as_id(), &ctx);
        // First item must be navigation@0 extension item
        assert!(matches!(
            resolved.first(),
            Some(MenuDisplayEntry::Item { command, label, .. })
                if command == "ext.firstNav" && label == "Rust Extra Nav"
        ));
        // Hidden .py item excluded
        assert!(!resolved.iter().any(|e| matches!(
            e,
            MenuDisplayEntry::Item { command, .. } if command == "ext.hidden"
        )));
        // Group separators exist
        assert!(resolved
            .iter()
            .any(|e| matches!(e, MenuDisplayEntry::Separator)));

        // Setting editorReadonly=true hides !editorReadonly modification items
        ctx.set_bool("editorReadonly", true);
        let readonly_resolved = reg.resolve("editor/context", &ctx);
        assert!(!readonly_resolved.iter().any(|e| matches!(
            e,
            MenuDisplayEntry::Item { command, .. } if command == "editor.action.rename"
        )));
    }

    #[test]
    fn editor_and_explorer_context_menus_have_vscode_items() {
        let reg = ContextMenuRegistry::new();
        let ctx = ContextKeyService::new();
        ctx.set_bool("editorReadonly", false);
        let commands = |location: &str| -> Vec<String> {
            reg.resolve(location, &ctx)
                .into_iter()
                .filter_map(|e| match e {
                    MenuDisplayEntry::Item { command, .. } => Some(command),
                    _ => None,
                })
                .collect()
        };
        let editor = commands("editor/context");
        for id in [
            "editor.action.changeAll",
            "editor.action.refactor",
            "editor.action.sourceAction",
            "editor.action.clipboardCutAction",
            "editor.action.clipboardCopyAction",
            "editor.action.clipboardPasteAction",
            "workbench.action.showCommands",
        ] {
            assert!(editor.iter().any(|c| c == id), "editor menu lacks {id}");
        }
        let cut = editor.iter().position(|c| c == "editor.action.clipboardCutAction").unwrap();
        let paste = editor.iter().position(|c| c == "editor.action.clipboardPasteAction").unwrap();
        assert!(cut < paste);
        assert_eq!(editor.last().map(String::as_str), Some("workbench.action.showCommands"));

        ctx.set_bool("explorerResourceSelected", true);
        ctx.set_bool("explorerResourceIsFolder", false);
        ctx.set_bool("explorerResourceIsRoot", false);
        let explorer = commands("explorer/context");
        for id in ["openInTerminal", "selectForCompare", "filesExplorer.cut", "filesExplorer.copy"] {
            assert!(explorer.iter().any(|c| c == id), "explorer menu lacks {id}");
        }
        assert!(!explorer.iter().any(|c| c == "compareFiles" || c == "filesExplorer.paste"));
        ctx.set_bool("resourceSelectedForCompare", true);
        ctx.set_bool("filesExplorerCanPaste", true);
        let explorer = commands("explorer/context");
        assert!(explorer.iter().any(|c| c == "compareFiles"));
        assert!(explorer.iter().any(|c| c == "filesExplorer.paste"));
    }

    #[test]
    fn test_workbench_context_menu_clamp_render_and_selection() {
        let reg = ContextMenuRegistry::new();
        let ctx = ContextKeyService::new();
        let entries = reg.resolve("editor/context", &ctx);

        let mut menu = WorkbenchContextMenu::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        // Open near bottom-right corner to verify bounds clamping
        menu.open("editor/context", Point::new(780.0, 590.0), entries, None);
        assert!(menu.is_open);

        let font = FontMetrics::default_monospace();
        let rect = menu.compute_rect(bounds, &font);
        assert!(rect.max_x() <= bounds.max_x() + 0.1);
        assert!(rect.max_y() <= bounds.max_y() + 0.1);

        let mut scene = Scene::new();
        menu.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &font,
            &mut scene,
        );
        assert!(scene.contains_text("Go to Definition"));

        // ArrowDown + Enter selects second item
        menu.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        menu.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!menu.is_open);
        assert_eq!(
            menu.take_selected_command().as_deref(),
            Some("editor.action.goToReferences")
        );

        // Outside click dismisses cleanly
        let entries = reg.resolve("explorer/context", &ctx);
        menu.open("explorer/context", Point::new(50.0, 50.0), entries, None);
        menu.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(700.0, 500.0), MouseButton::Left)),
            bounds,
        );
        assert!(!menu.is_open);
    }

    #[test]
    fn test_all_standard_menu_locations_and_fail_closed_when_clauses() {
        let mut reg = ContextMenuRegistry::new();
        let ctx = ContextKeyService::new();

        // Every major VS Code menu location resolves non-empty built-ins and round-trips via from_id.
        for loc in MenuLocation::all_standard() {
            assert_eq!(MenuLocation::from_id(loc.as_id()), loc);
            let entries = reg.resolve_location(&loc, &ctx);
            assert!(
                !entries.is_empty(),
                "expected built-in entries for location {}",
                loc.as_id()
            );
        }

        // Fail-closed evaluation: malformed `when` syntax MUST hide the item; Wave 1 operators
        // (`not in`, `>=`, regex `=~`) must evaluate cleanly.
        reg.builder(MenuLocation::TerminalContext)
            .item(
                "ext.badSyntax",
                "Broken When",
                None,
                Some("terminalFocus && (unclosed"),
                "9_ext@1",
            )
            .item(
                "ext.richWhen",
                "Rich Expression",
                None,
                Some("terminalCount >= 2 && shellType not in disallowedShells"),
                "9_ext@2",
            );

        ctx.set_i64("terminalCount", 3);
        ctx.set_string("shellType", "pwsh");
        ctx.set("disallowedShells", serde_json::json!(["cmd", "sh"]));

        let resolved = reg.resolve_location(&MenuLocation::TerminalContext, &ctx);
        assert!(!resolved
            .iter()
            .any(|e| matches!(e, MenuDisplayEntry::Item { command, .. } if command == "ext.badSyntax")));
        assert!(resolved
            .iter()
            .any(|e| matches!(e, MenuDisplayEntry::Item { command, .. } if command == "ext.richWhen")));
    }

    #[test]
    fn test_nested_submenus_hover_keyboard_viewport_clamp_click_and_cycle_guard() {
        let mut reg = ContextMenuRegistry::new();
        reg.register_submenus(&[
            SubmenuContribution {
                id: "ext.subA".to_string(),
                label: "Refactor Suite".to_string(),
                icon: None,
            },
            SubmenuContribution {
                id: "ext.subB".to_string(),
                label: "Deep Actions".to_string(),
                icon: None,
            },
            SubmenuContribution {
                id: "ext.cycle".to_string(),
                label: "Cycle".to_string(),
                icon: None,
            },
        ]);

        let mut menus = HashMap::new();
        menus.insert(
            "view/item/context".to_string(),
            vec![
                MenuContribution {
                    command: String::new(),
                    submenu: Some("ext.subA".to_string()),
                    when: None,
                    group: Some("2_refactor@1".to_string()),
                    alt: None,
                },
                MenuContribution {
                    command: String::new(),
                    submenu: Some("ext.cycle".to_string()),
                    when: None,
                    group: Some("3_cycle@1".to_string()),
                    alt: None,
                },
            ],
        );
        menus.insert(
            "ext.subA".to_string(),
            vec![
                MenuContribution {
                    command: "ext.extractFn".to_string(),
                    submenu: None,
                    when: None,
                    group: Some("1_extract@1".to_string()),
                    alt: None,
                },
                MenuContribution {
                    command: String::new(),
                    submenu: Some("ext.subB".to_string()),
                    when: None,
                    group: Some("2_deep@1".to_string()),
                    alt: None,
                },
            ],
        );
        menus.insert(
            "ext.subB".to_string(),
            vec![MenuContribution {
                command: "ext.inlineVar".to_string(),
                submenu: None,
                when: Some("canInline".to_string()),
                group: Some("1_inline@1".to_string()),
                alt: None,
            }],
        );
        // Cyclic submenu pointing back to itself must terminate and prune cleanly.
        menus.insert(
            "ext.cycle".to_string(),
            vec![MenuContribution {
                command: String::new(),
                submenu: Some("ext.cycle".to_string()),
                when: None,
                group: Some("1_loop@1".to_string()),
                alt: None,
            }],
        );

        let mut titles = HashMap::new();
        titles.insert("ext.extractFn".to_string(), "Extract Function".to_string());
        titles.insert("ext.inlineVar".to_string(), "Inline Variable".to_string());
        reg.register_contributions(&menus, &titles);

        let ctx = ContextKeyService::new();
        ctx.set_bool("canInline", true);

        let entries = reg.resolve_location(&MenuLocation::ViewItemContext, &ctx);
        // Empty cyclic submenu is pruned; Refactor Suite submenu is resolved with nested subB.
        assert!(!entries
            .iter()
            .any(|e| matches!(e, MenuDisplayEntry::Submenu { id, .. } if id == "ext.cycle")));
        let sub_a_idx = entries
            .iter()
            .position(|e| matches!(e, MenuDisplayEntry::Submenu { id, .. } if id == "ext.subA"))
            .expect("expected Refactor Suite submenu");

        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 400.0);
        let font = FontMetrics::default_monospace();
        let mut menu = WorkbenchContextMenu::new();
        // Open near the right edge so nested submenus must flip left & stay viewport-clamped!
        menu.open(
            MenuLocation::ViewItemContext.as_id(),
            Point::new(500.0, 20.0),
            entries,
            None,
        );

        // ArrowDown from Copy Path to Refactor Suite, then ArrowRight opens level 1.
        menu.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        assert_eq!(menu.selected_item, Some(sub_a_idx));
        menu.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(menu.open_submenu_depth(), 1);

        // ArrowDown inside subA selects Deep Actions, ArrowRight opens level 2!
        menu.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        menu.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(menu.open_submenu_depth(), 2);

        // Verify viewport clamping and left-flip on submenu rects.
        let level_rects = menu.compute_level_rects(bounds, &font);
        assert_eq!(level_rects.len(), 3);
        for r in &level_rects {
            assert!(r.min_x() >= bounds.min_x() - 0.1);
            assert!(r.max_x() <= bounds.max_x() + 0.1);
            assert!(r.min_y() >= bounds.min_y() - 0.1);
            assert!(r.max_y() <= bounds.max_y() + 0.1);
        }
        assert!(
            level_rects[1].min_x() < level_rects[0].min_x(),
            "near right edge, submenu should flip left of root menu"
        );

        // Render paints all nested submenu labels.
        let mut scene = Scene::new();
        menu.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &font,
            &mut scene,
        );
        assert!(scene.contains_text("Refactor Suite"));
        assert!(scene.contains_text("Extract Function"));
        assert!(scene.contains_text("Inline Variable"));

        // ArrowLeft closes innermost level (level 2 -> level 1).
        menu.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, Modifiers::none())),
            bounds,
        );
        assert_eq!(menu.open_submenu_depth(), 1);

        // Hover over Deep Actions row inside level 1 re-opens level 2, then click Inline Variable!
        let sub1_rect = menu.compute_level_rects(bounds, &font)[1];
        let deep_row_y = sub1_rect.min_y()
            + WorkbenchContextMenu::PAD_V
            + WorkbenchContextMenu::ITEM_HEIGHT
            + WorkbenchContextMenu::SEPARATOR_HEIGHT
            + 6.0;
        menu.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(sub1_rect.min_x() + 20.0, deep_row_y),
            }),
            bounds,
        );
        assert_eq!(menu.open_submenu_depth(), 2);

        let sub2_rect = menu.compute_level_rects(bounds, &font)[2];
        let inline_pt = Point::new(
            sub2_rect.min_x() + 20.0,
            sub2_rect.min_y() + WorkbenchContextMenu::PAD_V + 8.0,
        );
        menu.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(inline_pt, MouseButton::Left)),
            bounds,
        );
        assert!(!menu.is_open);
        assert_eq!(
            menu.take_selected_command().as_deref(),
            Some("ext.inlineVar")
        );
    }

    #[test]
    fn test_context_menu_syncs_last_font_on_render() {
        let mut menu = WorkbenchContextMenu::new();
        menu.open(
            "editor/context",
            Point::new(40.0, 40.0),
            vec![MenuDisplayEntry::Item {
                command: "demo.action".to_string(),
                label: "Demo Action".to_string(),
                shortcut: None,
            }],
            None,
        );
        let ui_font = FontMetrics::new("Segoe UI", 11.0);
        let mut scene = Scene::new();
        menu.render(
            Rect::from_xywh(0.0, 0.0, 800.0, 600.0),
            &WorkbenchThemeStyles::dark_default(),
            &ui_font,
            &mut scene,
        );
        let cached = menu.last_font.read().clone();
        assert_eq!(cached.font_family, "Segoe UI");
        assert!((cached.font_size - 11.0).abs() < f32::EPSILON);
    }

    fn resolved_commands(entries: &[MenuDisplayEntry]) -> Vec<&str> {
        entries
            .iter()
            .filter_map(|e| match e {
                MenuDisplayEntry::Item { command, .. } => Some(command.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn test_scm_context_menus_switch_by_resource_group() {
        let reg = ContextMenuRegistry::new();

        // Staged resource ("index") offers Unstage, never Stage or Discard
        let staged_ctx = ContextKeyService::new();
        staged_ctx.set_string("scmResourceGroup", "index");
        let staged_items = reg.resolve_location(&MenuLocation::ScmResourceStateContext, &staged_ctx);
        let staged_cmds = resolved_commands(&staged_items);
        assert_eq!(staged_cmds, vec!["git.openChange", "git.openFile", "git.unstage"]);

        // Working tree, untracked, and merge resources offer Stage & Discard, never Unstage
        for group in ["workingTree", "untracked", "merge"] {
            let ctx = ContextKeyService::new();
            ctx.set_string("scmResourceGroup", group);
            let items = reg.resolve_location(&MenuLocation::ScmResourceStateContext, &ctx);
            let cmds = resolved_commands(&items);
            assert_eq!(
                cmds,
                vec!["git.openChange", "git.openFile", "git.stage", "git.clean"],
                "unexpected scm/resourceState/context commands for group '{group}'"
            );
        }

        // Group header menus switch between Unstage All and Stage All / Discard All
        let staged_grp = reg.resolve_location(&MenuLocation::ScmResourceGroupContext, &staged_ctx);
        assert_eq!(resolved_commands(&staged_grp), vec!["git.unstageAll"]);

        let wt_ctx = ContextKeyService::new();
        wt_ctx.set_string("scmResourceGroup", "workingTree");
        let wt_grp = reg.resolve_location(&MenuLocation::ScmResourceGroupContext, &wt_ctx);
        assert_eq!(resolved_commands(&wt_grp), vec!["git.stageAll", "git.cleanAll"]);

        // Folder menus switch between Unstage Folder and Stage Folder
        let staged_dir = reg.resolve_location(&MenuLocation::ScmResourceFolderContext, &staged_ctx);
        assert_eq!(resolved_commands(&staged_dir), vec!["git.unstageAll"]);
        let wt_dir = reg.resolve_location(&MenuLocation::ScmResourceFolderContext, &wt_ctx);
        assert_eq!(resolved_commands(&wt_dir), vec!["git.stageAll"]);
    }

    #[test]
    fn test_tab_context_menu_vscode_parity_and_dynamic_pin_unpin() {
        let reg = ContextMenuRegistry::new();

        let unpinned_ctx = ContextKeyService::new();
        unpinned_ctx.set_bool("activeEditorIsPinned", false);
        let unpinned_entries =
            reg.resolve_location(&MenuLocation::EditorTitleContext, &unpinned_ctx);
        assert_eq!(
            resolved_commands(&unpinned_entries),
            vec![
                "workbench.action.closeActiveEditor",
                "workbench.action.closeOtherEditors",
                "workbench.action.closeEditorsToTheRight",
                "workbench.action.closeUnmodifiedEditors",
                "workbench.action.closeEditorsInGroup",
                "copyFilePath",
                "copyRelativeFilePath",
                "revealFileInOS",
                "revealInExplorer",
                "workbench.action.keepEditor",
                "workbench.action.pinEditor",
                "workbench.action.splitEditorUp",
                "workbench.action.splitEditorDown",
                "workbench.action.splitEditorLeft",
                "workbench.action.splitEditorRight",
                "workbench.action.moveEditorToNewWindow",
                "workbench.action.copyEditorToNewWindow",
            ]
        );
        // 6 distinct groups -> 5 auto-inserted separators
        let sep_count = unpinned_entries
            .iter()
            .filter(|e| matches!(e, MenuDisplayEntry::Separator))
            .count();
        assert_eq!(sep_count, 5);

        let pinned_ctx = ContextKeyService::new();
        pinned_ctx.set_bool("activeEditorIsPinned", true);
        let pinned_entries = reg.resolve_location(&MenuLocation::EditorTitleContext, &pinned_ctx);
        let pinned_cmds = resolved_commands(&pinned_entries);
        assert!(pinned_cmds.contains(&"workbench.action.unpinEditor"));
        assert!(!pinned_cmds.contains(&"workbench.action.pinEditor"));
        assert_eq!(pinned_cmds.len(), 17);
    }

    #[test]
    fn test_context_menu_preserves_targets_on_select_and_clears_on_dismiss() {
        let mut menu = WorkbenchContextMenu::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let item = vec![MenuDisplayEntry::Item {
            command: "copyFilePath".to_string(),
            label: "Copy Path".to_string(),
            shortcut: None,
        }];
        let target = TabContextTarget {
            group_id: 1,
            tab_index: 2,
            uri: "file:///proj/a.rs".to_string(),
            path: Some(PathBuf::from("/proj/a.rs")),
            is_pinned: true,
            is_preview: false,
        };

        // Selecting an item preserves targets so window dispatch can read them
        menu.open(
            MenuLocation::EditorTitleContext.as_id(),
            Point::new(40.0, 40.0),
            item.clone(),
            target.path.clone(),
        );
        menu.set_context_tab(Some(target.clone()));
        menu.set_context_scm_group(Some("index".to_string()));
        menu.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!menu.is_open);
        assert_eq!(menu.take_selected_command().as_deref(), Some("copyFilePath"));
        assert_eq!(menu.take_context_tab(), Some(target.clone()));
        assert_eq!(menu.take_context_scm_group().as_deref(), Some("index"));

        // Pressing Escape clears targets
        menu.open(
            MenuLocation::EditorTitleContext.as_id(),
            Point::new(40.0, 40.0),
            item.clone(),
            target.path.clone(),
        );
        menu.set_context_tab(Some(target.clone()));
        menu.set_context_scm_group(Some("workingTree".to_string()));
        menu.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(!menu.is_open);
        assert!(menu.context_tab.is_none());
        assert!(menu.context_scm_group.is_none());
        assert!(menu.context_path.is_none());

        // Clicking outside clears targets
        menu.open(
            MenuLocation::EditorTitleContext.as_id(),
            Point::new(40.0, 40.0),
            item,
            target.path.clone(),
        );
        menu.set_context_tab(Some(target));
        menu.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(700.0, 500.0), MouseButton::Left)),
            bounds,
        );
        assert!(!menu.is_open);
        assert!(menu.context_tab.is_none());
        assert!(menu.context_path.is_none());
    }
}
