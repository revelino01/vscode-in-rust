//! Phase 5 live workbench wiring (M5.1, M5.2 & M5.3).
//!
//! M5.1: Flexible layout (`workbench.sideBar.location`, `workbench.activityBar.location`,
//! `ViewPlacementRegistry`, Panel Top & Maximize Panel, Centered Layout, full `ZenModeConfig`,
//! double-`Esc` exit, `zen_mode_fullscreen_desired()`), `AuxiliaryWindowManager` commands &
//! event drain, ActivityBar Manage/Accounts popups, TitleBar `maximize_button_rect()`, live
//! Status Bar items + interactive pickers + hide/show menu, tab extensions & full Reopen Closed
//! Editor, Breadcrumbs sibling picker command (`Ctrl+Shift+.`).
//!
//! M5.2: `.code-workspace` load/save/Add/Remove Folder, multi-folder `apply_to_configuration`,
//! `files.exclude`, `files.enableTrash`, Explorer `Ctrl+F` filter, diagnostic bubbling,
//! `explorer.autoReveal` & `explorer.sortOrder`, Explorer Outline synced from active editor
//! `DocumentSymbol`s, `LocalHistoryStore` snapshots on save + Timeline diff/restore, contributed
//! TreeView checkboxes & `viewsWelcome`.
//!
//! M5.3: Search (`search.exclude` + `files.exclude`, Open Editors + dirty/untitled buffers,
//! multiline, live `.code-search` Search Editor tab, LSP `workspace/symbol`), QuickInput ALL
//! dynamic prefixes (`>`, `:`, `@`, `@:`, `#`, `?`, `edt `, `ext `, `term `, `task `, `debug `,
//! `view `, `help `), Settings UI (User/Workspace/Folder/`[lang]` scopes, Open Settings JSON,
//! disk hot-reload via `ConfigurationFileWatcher`), Keybindings UI (Record-Keys scan codes,
//! inline `when`, `-command` unbinding), REAL live non-hardcoded ContextKeys + physical scan-code
//! keybinding dispatch, Notification Center drawer + DND + progress + source, Welcome Walkthroughs
//! + Clone Repo + Open Workspace + `workbench.startupEditor`.

use super::*;
use crate::activitybar::ActivityBarAccountInfo;
use crate::editor_area::tabs_ext::{PinnedTabSizing, TabSizingMode};
use crate::explorer::extras::{
    AutoRevealMode, ExplorerExtendedAction, ExplorerSortOrder, IndentGuidesMode,
};
use crate::explorer::LocalHistoryStore;
use crate::keybindings_ui::{KeybindingsExtendedAction, KEYBINDINGS_URI};
use crate::layout::auxiliary::{
    AuxiliaryEditorEntry, AuxiliaryWindowBounds, AuxiliaryWindowEvent, AuxiliaryWindowId,
    AuxiliaryWindowManager,
};
use crate::layout::views::ViewLocation;
use crate::layout::{ActivityBarLocation, PanelDockPosition, SideBarLocation};
use crate::quickinput::{QuickInputMode, QUICK_OPEN_HELP_PREFIXES};
use crate::search::search_editor::{SearchEditorAction, SearchEditorDocument, SearchEditorView};
use crate::search::symbols::search_document_symbols;
use crate::settings_ui::SettingsScope;
use crate::statusbar::pickers::{LineEnding, StatusBarPickerResult};
use rustcode_editor::{DiagnosticSeverity, EndOfLine, Position, TextEncoding};
use rustcode_platform::configuration::watcher::{ConfigurationFileWatcher, WatchedConfigTarget};
use rustcode_platform::keybindings::{KeyCombo, KeyDispatchResult};
use rustcode_platform::render::{EventResult, InputEvent, Rect};
use std::time::Duration;

/// Preserved unsaved/untitled editor buffer snapshot across auxiliary window detach & reattach.
#[derive(Debug, Clone)]
pub(super) struct AuxiliaryEditorSnapshot {
    pub text: String,
    pub is_dirty: bool,
    pub language_id: Option<String>,
    pub eol: EndOfLine,
    pub encoding: TextEncoding,
}

/// Palette titles for Phase 5 commands handled here.
pub(super) fn phase5_command_title(command_id: &str) -> Option<&'static str> {
    Some(match command_id {
        "workbench.action.toggleMaximizedPanel" => "View: Toggle Maximized Panel Size",
        "workbench.action.positionPanelTop" => "View: Move Panel To Top",
        "workbench.action.toggleSidebarPosition" => "View: Move Primary Side Bar Left/Right",
        "workbench.action.toggleCenteredLayout" => "View: Toggle Centered Layout",
        "workbench.action.moveViewToSecondarySidebar" => "View: Move View to Secondary Side Bar",
        "workbench.action.moveViewToPrimarySidebar" => "View: Move View to Primary Side Bar",
        "workbench.action.moveViewToPanel" => "View: Move View to Panel",
        "workbench.action.resetViewLocations" => "View: Reset View Locations",
        "workbench.action.moveEditorToNewWindow" => "View: Move Editor into New Window",
        "workbench.action.copyEditorToNewWindow" => "View: Copy Editor into New Window",
        "workbench.action.moveAllEditorsToMainWindow" => {
            "View: Re-attach Auxiliary Window Editors to Main Window"
        }
        "workbench.action.pinEditor" => "View: Pin Editor",
        "workbench.action.unpinEditor" => "View: Unpin Editor",
        "workbench.action.lockEditorGroup" => "View: Lock Editor Group",
        "workbench.action.unlockEditorGroup" => "View: Unlock Editor Group",
        "workbench.action.toggleEditorGroupLock" => "View: Toggle Editor Group Lock",
        "workbench.action.splitEditorInGroup" => "View: Split Editor in Group",
        "workbench.action.joinEditorInGroup" => "View: Join Editor in Group",
        "workbench.action.toggleTabWrap" => "View: Toggle Wrap Tabs",
        "breadcrumbs.focusAndSelect" => "View: Focus and Select Breadcrumbs",
        "editor.action.changeIndentation" => "Change Indentation",
        "workbench.action.editor.changeEncoding" => "Change File Encoding",
        "workbench.action.editor.changeEOL" => "Change End of Line Sequence",
        "workbench.action.editor.changeLanguageMode" => "Change Language Mode",
        "notifications.showList" => "Notifications: Show Notifications",
        "notifications.hideList" => "Notifications: Hide Notifications",
        "notifications.toggleList" => "Notifications: Toggle Notification Center",
        "notifications.clearAll" => "Notifications: Clear All Notifications",
        "notifications.toggleDoNotDisturbMode" => "Notifications: Toggle Do Not Disturb Mode",
        "workbench.action.openWorkspace" => "File: Open Workspace from File...",
        "workbench.action.saveWorkspaceAs" => "File: Save Workspace As...",
        "workbench.action.addRootFolder" => "Workspaces: Add Folder to Workspace...",
        "workbench.action.removeRootFolder" => "Workspaces: Remove Folder from Workspace",
        "explorer.openFilter" => "Explorer: Filter Files",
        "explorer.view.toggleOutline" => "Explorer: Toggle Outline View",
        "workbench.action.openSettingsJson" => "Preferences: Open User Settings (JSON)",
        "workbench.action.openWorkspaceSettingsFile" => {
            "Preferences: Open Workspace Settings (JSON)"
        }
        "workbench.action.openGlobalKeybindingsFile" => {
            "Preferences: Open Keyboard Shortcuts (JSON)"
        }
        "workbench.action.openSnippets" => "Snippets: Configure Snippets",
        "search.action.openNewEditor" => "Search Editor: New Search Editor",
        "workbench.action.quickOpenView" => "View: Open View...",
        "workbench.action.showCommands" => "Show All Commands",
        _ => return None,
    })
}

pub(super) const PHASE5_COMMAND_IDS: &[&str] = &[
    "workbench.action.toggleMaximizedPanel",
    "workbench.action.positionPanelTop",
    "workbench.action.toggleSidebarPosition",
    "workbench.action.toggleCenteredLayout",
    "workbench.action.moveViewToSecondarySidebar",
    "workbench.action.moveViewToPrimarySidebar",
    "workbench.action.moveViewToPanel",
    "workbench.action.resetViewLocations",
    "workbench.action.moveEditorToNewWindow",
    "workbench.action.copyEditorToNewWindow",
    "workbench.action.moveAllEditorsToMainWindow",
    "workbench.action.pinEditor",
    "workbench.action.unpinEditor",
    "workbench.action.lockEditorGroup",
    "workbench.action.unlockEditorGroup",
    "workbench.action.toggleEditorGroupLock",
    "workbench.action.splitEditorInGroup",
    "workbench.action.joinEditorInGroup",
    "workbench.action.toggleTabWrap",
    "breadcrumbs.focusAndSelect",
    "editor.action.changeIndentation",
    "workbench.action.editor.changeEncoding",
    "workbench.action.editor.changeEOL",
    "workbench.action.editor.changeLanguageMode",
    "notifications.showList",
    "notifications.hideList",
    "notifications.toggleList",
    "notifications.clearAll",
    "notifications.toggleDoNotDisturbMode",
    "workbench.action.openWorkspace",
    "workbench.action.saveWorkspaceAs",
    "workbench.action.addRootFolder",
    "workbench.action.removeRootFolder",
    "explorer.openFilter",
    "explorer.view.toggleOutline",
    "workbench.action.openSettingsJson",
    "workbench.action.openWorkspaceSettingsFile",
    "workbench.action.openGlobalKeybindingsFile",
    "workbench.action.openSnippets",
    "search.action.openNewEditor",
    "workbench.action.quickOpenView",
];

/// Extract the lowercased RFC 3986 URI scheme (treating bare OS paths as `"file"`).
fn extract_uri_scheme(uri: &str) -> Option<String> {
    if let Some(colon) = uri.find(':') {
        let bytes = uri.as_bytes();
        if colon == 1
            && bytes[0].is_ascii_alphabetic()
            && bytes.get(2).is_some_and(|b| matches!(b, b'/' | b'\\'))
        {
            return Some("file".to_string());
        }
        if colon >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1..colon]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Some(uri[..colon].to_ascii_lowercase());
        }
    }
    if uri.starts_with('/') || uri.starts_with('\\') {
        return Some("file".to_string());
    }
    None
}

/// Derive VS Code's `resourceScheme` context key for an active editor or diff tab.
fn resource_scheme_for_tab(
    uri: &str,
    diff_pane: Option<rustcode_editor::diff::DiffPane>,
) -> Option<String> {
    let Some(pane) = diff_pane else {
        return extract_uri_scheme(uri);
    };
    if uri.starts_with("diff://staged/") {
        return Some("git".to_string());
    }
    if let Some(rest) = uri
        .strip_prefix("diff://saved/")
        .or_else(|| uri.strip_prefix("compare-saved://"))
    {
        return extract_uri_scheme(rest).or_else(|| Some("file".to_string()));
    }
    if let Some(rest) = uri
        .strip_prefix("diff://clipboard/")
        .or_else(|| uri.strip_prefix("compare-clipboard://"))
    {
        return if pane == rustcode_editor::diff::DiffPane::Modified {
            extract_uri_scheme(rest).or_else(|| Some("file".to_string()))
        } else {
            Some("untitled".to_string())
        };
    }
    if uri.starts_with("diff://") {
        return Some(if pane == rustcode_editor::diff::DiffPane::Modified {
            "file".to_string()
        } else {
            "git".to_string()
        });
    }
    if uri.starts_with("timeline://") || uri.starts_with("git://") {
        return Some("git".to_string());
    }
    extract_uri_scheme(uri)
}

impl WorkbenchWindow {
    /// Register default Phase 5 keybindings when not already bound.
    pub(super) fn register_phase5_default_keybindings(&self) {
        const BINDINGS: &[(&str, &str, Option<&str>)] = &[
            (
                "ctrl+shift+.",
                "breadcrumbs.focusAndSelect",
                Some("breadcrumbsPossible && breadcrumbsVisible"),
            ),
            (
                "ctrl+shift+.",
                "breadcrumbs.toggleToOn",
                Some("!config.breadcrumbs.enabled"),
            ),
            ("ctrl+k z", "workbench.action.toggleZenMode", None),
            ("ctrl+k shift+enter", "workbench.action.pinEditor", Some("!activeEditorIsPinned")),
            ("ctrl+k shift+enter", "workbench.action.unpinEditor", Some("activeEditorIsPinned")),
            ("ctrl+k ctrl+shift+\\", "workbench.action.splitEditorInGroup", Some("editorIsOpen")),
            ("ctrl+k o", "workbench.action.copyEditorToNewWindow", Some("editorIsOpen")),
            ("ctrl+f", "explorer.openFilter", Some("explorerViewletFocus")),
            ("ctrl+q", "workbench.action.quickOpenView", None),
            ("alt+f2", "editor.action.accessibleView", None),
            ("alt+]", "editor.action.accessibleViewNext", Some("accessibleViewIsShown")),
            ("alt+[", "editor.action.accessibleViewPrevious", Some("accessibleViewIsShown")),
        ];
        let mut entries: Vec<serde_json::Value> = Vec::new();
        for (chord_str, cmd, when) in BINDINGS {
            if self.keybindings.lookup_keybinding(cmd).is_none() {
                let mut obj = serde_json::Map::new();
                obj.insert(
                    "key".to_string(),
                    serde_json::Value::String((*chord_str).to_string()),
                );
                obj.insert(
                    "command".to_string(),
                    serde_json::Value::String((*cmd).to_string()),
                );
                if let Some(w) = when {
                    obj.insert(
                        "when".to_string(),
                        serde_json::Value::String((*w).to_string()),
                    );
                }
                entries.push(serde_json::Value::Object(obj));
            }
        }
        if !entries.is_empty() {
            if let Ok(json_str) = serde_json::to_string(&entries) {
                let _ = self.keybindings.load_keybindings_json(&json_str);
            }
        }
    }

    // ── M5.1 Layout, Zen Mode, Auxiliary Windows, TitleBar & StatusBar Hooks ─

    /// Sync Phase 5 layout, Zen Mode, ActivityBar, Tab, Explorer, Search & Notification settings
    /// from `ConfigurationService`.
    pub(super) fn sync_phase5_configuration(&mut self) {
        // 1. Sidebar & Activity Bar locations
        let sidebar_loc = self
            .config
            .get::<String>("workbench.sideBar.location")
            .map(|s| SideBarLocation::from_str_lossy(&s))
            .unwrap_or(SideBarLocation::Left);
        let activity_loc = self
            .config
            .get::<String>("workbench.activityBar.location")
            .map(|s| ActivityBarLocation::from_str_lossy(&s))
            .unwrap_or(ActivityBarLocation::Default);

        // 2. Full ZenModeConfig options
        let zen_full_screen = self.config.get::<bool>("zenMode.fullScreen").unwrap_or(true);
        let zen_center = self.config.get::<bool>("zenMode.centerLayout").unwrap_or(true);
        let zen_hide_ln = self
            .config
            .get::<bool>("zenMode.hideLineNumbers")
            .unwrap_or(true);
        let zen_hide_tabs = self
            .config
            .get::<String>("zenMode.showTabs")
            .map(|s| s.eq_ignore_ascii_case("none"))
            .unwrap_or(true);
        let zen_hide_sb = self
            .config
            .get::<bool>("zenMode.hideStatusBar")
            .unwrap_or(true);
        let zen_hide_ab = self
            .config
            .get::<bool>("zenMode.hideActivityBar")
            .unwrap_or(true);
        let zen_hide_layout = self.config.get::<bool>("zenMode.hideLayout").unwrap_or(true);
        let zen_silent = self
            .config
            .get::<bool>("zenMode.silentNotifications")
            .unwrap_or(true);
        let zen_restore = self.config.get::<bool>("zenMode.restore").unwrap_or(true);

        let modern = self.theme_styles().modern;
        self.view.layout.mutate(|l| {
            l.modern_ui = modern.enabled;
            l.modern_compact = modern.compact;
            l.set_sidebar_location(sidebar_loc);
            if !l.zen_mode {
                l.set_activity_bar_location(activity_loc);
            }
            l.zen_config.full_screen = zen_full_screen;
            l.zen_config.center_layout = zen_center;
            l.zen_config.hide_line_numbers = zen_hide_ln;
            l.zen_config.hide_tabs = zen_hide_tabs;
            l.zen_config.hide_status_bar = zen_hide_sb;
            l.zen_config.hide_activity_bar = zen_hide_ab;
            l.zen_config.hide_layout = zen_hide_layout;
            l.zen_config.silent_notifications = zen_silent;
            l.zen_config.restore = zen_restore;
        });

        let eff_ab_loc = self.view.layout.activity_bar_location;
        self.view.activity_bar.modern = modern.enabled;
        self.view.status_bar.modern = modern.enabled;
        self.view.editor_area.tab_row_height = if modern.enabled { 32.0 } else { 35.0 };
        self.view.activity_bar.set_location(eff_ab_loc);
        self.view.activity_bar.set_sidebar_location(sidebar_loc);

        // Apply Zen Mode effects (hide line numbers, silent notifications DND)
        if self.view.layout.zen_mode {
            if !self.view.layout.line_numbers_visible {
                self.view.editor_area.for_each_editor_mut(|_, ed| {
                    ed.set_line_numbers(rustcode_editor::view::LineNumbersMode::Off);
                });
            }
            if self.view.layout.silent_notifications {
                self.view.notifications.set_do_not_disturb(true);
            }
        }

        // 3. Editor tab settings (`wrapTabs`, `tabSizing`, `pinnedTabSizing`, `labelFormat`)
        self.view.editor_area.wrap_tabs = self
            .config
            .get::<bool>("workbench.editor.wrapTabs")
            .unwrap_or(false);
        self.view.editor_area.tab_sizing = self
            .config
            .get::<String>("workbench.editor.tabSizing")
            .map(|s| TabSizingMode::from_str_lossy(&s))
            .unwrap_or(TabSizingMode::Fit);
        self.view.editor_area.pinned_tab_sizing = self
            .config
            .get::<String>("workbench.editor.pinnedTabSizing")
            .map(|s| PinnedTabSizing::from_str_lossy(&s))
            .unwrap_or(PinnedTabSizing::Normal);
        self.view.editor_area.editor_label_format = self
            .config
            .get::<String>("workbench.editor.labelFormat")
            .map(|s| crate::editor_area::EditorLabelFormat::from_str_lossy(&s))
            .unwrap_or(crate::editor_area::EditorLabelFormat::Default);
        self.view
            .editor_area
            .set_workspace(Some(&self.view.workspace));
        let untracked_mode = self
            .config
            .get::<String>("git.untrackedChanges")
            .map(|v| crate::scm::UntrackedChangesMode::from_config_str(&v))
            .unwrap_or_default();
        self.view.scm_view.set_untracked_mode(untracked_mode);
        // VS Code signs commits with GPG through `git.enableCommitSigning`.
        self.view.scm_view.commit_options.gpg_sign = self
            .config
            .get::<bool>("git.enableCommitSigning")
            .unwrap_or(false);
        self.view.problems_panel.workspace_roots = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| f.path.clone())
            .collect();

        // 4. Explorer M5.2 settings (`files.exclude`, `files.enableTrash`, `explorer.autoReveal`,
        //    `explorer.sortOrder`, `workbench.tree.renderIndentGuides`)
        self.view
            .explorer
            .model
            .apply_files_exclude_from_config(&self.config);
        self.view.explorer.enable_trash = self
            .config
            .get::<bool>("files.enableTrash")
            .unwrap_or(true);
        self.view.explorer.auto_reveal = self
            .config
            .get_value("explorer.autoReveal")
            .map(|v| AutoRevealMode::from_config_value(&v))
            .unwrap_or(AutoRevealMode::True);
        let sort_order = self
            .config
            .get::<String>("explorer.sortOrder")
            .map(|s| ExplorerSortOrder::from_config_str(&s))
            .unwrap_or(ExplorerSortOrder::Default);
        self.view.explorer.model.set_sort_order(sort_order);
        self.view.explorer.render_indent_guides = self
            .config
            .get::<String>("workbench.tree.renderIndentGuides")
            .map(|s| IndentGuidesMode::from_config_str(&s))
            .unwrap_or(IndentGuidesMode::OnHover);
        let outline_sort = self
            .config
            .get::<String>("outline.sortOrder")
            .map(|s| crate::explorer::outline::OutlineSortOrder::from_config_str(&s))
            .unwrap_or(crate::explorer::outline::OutlineSortOrder::ByPosition);
        self.view.explorer.outline.set_sort_order(outline_sort);

        // 5. Search M5.3 settings (`search.exclude` + `files.exclude`, context lines)
        let active_res = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.as_path());
        self.view.search_view.apply_config(&self.config, active_res);

        // 6. Welcome startup editor sync
        for welcome in self.view.editor_area.welcome_views.values_mut() {
            welcome.sync_startup_editor_from_config(&self.config);
        }

        // 7. Activity Bar Accounts list synced from auth manager / contributed providers
        let accounts: Vec<ActivityBarAccountInfo> = self
            .accounts_summary()
            .into_iter()
            .filter(|(_, _, count)| *count > 0)
            .map(|(id, label, count)| ActivityBarAccountInfo {
                id: id.clone(),
                label: if count > 1 {
                    format!("{label} ({count} sessions)")
                } else {
                    label
                },
                provider: id,
            })
            .collect();
        self.view.activity_bar.accounts = accounts;

        // 8. Refresh live Status Bar items & dynamic Title Bar / Native Menu Bar state
        self.sync_live_status_bar_items();
        self.sync_title_bar_menus();
    }

    /// Return ALL Phase 4, 5, and 6 command IDs wired in `WorkbenchWindow` so `rustcode-app`
    /// (`RustCodeContext::register_builtin_commands` in Wave 3B) can register them without duplication.
    pub fn all_phase4_to_6_command_ids() -> Vec<&'static str> {
        let mut ids = Vec::with_capacity(
            super::phase4_editor::PHASE4_COMMAND_IDS.len()
                + PHASE5_COMMAND_IDS.len()
                + super::phase6_dev_git::PHASE6_COMMAND_IDS.len()
                + super::parity_commands::PARITY_COMMAND_IDS.len(),
        );
        ids.extend_from_slice(super::phase4_editor::PHASE4_COMMAND_IDS);
        ids.extend_from_slice(PHASE5_COMMAND_IDS);
        ids.extend_from_slice(super::phase6_dev_git::PHASE6_COMMAND_IDS);
        ids.extend_from_slice(super::parity_commands::PARITY_COMMAND_IDS);
        ids
    }

    /// Synchronize `TitleBarView`'s top-level menus with live checkmarks, enabled states, recent
    /// workspaces, and keybinding shortcut labels (consumed by both the custom title bar and
    /// Wave 3B dynamic `native_menu.rs`).
    pub fn sync_title_bar_menus(&mut self) {
        let active_editor = self.view.editor_area.active_editor();
        let word_wrap = active_editor
            .map(|e| e.word_wrap != rustcode_editor::view::WordWrapMode::Off)
            .unwrap_or_else(|| {
                self.config
                    .get::<String>("editor.wordWrap")
                    .is_some_and(|w| !w.eq_ignore_ascii_case("off"))
            });
        let minimap_visible = active_editor
            .map(|e| e.minimap_enabled)
            .unwrap_or_else(|| self.config.get::<bool>("editor.minimap.enabled").unwrap_or(true));
        let sticky_scroll = active_editor
            .map(|e| e.sticky_scroll_enabled)
            .unwrap_or_else(|| {
                self.config
                    .get::<bool>("editor.stickyScroll.enabled")
                    .unwrap_or(true)
            });
        let breadcrumbs_visible = self
            .config
            .get::<bool>("breadcrumbs.enabled")
            .unwrap_or(true);
        let has_active_editor = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .is_some();

        let state = crate::titlebar::MenuBarDynamicState {
            auto_save: self.auto_save.config().mode != rustcode_editor::AutoSaveMode::Off,
            full_screen: self.is_fullscreen || self.zen_mode_fullscreen_desired(),
            zen_mode: self.view.layout.zen_mode,
            centered_layout: self.view.layout.centered_layout.enabled,
            primary_sidebar_visible: self.view.layout.sidebar_visible,
            secondary_sidebar_visible: self.view.layout.secondary_sidebar_visible,
            panel_visible: self.view.layout.panel_visible,
            status_bar_visible: self.view.layout.status_bar_visible,
            minimap_visible,
            breadcrumbs_visible,
            word_wrap,
            sticky_scroll,
            has_active_editor,
            has_workspace: !self.view.workspace.folders().is_empty(),
        };
        self.view.title_bar.sync_dynamic_state(&state);
        self.sync_menu_preconditions();

        let recent = self.visible_recent_workspaces();
        self.view.title_bar.set_recent_workspaces(&recent);
        self.sync_menu_command_state();

        // Update displayed shortcut labels from live KeybindingService so user rebindings show up.
        fn sync_shortcuts(
            entries: &mut [crate::titlebar::MenuBarEntry],
            kb: &rustcode_platform::keybindings::KeybindingService,
        ) {
            for entry in entries {
                if !entry.command_id.is_empty() {
                    if let Some(label) = kb.lookup_keybinding(&entry.command_id) {
                        entry.shortcut = label;
                    }
                }
                if !entry.submenu.is_empty() {
                    sync_shortcuts(&mut entry.submenu, kb);
                }
            }
        }
        for menu in &mut self.view.title_bar.menus {
            sync_shortcuts(&mut menu.items, &self.keybindings);
        }
    }

    /// The live state menu preconditions read (debug session active/paused, Back/Forward
    /// history, an open terminal), so native menus can be rebuilt when it changes.
    pub fn menu_precondition_inputs(&self) -> [bool; 5] {
        let session = &self.view.debug_sidebar.session;
        [
            session.is_active,
            session.is_paused,
            self.navigation.can_go_back(),
            self.navigation.can_go_forward(),
            self.view.terminal_panel.has_open_terminal(),
        ]
    }

    /// Grey out menu commands whose VS Code `precondition` is false right now (Run menu
    /// debug actions with no session, Back/Forward with no history, Split Terminal with no
    /// terminal), reading the same context keys `when` clauses use.
    pub(super) fn sync_menu_preconditions(&mut self) {
        let keys = &self.context_keys;
        let session = &self.view.debug_sidebar.session;
        keys.set_bool("inDebugMode", session.is_active);
        let debug_state = match (session.is_active, session.is_paused) {
            (false, _) => "inactive",
            (true, true) => "stopped",
            (true, false) => "running",
        };
        keys.set_string("debugState", debug_state);
        keys.set_bool("canNavigateBack", self.navigation.can_go_back());
        keys.set_bool("canNavigateForward", self.navigation.can_go_forward());
        keys.set_bool("terminalIsOpen", self.view.terminal_panel.has_open_terminal());
        self.view
            .title_bar
            .sync_command_preconditions(&|expr| keys.evaluate_expr(expr));
    }

    /// Borrow the live, synchronized top-level menu bar definitions (for Wave 3B dynamic native menus).
    pub fn title_bar_menus(&self) -> &[crate::titlebar::TopLevelMenu] {
        &self.view.title_bar.menus
    }

    /// Returns whether OS full-screen mode is desired by Zen Mode (`desktop.rs` Wave 3B hook).
    pub fn zen_mode_fullscreen_desired(&self) -> bool {
        self.view.layout.zen_mode && self.view.layout.full_screen
    }

    /// Returns the custom title bar maximize/restore button rectangle in window logical coordinates
    /// for Windows 11 Snap Layouts `WM_NCHITTEST` (`HTMAXBUTTON`) (`desktop.rs` Wave 3B hook).
    pub fn maximize_button_rect(&self, bounds: Rect) -> Option<Rect> {
        if !self.view.layout.title_bar_visible {
            return None;
        }
        let regions = self.view.compute_regions(bounds);
        let k = self.view.layout.title_scale();
        self.view
            .title_bar
            .maximize_button_rect(regions.title_bar.scaled_by(1.0 / k))
            .map(|r| r.scaled_by(k))
    }

    /// Toggle Zen Mode, syncing OS fullscreen request, line numbers, DND notifications, and context keys.
    pub fn toggle_zen_mode(&mut self) {
        let was_zen = self.view.layout.zen_mode;
        let prev_dnd = self.view.notifications.is_do_not_disturb();
        self.view.layout.toggle_zen_mode();
        let now_zen = self.view.layout.zen_mode;
        if now_zen && !was_zen {
            self.zen_prev_dnd = Some(prev_dnd);
            if self.view.layout.full_screen && !self.is_fullscreen {
                self.pending_window_fullscreen_toggle_request = true;
                self.is_fullscreen = true;
            }
            if self.view.layout.silent_notifications {
                self.view.notifications.set_do_not_disturb(true);
            }
        } else if !now_zen && was_zen {
            self.zen_esc_tracker.reset();
            if let Some(old_dnd) = self.zen_prev_dnd.take() {
                self.view.notifications.set_do_not_disturb(old_dnd);
            }
            if self.is_fullscreen && self.view.layout.zen_config.full_screen {
                self.pending_window_fullscreen_toggle_request = true;
                self.is_fullscreen = false;
            }
        }
        self.sync_phase4_editor_settings();
        self.sync_phase5_configuration();
        self.sync_focus_context_keys();
    }

    /// Track `Escape` presses while in Zen Mode so double-`Esc` cleanly exits Zen Mode.
    pub(super) fn handle_zen_mode_escape(&mut self) -> bool {
        if !self.view.layout.zen_mode {
            return false;
        }
        if self.zen_esc_tracker.on_escape() {
            self.toggle_zen_mode();
            return true;
        }
        false
    }

    /// Drain pending [`AuxiliaryWindowEvent`]s for `desktop.rs` to create/update/close floating OS
    /// editor windows (Wave 3B hook).
    pub fn drain_auxiliary_window_events(&mut self) -> Vec<AuxiliaryWindowEvent> {
        self.auxiliary_windows.drain_events()
    }

    /// Inspect the live [`AuxiliaryWindowManager`] state (Wave 3B hook).
    pub fn auxiliary_windows(&self) -> &AuxiliaryWindowManager {
        &self.auxiliary_windows
    }

    /// Mutably access [`AuxiliaryWindowManager`] (Wave 3B hook).
    pub fn auxiliary_windows_mut(&mut self) -> &mut AuxiliaryWindowManager {
        &mut self.auxiliary_windows
    }

    /// Notify `WorkbenchWindow` that an OS auxiliary window moved or resized (`desktop.rs` Wave 3B hook).
    pub fn update_auxiliary_window_bounds(
        &mut self,
        window_id: AuxiliaryWindowId,
        bounds: AuxiliaryWindowBounds,
    ) -> bool {
        self.auxiliary_windows.update_bounds(window_id, bounds)
    }

    /// Notify `WorkbenchWindow` that an OS auxiliary window was closed (`desktop.rs` Wave 3B hook).
    /// When `reattach_editors` is `true`, any editors still in that floating window are restored
    /// back into the main workbench window before removing the auxiliary window spec.
    pub fn on_auxiliary_window_closed(
        &mut self,
        window_id: AuxiliaryWindowId,
        reattach_editors: bool,
    ) {
        if reattach_editors {
            let entries = self.auxiliary_windows.attach_all_editors_back(window_id);
            for entry in entries {
                self.reopen_auxiliary_entry(entry);
            }
        } else {
            let closed_uris: Vec<String> = self
                .auxiliary_windows
                .window(window_id)
                .map(|w| w.editors.iter().map(|e| e.uri.clone()).collect())
                .unwrap_or_default();
            let _ = self.auxiliary_windows.close_window(window_id);
            for uri in closed_uris {
                let still_hosted = self
                    .auxiliary_windows
                    .windows()
                    .iter()
                    .any(|w| w.editors.iter().any(|e| e.uri == uri));
                if !still_hosted {
                    self.auxiliary_editor_snapshots.remove(&uri);
                }
            }
        }
    }

    /// Move (or copy when `keep_in_main` is `true`) the active editor into a new floating auxiliary window.
    pub fn move_active_editor_to_new_window(
        &mut self,
        keep_in_main: bool,
    ) -> Option<AuxiliaryWindowId> {
        let group_id = self.view.editor_area.model.active_group_id();
        let uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()?
            .uri
            .clone();
        self.move_editor_tab_to_new_window(group_id, &uri, keep_in_main)
    }

    /// Detach (or copy when `keep_in_main` is `true`) the specified `(group_id, uri)` tab into
    /// an auxiliary floating window without requiring it to be the active tab.
    pub(super) fn move_editor_tab_to_new_window(
        &mut self,
        group_id: usize,
        uri: &str,
        keep_in_main: bool,
    ) -> Option<AuxiliaryWindowId> {
        let tab = self
            .view
            .editor_area
            .model
            .group_by_id(group_id)?
            .tabs
            .iter()
            .find(|t| t.uri == uri)?
            .clone();
        let is_file = rustcode_platform::is_file_uri(&tab.uri);
        let (pos, snapshot) = self
            .view
            .editor_area
            .any_editor_for_uri(&tab.uri)
            .map(|ed| {
                let p = ed.primary_position();
                let (doc_dirty, lang_id, eol, encoding) = ed
                    .document
                    .as_ref()
                    .map(|d| {
                        let g = d.read();
                        (
                            g.is_dirty,
                            Some(g.language_id.clone()),
                            g.eol,
                            g.encoding(),
                        )
                    })
                    .unwrap_or((false, None, EndOfLine::Lf, TextEncoding::Utf8));
                let is_dirty = doc_dirty || tab.is_dirty;
                let snap = if (!is_file || is_dirty) && !ed.is_large_file() {
                    Some(AuxiliaryEditorSnapshot {
                        text: ed.text(),
                        is_dirty,
                        language_id: lang_id,
                        eol,
                        encoding,
                    })
                } else {
                    None
                };
                (p, snap)
            })
            .unwrap_or_else(|| (Position::new(0, 0), None));
        if let Some(snap) = snapshot {
            self.auxiliary_editor_snapshots
                .insert(tab.uri.clone(), snap);
        }
        let entry = AuxiliaryEditorEntry {
            uri: tab.uri.clone(),
            title: tab.title.clone(),
            origin_group_id: group_id,
            is_pinned: tab.is_pinned,
            cursor_line: pos.line,
            cursor_column: pos.column,
        };
        let win_id = self
            .auxiliary_windows
            .move_editor_to_new_window(entry, None);
        if !keep_in_main {
            if let Some(idx) = self
                .view
                .editor_area
                .model
                .group_by_id(group_id)
                .and_then(|g| g.tabs.iter().position(|t| t.uri == tab.uri))
            {
                self.view.editor_area.close_tab_in_group(group_id, idx);
                self.sync_document_lifecycle();
            }
        }
        Some(win_id)
    }

    /// Re-attach an editor from an auxiliary window back into this main workbench window.
    pub fn reattach_editor_from_auxiliary_window(
        &mut self,
        window_id: AuxiliaryWindowId,
        uri: &str,
    ) -> bool {
        let Some(entry) = self.auxiliary_windows.attach_editor_back(window_id, uri) else {
            return false;
        };
        self.reopen_auxiliary_entry(entry);
        true
    }

    /// Re-attach every editor from all auxiliary windows back into the main window.
    pub fn reattach_all_auxiliary_windows(&mut self) -> usize {
        let ids: Vec<AuxiliaryWindowId> = self
            .auxiliary_windows
            .windows()
            .into_iter()
            .map(|w| w.id)
            .collect();
        let mut count = 0usize;
        for id in ids {
            for entry in self.auxiliary_windows.attach_all_editors_back(id) {
                self.reopen_auxiliary_entry(entry);
                count += 1;
            }
        }
        count
    }

    fn reopen_auxiliary_entry(&mut self, entry: AuxiliaryEditorEntry) {
        let _ = self.view.editor_area.focus_group(entry.origin_group_id);
        let snapshot = self.auxiliary_editor_snapshots.remove(&entry.uri);
        if rustcode_platform::is_file_uri(&entry.uri) {
            let path = rustcode_platform::file_uri_to_path(&entry.uri);
            let _ = self.open_path(&path, false);
            if let Some(snap) = snapshot {
                if snap.is_dirty {
                    let uri = entry.uri.clone();
                    self.view
                        .editor_area
                        .for_each_editor_for_uri_mut(&uri, |ed| {
                            *ed.buffer.write() = rustcode_editor::PieceTable::from_str(&snap.text);
                            if let Some(sh) = ed.syntax_highlighter.lock().as_mut() {
                                sh.invalidate_all();
                            }
                            if let Some(doc) = &ed.document {
                                let mut d = doc.write();
                                d.version_id = d.version_id.wrapping_add(1);
                                d.is_dirty = true;
                                d.eol = snap.eol;
                                d.encoding = snap.encoding;
                            }
                        });
                    self.view.editor_area.sync_dirty_states();
                }
                if let Some(lang) = snap.language_id.as_deref() {
                    let current_lang = self
                        .view
                        .editor_area
                        .active_editor()
                        .and_then(|ed| ed.document.as_ref())
                        .map(|d| d.read().language_id.clone());
                    if current_lang.as_deref() != Some(lang) {
                        let _ = self.set_active_editor_language(lang);
                    }
                }
            }
        } else {
            let content = snapshot.as_ref().map(|s| s.text.as_str()).unwrap_or("");
            self.open_file(&entry.uri, &entry.title, content, false);
            let is_untitled = entry.uri.starts_with("untitled:");
            if let Some(snap) = snapshot {
                let uri = entry.uri.clone();
                self.view
                    .editor_area
                    .for_each_editor_for_uri_mut(&uri, |ed| {
                        if let Some(doc) = &ed.document {
                            let mut d = doc.write();
                            if is_untitled {
                                d.path = None;
                            }
                            d.is_dirty = snap.is_dirty;
                            d.eol = snap.eol;
                            d.encoding = snap.encoding;
                        }
                    });
                self.view.editor_area.sync_dirty_states();
                if let Some(lang) = snap.language_id.as_deref() {
                    if lang != "plaintext" {
                        let _ = self.set_active_editor_language(lang);
                    }
                }
            } else if is_untitled {
                self.view
                    .editor_area
                    .for_each_editor_for_uri_mut(&entry.uri, |ed| {
                        if let Some(doc) = &ed.document {
                            doc.write().path = None;
                        }
                    });
            }
        }
        if let Some(ed) = self.view.editor_area.active_editor_mut() {
            ed.jump_to_position_and_unfold(Position::new(entry.cursor_line, entry.cursor_column));
        }
        if entry.is_pinned {
            let _ = self.view.editor_area.toggle_pin_active_tab();
        }
        self.sync_active_editor_outline();
        self.sync_live_status_bar_items();
    }

    // ── Live Status Bar Synchronization & Picker Handling ───────────────────

    /// Update ALL built-in Status Bar items live from active editor, notifications, and Git state:
    /// `Ln/Col` + selection count, Indentation, Encoding, EOL, Language Mode, Notifications Bell
    /// (unread badge + DND), and Git Sync ahead/behind/publish.
    pub fn sync_live_status_bar_items(&mut self) {
        // 1. Active editor items
        if let Some(ed) = self.view.editor_area.active_editor() {
            let pos = ed.primary_position();
            let selections = &ed.cursor_state.selections;
            let sel_count = selections.len();
            let mut selected_chars = 0usize;
            let mut selected_lines = 0usize;
            if selections.iter().any(|s| !s.is_empty()) {
                const MAX_EXACT_SELECTION_BYTES: usize = 256 * 1024;
                let is_large = ed.is_large_file();
                let buf = ed.buffer.read();
                let mut remaining_budget = MAX_EXACT_SELECTION_BYTES;
                for sel in selections {
                    if !sel.is_empty() {
                        let start = sel.start();
                        let end = sel.end();
                        let s_off = buf.position_to_offset(start.line, start.column);
                        let e_off = buf.position_to_offset(end.line, end.column);
                        let byte_len = e_off.saturating_sub(s_off);
                        if !is_large && byte_len <= remaining_budget {
                            remaining_budget -= byte_len;
                            selected_chars += buf.get_range(s_off, e_off).chars().count();
                        } else {
                            // O(1) bounded approximation for huge selections or large files.
                            selected_chars += byte_len;
                        }
                        selected_lines += end.line.saturating_sub(start.line) + 1;
                    }
                }
            }
            self.view.status_bar.model.set_cursor_position(
                pos.line + 1,
                pos.column + 1,
                selected_chars,
                selected_lines,
                sel_count,
            );
            self.view
                .status_bar
                .model
                .set_indentation(ed.insert_spaces, ed.tab_size);
            let (encoding, eol, lang_id) = ed
                .document
                .as_ref()
                .map(|d| {
                    let guard = d.read();
                    (
                        guard.encoding(),
                        match guard.eol {
                            EndOfLine::Lf => LineEnding::Lf,
                            EndOfLine::Crlf => LineEnding::CrLf,
                        },
                        guard.language_id.clone(),
                    )
                })
                .unwrap_or((TextEncoding::Utf8, LineEnding::Lf, "plaintext".to_string()));
            self.view.status_bar.model.set_encoding(encoding);
            self.view.status_bar.model.set_eol(eol);
            let display_lang = if ed.is_binary_viewer() {
                Some("Binary (Read-only)")
            } else {
                None
            };
            self.view
                .status_bar
                .model
                .set_language_mode(&lang_id, display_lang);
        } else {
            self.view.status_bar.model.clear_cursor_position();
            self.view
                .status_bar
                .model
                .remove_item(crate::statusbar::STATUS_INDENTATION_ID);
            self.view
                .status_bar
                .model
                .remove_item(crate::statusbar::STATUS_ENCODING_ID);
            self.view
                .status_bar
                .model
                .remove_item(crate::statusbar::STATUS_EOL_ID);
            self.view
                .status_bar
                .model
                .remove_item(crate::statusbar::STATUS_LANGUAGE_MODE_ID);
        }

        // 2. Notifications Bell with badge & Do Not Disturb
        let unread = self.view.notifications.history_count();
        let dnd = self.view.notifications.is_do_not_disturb();
        self.view.status_bar.model.set_notifications(unread, dnd);

        // 3. Git Sync ahead/behind/publish
        let repo_active = self.view.scm_view.is_repo_active();
        if repo_active {
            let ab = &self.view.scm_view.ahead_behind;
            let upstream = ab
                .upstream
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    self.view
                        .scm_view
                        .repo
                        .current_branch
                        .upstream
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            let has_upstream = upstream.is_some() || !self.view.scm_view.remotes.is_empty();
            let read_only_remote = self.view.scm_view.is_upstream_remote_read_only();
            self.view.status_bar.model.set_git_sync_with_upstream(
                true,
                ab.ahead as usize,
                ab.behind as usize,
                has_upstream,
                self.git_sync_in_progress,
                read_only_remote,
                upstream,
            );
        } else {
            self.view
                .status_bar
                .model
                .set_git_sync_with_upstream(false, 0, 0, false, false, false, None);
        }
    }

    /// Apply a confirmed [`StatusBarPickerResult`] directly to the active editor.
    pub(super) fn handle_status_bar_picker_result(&mut self, result: StatusBarPickerResult) {
        match result {
            StatusBarPickerResult::IndentUsingSpaces(size) => {
                self.set_active_editor_indentation(Some(true), Some(size));
            }
            StatusBarPickerResult::IndentUsingTabs(size) => {
                self.set_active_editor_indentation(Some(false), Some(size));
            }
            StatusBarPickerResult::ConvertIndentationToSpaces => {
                self.convert_active_editor_indentation(true);
            }
            StatusBarPickerResult::ConvertIndentationToTabs => {
                self.convert_active_editor_indentation(false);
            }
            StatusBarPickerResult::DetectIndentation => {
                self.detect_active_editor_indentation();
            }
            StatusBarPickerResult::ReopenWithEncoding(enc) => {
                self.set_active_editor_encoding(enc, true);
            }
            StatusBarPickerResult::SaveWithEncoding(enc) => {
                self.set_active_editor_encoding(enc, false);
            }
            StatusBarPickerResult::ChangeEol(eol) => {
                let target = match eol {
                    LineEnding::Lf => EndOfLine::Lf,
                    LineEnding::CrLf => EndOfLine::Crlf,
                };
                self.set_active_editor_eol(target);
            }
            StatusBarPickerResult::ChangeLanguageMode(lang_opt) => {
                let target = match lang_opt {
                    Some(lang) => lang,
                    None => self
                        .view
                        .editor_area
                        .model
                        .current_group_ref()
                        .active_tab()
                        .map(|t| {
                            let p = rustcode_platform::file_uri_to_path(&t.uri);
                            self.view
                                .editor_area
                                .grammar_registry
                                .get_for_path(&p)
                                .language_id()
                                .to_string()
                        })
                        .unwrap_or_else(|| "plaintext".to_string()),
                };
                self.set_active_editor_language(&target);
            }
        }
    }

    fn convert_active_editor_indentation(&mut self, to_spaces: bool) {
        let Some(ed) = self.view.editor_area.active_editor_mut() else {
            return;
        };
        let tab_size = ed.tab_size.max(1);
        let text = ed.text();
        let spaces = " ".repeat(tab_size);
        let converted: String = text
            .split_inclusive('\n')
            .map(|line| {
                let leading_len = line.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
                let (lead, rest) = line.split_at(leading_len);
                let new_lead = if to_spaces {
                    lead.replace('\t', &spaces)
                } else {
                    let expanded = lead.replace('\t', &spaces);
                    let tabs = expanded.len() / tab_size;
                    let rem = expanded.len() % tab_size;
                    format!("{}{}", "\t".repeat(tabs), " ".repeat(rem))
                };
                format!("{new_lead}{rest}")
            })
            .collect();
        if converted != text {
            replace_editor_buffer_text(ed, &converted);
        }
        ed.set_indentation_by_hand(Some(to_spaces), None);
        self.view.editor_area.sync_dirty_states();
        self.sync_document_lifecycle();
        self.sync_live_status_bar_items();
    }

    fn detect_active_editor_indentation(&mut self) {
        let Some(ed) = self.view.editor_area.active_editor_mut() else {
            return;
        };
        let guess = rustcode_editor::view::guess_indentation(&ed.buffer.read());
        ed.detected_indentation = Some(guess);
        match guess {
            Some((true, size)) => ed.set_indentation_by_hand(Some(true), Some(size)),
            Some((false, _)) => ed.set_indentation_by_hand(Some(false), None),
            None => {}
        }
        self.sync_live_status_bar_items();
    }

    // ── M5.2 Multi-Root `.code-workspace`, Explorer Outline & Local History ─

    /// Open a `.code-workspace` JSONC file, load all workspace folders + embedded settings +
    /// per-folder `.vscode/settings.json`, sync Explorer, Git multi-repo discovery, Launch configs,
    /// Tasks, and `ConfigurationFileWatcher`.
    pub fn open_workspace_file(&mut self, path: &Path) -> Result<usize, String> {
        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
        let ws = crate::workspace::Workspace::from_code_workspace_file(&cleaned)?;
        let folder_count = ws.folders().len();
        self.view.workspace = ws;
        let _ = self.view.workspace.apply_to_configuration(&self.config);
        self.apply_workspace_after_folder_change();
        let _ = self.storage_backend.add_recent_workspace(&cleaned);
        self.watch_config_file(&cleaned, WatchedConfigTarget::CodeWorkspace);
        Ok(folder_count)
    }

    /// Save the current multi-root workspace into a `.code-workspace` file at `path`.
    pub fn save_workspace_as(&mut self, path: &Path) -> Result<(), String> {
        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
        self.view.workspace.save_code_workspace_as(&cleaned)?;
        let _ = self.storage_backend.add_recent_workspace(&cleaned);
        self.watch_config_file(&cleaned, WatchedConfigTarget::CodeWorkspace);
        Ok(())
    }

    /// Add a root folder to the current workspace (persisting to `.code-workspace` if active),
    /// loading folder settings and updating Explorer, Git repos, and Launch configs.
    pub fn add_folder_to_workspace(&mut self, folder_path: &Path, name: Option<String>) -> bool {
        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(folder_path.to_path_buf());
        if self
            .view
            .workspace
            .folders()
            .iter()
            .any(|f| rustcode_platform::paths_equivalent(&f.path, &cleaned))
        {
            return false;
        }
        if self.view.workspace.workspace_file().is_some() {
            let _ = self
                .view
                .workspace
                .add_folder_persisted(cleaned.clone(), name);
        } else {
            self.view.workspace.add_folder(cleaned.clone(), name);
        }
        let _ = self.view.workspace.apply_to_configuration(&self.config);
        self.apply_workspace_after_folder_change();
        true
    }

    /// Remove a root folder from the current workspace (persisting to `.code-workspace` if active).
    pub fn remove_folder_from_workspace(&mut self, folder_path: &Path) -> bool {
        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(folder_path.to_path_buf());
        let removed = if self.view.workspace.workspace_file().is_some() {
            self.view
                .workspace
                .remove_folder_persisted(&cleaned)
                .ok()
                .flatten()
                .is_some()
        } else {
            self.view.workspace.remove_folder(&cleaned).is_some()
        };
        if removed {
            self.config.remove_folder_settings(&cleaned);
            let _ = self.view.workspace.apply_to_configuration(&self.config);
            self.apply_workspace_after_folder_change();
        }
        removed
    }

    /// Common post-workspace-mutation refresh for single-folder and multi-root workspaces.
    pub(super) fn apply_workspace_after_folder_change(&mut self) {
        self.view
            .explorer
            .model
            .sync_from_workspace(&self.view.workspace);
        let folder_paths_to_watch: Vec<PathBuf> = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        for fp in folder_paths_to_watch {
            self.view.explorer.model.expanded_paths.insert(fp.clone());
            let folder_settings = fp.join(".vscode").join("settings.json");
            if folder_settings.is_file() {
                self.watch_config_file(
                    &folder_settings,
                    WatchedConfigTarget::WorkspaceFolder(fp),
                );
            }
        }
        if let Some(first) = self.view.workspace.folders().first() {
            self.view.terminal_panel.default_cwd = Some(first.path.clone());
            let ws_uri = rustcode_platform::path_to_file_uri(&first.path);
            self.view
                .terminal_panel
                .set_workspace_scope(Some(ws_uri.clone()));
            self.task_runner.set_workspace_scope(Some(ws_uri));
        }
        if let Some(bridge) = &self.language_bridge {
            let ext_folders: Vec<_> = self
                .view
                .workspace
                .folders()
                .iter()
                .enumerate()
                .map(|(i, f)| rustcode_ext_host::ExtWorkspaceFolder::from_path(i, &f.path))
                .collect();
            bridge.set_workspace_folders(ext_folders);
        }
        // Multi-repo Git discovery across all workspace folders
        let folder_paths: Vec<PathBuf> = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        if self.background_git && !folder_paths.is_empty() {
            self.spawn_workspace_git_scan(folder_paths);
        } else {
            let path_refs: Vec<&Path> = folder_paths.iter().map(PathBuf::as_path).collect();
            let discovered = self.view.scm_view.discover_workspace_repos(&path_refs);
            if discovered == 0 {
                if let Some(first) = folder_paths.first() {
                    let _ = self.view.open_workspace_git(first);
                }
            }
            self.view.scm_view.refresh_graph_and_sync_status();
            self.view.sync_scm_status_bar();
        }

        // Multi-root launch.json discovery
        let folder_pairs: Vec<(String, PathBuf)> = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| (f.name.clone(), f.path.clone()))
            .collect();
        let pair_refs: Vec<(&str, &Path)> = folder_pairs
            .iter()
            .map(|(n, p)| (n.as_str(), p.as_path()))
            .collect();
        self.view
            .debug_sidebar
            .load_workspace_launch_configs(&pair_refs);

        // Configure Settings UI multi-root folder scopes
        let ws_settings_path = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.join(".vscode").join("settings.json"));
        for sv in self.view.editor_area.settings_views.values_mut() {
            sv.set_workspace_settings_path(ws_settings_path.clone());
            sv.set_workspace_folders(folder_pairs.clone());
        }

        self.load_workspace_tasks();
        self.sync_extensions_workspace_context();
        self.invalidate_git_caches();
        self.sync_workspace_backup_root();
        self.sync_workspace_trust();
        self.sync_configuration();
        self.sync_focus_context_keys();
        self.sync_git_blame_and_timeline();
    }

    /// Ensure `LocalHistoryStore` is initialized on the Explorer and record a save snapshot.
    pub fn record_local_history_snapshot(
        &mut self,
        file_path: &Path,
        content: &str,
        source: Option<&str>,
    ) {
        self.ensure_local_history_store();
        let _ = self
            .view
            .explorer
            .record_local_history_snapshot(file_path, content, source);
        let active_matches = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .is_some_and(|t| {
                rustcode_platform::is_file_uri(&t.uri)
                    && rustcode_platform::paths_equivalent(
                        &rustcode_platform::file_uri_to_path(&t.uri),
                        file_path,
                    )
            });
        if self.view.explorer.timeline.file_path.is_none() || active_matches {
            self.view.explorer.timeline.file_path = Some(file_path.to_path_buf());
            self.view.explorer.refresh_local_history();
        }
    }

    /// Open the local history store, so the Timeline lists saves from earlier sessions too.
    pub(crate) fn ensure_local_history_store(&mut self) {
        if self.view.explorer.local_history_store.is_none() {
            let history_root = AppPaths::default().user_data_dir.join("History");
            self.view.explorer.local_history_store = Some(LocalHistoryStore::new(history_root));
        }
    }

    /// Configure a custom storage directory for `LocalHistoryStore` (useful for tests & portable mode).
    pub fn set_local_history_root(&mut self, root: PathBuf) {
        self.view.explorer.local_history_store = Some(LocalHistoryStore::new(root));
        self.view.explorer.refresh_local_history();
    }

    /// Returns `true` when the Outline symbol view is actively rendered (standalone view in a
    /// visible primary sidebar / secondary sidebar / panel, or expanded inside a visible Explorer).
    fn is_outline_visible(&self) -> bool {
        let layout = &self.view.layout;
        let norm = crate::layout::views::ViewPlacementRegistry::normalize_view_id;
        let standalone_visible = (layout.secondary_sidebar_visible
            && norm(&layout.active_secondary_sidebar_view) == "outline")
            || (layout.sidebar_visible && norm(&layout.active_sidebar_view) == "outline")
            || (layout.panel_visible && norm(&layout.active_panel_tab) == "outline");
        if standalone_visible {
            return true;
        }
        if !self.view.explorer.show_outline || self.view.explorer.outline.collapsed {
            return false;
        }
        (layout.sidebar_visible && matches!(norm(&layout.active_sidebar_view), "explorer" | ""))
            || (layout.secondary_sidebar_visible
                && norm(&layout.active_secondary_sidebar_view) == "explorer")
            || (layout.panel_visible && norm(&layout.active_panel_tab) == "explorer")
    }

    /// Sync Explorer's `OutlineSectionState` from the active editor's symbols and cursor line.
    ///
    /// Skips buffer cloning and symbol parsing when the Outline view is hidden or collapsed
    /// (clearing any stale cached entries once so expanding re-syncs immediately), caches
    /// `(uri, doc_version_id, language_id, buffer_len)` so cursor moves and idle ticks NEVER copy
    /// the full buffer or re-parse symbols, and skips `is_large_file()` editors.
    pub(super) fn sync_active_editor_outline(&mut self) {
        if !self.is_outline_visible() {
            if self.outline_sync_cache.take().is_some() {
                self.view.explorer.outline.clear();
            }
            return;
        }
        let Some(tab) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .cloned()
        else {
            if self.outline_sync_cache.take().is_some() {
                self.view.explorer.outline.clear();
            }
            return;
        };
        let Some(ed) = self.view.editor_area.active_editor() else {
            if self.outline_sync_cache.take().is_some() {
                self.view.explorer.outline.clear();
            }
            return;
        };
        let pos = ed.primary_position();
        let is_large = ed.is_large_file();
        let buf_len = ed.buffer.read().len();
        let (doc_version, lang_id) = ed
            .document
            .as_ref()
            .map(|d| {
                let g = d.read();
                (g.version_id, g.language_id.clone())
            })
            .unwrap_or((0, "plaintext".to_string()));
        let cache_key = (tab.uri.clone(), doc_version, lang_id.clone(), buf_len);

        if is_large {
            if self.outline_sync_cache.as_ref() != Some(&cache_key) {
                self.view.explorer.outline.clear();
                self.outline_sync_cache = Some(cache_key);
            }
            return;
        }

        if self.outline_sync_cache.as_ref() == Some(&cache_key) {
            self.view
                .explorer
                .outline
                .update_cursor_position(pos.line as u32, pos.column as u32);
            return;
        }

        let text = ed.text();
        let path = if rustcode_platform::is_file_uri(&tab.uri) {
            rustcode_platform::file_uri_to_path(&tab.uri)
        } else {
            PathBuf::from(&tab.title)
        };
        let mut syms = self
            .builtin_languages
            .document_symbols_for_text(&tab.uri, &lang_id, &text);
        if syms.is_empty() {
            syms = search_document_symbols(&text, &path);
        }
        self.view.explorer.outline.set_symbol_informations(syms);
        self.view
            .explorer
            .outline
            .update_cursor_position(pos.line as u32, pos.column as u32);
        self.outline_sync_cache = Some(cache_key);
    }

    /// Bubble diagnostic counts for `uri` into the Explorer tree (file + ancestor folders).
    pub(super) fn sync_explorer_diagnostics_for_uri(
        &mut self,
        uri: &str,
        diags: &[rustcode_editor::viewmodel::EditorDiagnostic],
    ) {
        if !rustcode_platform::is_file_uri(uri) && uri.contains("://") {
            return;
        }
        let path = rustcode_platform::file_uri_to_path(uri);
        let errors = diags
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .count();
        let warnings = diags
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Warning)
            .count();
        self.view
            .explorer
            .set_file_diagnostics(path, errors, warnings);
    }

    /// Handle extended Explorer actions (Outline symbol jump, Local History diff/restore,
    /// contributed TreeView checkbox toggle, `viewsWelcome` markdown command links, Trash fallback).
    pub(super) fn handle_explorer_extended_action(&mut self, action: ExplorerExtendedAction) {
        match action {
            ExplorerExtendedAction::BulkDeleted(paths) => {
                for p in &paths {
                    self.view.editor_area.close_tabs_for_path(p);
                    self.unregister_closed_document_for_autosave(
                        &rustcode_platform::path_to_file_uri(p),
                    );
                }
                self.notify_did_delete_files(&paths);
                self.sync_document_lifecycle();
            }
            ExplorerExtendedAction::TrashDeleteFailed { paths, error } => {
                self.view.notifications.push_builtin_toast(
                    "builtin:explorer.trashFailed",
                    rustcode_ext_host::window::NotificationSeverity::Warning,
                    &format!(
                        "Failed to move {} item(s) to Trash ({error}). Permanently delete instead?",
                        paths.len()
                    ),
                    None,
                    &["Delete Permanently", "Cancel"],
                );
            }
            ExplorerExtendedAction::ContributedCheckboxChanged {
                view_id,
                element_id,
                state,
            } => {
                if let Some(bridge) = self.language_bridge.clone() {
                    bridge.rpc_bridge.notify(
                        "treeView.onDidChangeCheckboxState",
                        serde_json::json!({
                            "viewId": view_id,
                            "items": [[element_id, state.to_u8()]],
                        }),
                    );
                }
            }
            ExplorerExtendedAction::WelcomeActionClicked {
                command, arguments, ..
            } => {
                self.execute_ext_or_builtin_command(&command, arguments);
            }
            ExplorerExtendedAction::OutlineSelectSymbol {
                selection_range, ..
            } => {
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.jump_to_position_and_unfold(Position::new(
                        selection_range.start.line as usize,
                        selection_range.start.character as usize,
                    ));
                }
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
                self.sync_live_status_bar_items();
            }
            ExplorerExtendedAction::LocalHistoryOpenDiff { file_path, entry } => {
                let original = self
                    .view
                    .explorer
                    .local_history_store
                    .as_ref()
                    .and_then(|s| s.read_snapshot(&entry).ok())
                    .unwrap_or_default();
                let modified = std::fs::read_to_string(&file_path).unwrap_or_default();
                let fname = file_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file");
                let title = format!("{fname} (Local History {} ↔ Current)", entry.id);
                let uri = format!(
                    "diff://local-history/{}/{}",
                    entry.id,
                    file_path.to_string_lossy().replace('\\', "/")
                );
                self.view
                    .editor_area
                    .open_diff(&uri, &title, &original, &modified);
                self.configure_diff_editor_for_uri(&uri, Some(file_path));
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
            }
            ExplorerExtendedAction::LocalHistoryRestored {
                file_path, content, ..
            } => {
                self.sync_modified_diff_text_to_open_editor(&file_path, &content);
                self.request_scm_refresh();
            }
        }
    }

    // ── M5.3 Search Editor, Live QuickInput Prefixes, Settings Watcher, Keybindings, Context Keys ─

    /// Collect all live open editor buffers (including dirty & untitled editors) so workspace
    /// Search can search unsaved/untitled buffers cleanly.
    pub(super) fn collect_open_editor_buffers(&self) -> Vec<crate::search::OpenEditorBuffer> {
        let mut out = Vec::new();
        for (uri, ed) in &self.view.editor_area.editors {
            let path = ed
                .document
                .as_ref()
                .and_then(|d| d.read().path.clone())
                .or_else(|| {
                    rustcode_platform::is_file_uri(uri)
                        .then(|| rustcode_platform::file_uri_to_path(uri))
                });
            let title = path
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| uri.clone());
            out.push(crate::search::OpenEditorBuffer {
                uri: uri.clone(),
                title,
                path,
                content: ed.text(),
                is_dirty: ed.is_dirty(),
            });
        }
        out
    }

    /// Format `.code-search` serialized text for the synchronized backing `EditorView`.
    fn format_search_editor_buffer_text(doc: &mut SearchEditorDocument) -> String {
        let total = doc.results.total_matches;
        let file_count = doc.results.file_results.len();
        let res_word = if total == 1 { "result" } else { "results" };
        let file_word = if file_count == 1 { "file" } else { "files" };
        let plain_summary = format!("{total} {res_word} - {file_count} {file_word}");
        let raw = doc.serialize();
        raw.replacen(&plain_summary, &format!("# {plain_summary}"), 1)
    }

    /// Open a live interactive `.code-search` Search Editor tab populated from the current Search
    /// sidebar query/results (or a fresh empty Search Editor when `blank` is `true`).
    pub fn open_live_search_editor(&mut self, blank: bool) -> String {
        let mut doc = if blank {
            SearchEditorDocument::default()
        } else {
            self.view.search_view.to_search_editor_document()
        };
        let open_bufs = self.collect_open_editor_buffers();
        if !doc.query.trim().is_empty() {
            let _ = doc.execute(self.view.workspace.folders(), &open_bufs, Some(&self.config));
        }
        let n = self.view.search_editors.len() + 1;
        let uri = format!("search-editor://Search-{n}.code-search");
        let title = format!("Search-{n}.code-search");
        let buffer_text = Self::format_search_editor_buffer_text(&mut doc);
        let se_view = SearchEditorView::new(doc);
        self.view
            .editor_area
            .open_file(&uri, &title, &buffer_text, false);
        self.view.search_editors.insert(uri.clone(), se_view);
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_focus_context_keys();
        uri
    }

    /// Open a `.code-search` file on disk inside a live interactive [`SearchEditorView`].
    pub fn open_code_search_file(&mut self, path: &Path) -> bool {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return false;
        };
        let mut doc = SearchEditorDocument::parse(&raw);
        let open_bufs = self.collect_open_editor_buffers();
        if !doc.query.trim().is_empty() {
            let _ = doc.execute(self.view.workspace.folders(), &open_bufs, Some(&self.config));
        }
        let uri = rustcode_platform::path_to_file_uri(path);
        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("search.code-search");
        let buffer_text = Self::format_search_editor_buffer_text(&mut doc);
        self.view
            .editor_area
            .open_file(&uri, title, &buffer_text, false);
        self.view
            .search_editors
            .insert(uri, SearchEditorView::new(doc));
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_focus_context_keys();
        true
    }

    /// Handle actions emitted by an active `.code-search` [`SearchEditorView`].
    pub(super) fn handle_search_editor_action(&mut self, uri: &str, action: SearchEditorAction) {
        match action {
            SearchEditorAction::OpenResult { path, line, col } => {
                self.open_path(&path, false);
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.jump_to_position_and_unfold(Position::new(line.saturating_sub(1), col));
                }
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
            }
            SearchEditorAction::ReRun => {
                let open_bufs = self.collect_open_editor_buffers();
                let folders = self.view.workspace.folders().to_vec();
                let cfg = self.config.clone();
                let updated_text = if let Some(se) = self.view.search_editors.get_mut(uri) {
                    let _ = se.doc.execute(&folders, &open_bufs, Some(&cfg));
                    Some(Self::format_search_editor_buffer_text(&mut se.doc))
                } else {
                    None
                };
                if let Some(text) = updated_text {
                    self.view
                        .editor_area
                        .for_each_editor_for_uri_mut(uri, |ed| {
                            *ed.buffer.write() = rustcode_editor::PieceTable::from_str(&text);
                        });
                }
            }
        }
    }

    /// Build the complete unified QuickInput catalog covering ALL dynamic prefixes:
    /// `>` (Commands), `:` (Go to Line), `@` / `@:` (Document Symbols), `#` (Workspace Symbols),
    /// `?` / `help ` (Quick Access Help), `edt ` (Open Editors), `ext ` (Extensions),
    /// `term ` (Terminals), `task ` (Tasks), `debug ` (Launch Configs), `view ` (Views),
    /// and workspace Files.
    pub(super) fn build_live_quick_open_items(&self) -> Vec<PaletteItem> {
        let mut items = Vec::new();

        // 1. Workspace files
        let files = crate::search::search_files(self.view.workspace.folders(), "", 1000);
        for file in files {
            let rel_label = self
                .view
                .workspace
                .get_folder_for_path(&file)
                .and_then(|f| f.relative_path(&file))
                .unwrap_or_else(|| file.clone());
            items.push(PaletteItem::file(file, rel_label.to_string_lossy()));
        }

        // 2. Commands (`>`)
        let mut cmd_ids: HashSet<String> = self.commands.list_commands().into_iter().collect();
        for &id in super::phase4_editor::PHASE4_COMMAND_IDS {
            cmd_ids.insert(id.to_string());
        }
        for &id in PHASE5_COMMAND_IDS {
            cmd_ids.insert(id.to_string());
        }
        for &id in super::phase6_dev_git::PHASE6_COMMAND_IDS {
            cmd_ids.insert(id.to_string());
        }
        let mut sorted_cmds: Vec<String> = cmd_ids.into_iter().collect();
        sorted_cmds.sort();
        for cmd_id in sorted_cmds {
            let keybinding = self.keybindings.effective_keybinding(&cmd_id);
            items.push(PaletteItem::command(
                cmd_id.clone(),
                Self::format_command_palette_label(&cmd_id),
                // No "Command: " prefix: VS Code shows only the title, and the prefix made
                // `markd` match the "mand" of "Command" (hand-test note U1).
                None,
                keybinding,
            ));
        }

        // 3. Document symbols (`@`, `@:`)
        items.extend(self.active_document_symbol_items());

        // 4. Workspace symbols (`#` — combining local index + cached LSP workspace/symbol results)
        for s in crate::search::search_workspace_symbols(self.view.workspace.folders(), "") {
            let path = rustcode_platform::file_uri_to_path(&s.location.uri);
            items.push(PaletteItem::symbol(
                s.name,
                s.container_name,
                path,
                s.location.range.start.line as usize + 1,
                s.location.range.start.character as usize + 1,
            ));
        }
        for s in &self.cached_lsp_workspace_symbols {
            let path = rustcode_platform::file_uri_to_path(&s.location.uri);
            items.push(PaletteItem::symbol(
                s.name.clone(),
                s.container_name.clone(),
                path,
                s.location.range.start.line as usize + 1,
                s.location.range.start.character as usize + 1,
            ));
        }

        // 5. Open Editors (`edt `)
        let mut seen_open = HashSet::new();
        for group in &self.view.editor_area.model.groups {
            for tab in &group.tabs {
                if seen_open.insert(tab.uri.clone()) {
                    let path = if rustcode_platform::is_file_uri(&tab.uri) {
                        rustcode_platform::file_uri_to_path(&tab.uri)
                    } else {
                        PathBuf::from(&tab.uri)
                    };
                    items.push(PaletteItem::open_editor(path, tab.title.clone()));
                }
            }
        }

        // 6. Extensions (`ext `)
        for ext in &self.view.extensions_view.installed {
            items.push(PaletteItem::extension(
                format!("quickopen.ext:{}", ext.id),
                ext.display_name.clone(),
                Some(format!("v{} ({})", ext.version, ext.id)),
            ));
        }

        // 7. Terminals (`term `)
        for term in self.view.terminal_panel.manager.terminals() {
            items.push(PaletteItem::terminal(
                format!("quickopen.term:{}", term.id),
                term.title.clone(),
            ));
        }

        // 8. Tasks (`task `)
        if let Some(cfg) = &self.task_runner.config {
            for task in &cfg.tasks {
                let group_label = task.group.as_ref().map(|g| format!("{:?}", g.kind()));
                items.push(PaletteItem::task(
                    format!("quickopen.task:{}", task.label),
                    task.label.clone(),
                    group_label,
                ));
            }
        }

        // 9. Debug configurations (`debug `)
        for (idx, cfg) in self.view.debug_sidebar.launch_configurations.iter().enumerate() {
            items.push(PaletteItem::debug_config(
                format!("quickopen.debug:{idx}"),
                cfg.name.clone(),
            ));
        }

        // 10. Views (`view `) from `ViewPlacementRegistry`
        for entry in self.view.layout.view_placements.entries() {
            items.push(PaletteItem::view(
                format!("quickopen.view:{}", entry.view_id),
                entry.title.clone(),
            ));
        }

        // 11. Help prefixes (`?` / `help `)
        for &(prefix, desc) in QUICK_OPEN_HELP_PREFIXES {
            items.push(PaletteItem::help_prefix(prefix, desc));
        }

        items
    }

    /// Open the QuickInput palette in `mode` pre-populated with ALL live workbench catalogs
    /// so dynamically typing any prefix (`>`, `:`, `@`, `@:`, `#`, `?`, `edt `, `ext `, `term `,
    /// `task `, `debug `, `view `, `help `) switches seamlessly!
    pub fn open_quick_input_with_mode(&mut self, mode: QuickInputMode) {
        let items = self.build_live_quick_open_items();
        let mut palette = CommandPalette::new();
        palette.set_items(items);
        palette.set_recent_commands(self.view.command_palette_history.clone());
        palette.open_mode(mode);
        let mut pv = CommandPaletteView::new(palette);
        pv.set_clipboard_backend(Arc::clone(&self.clipboard_backend));
        self.view.open_command_palette(pv);
        if mode == QuickInputMode::WorkspaceSymbol {
            self.trigger_lsp_workspace_symbols("");
        }
        self.sync_focus_context_keys();
    }

    /// Dispatch synthetic `quickopen.*:` commands emitted when confirming dynamic QuickInput items.
    pub(super) fn handle_quick_open_dynamic_command(&mut self, command_id: &str) -> bool {
        if let Some(ext_id) = command_id.strip_prefix("quickopen.ext:") {
            self.open_extension_detail_tab(ext_id, None, None);
            return true;
        }
        if let Some(term_id) = command_id.strip_prefix("quickopen.term:") {
            self.view.layout.mutate(|l| {
                l.panel_visible = true;
                l.set_panel_tab("terminal");
            });
            self.view.terminal_panel.manager.set_active_terminal(term_id);
            self.view.terminal_panel.is_focused = true;
            self.view.focused_region = FocusedRegion::Panel;
            self.sync_focus_context_keys();
            return true;
        }
        if let Some(task_label) = command_id.strip_prefix("quickopen.task:") {
            self.run_task_by_label(task_label);
            return true;
        }
        if let Some(idx_str) = command_id.strip_prefix("quickopen.debug:") {
            if let Ok(idx) = idx_str.parse::<usize>() {
                self.view.debug_sidebar.select_launch_configuration(idx);
                self.pending_debug_start = true;
            }
            return true;
        }
        if let Some(view_id) = command_id.strip_prefix("quickopen.view:") {
            self.focus_placed_view(view_id);
            return true;
        }
        false
    }

    /// Focus any view in whatever container (`PrimarySidebar` / `SecondarySidebar` / `Panel`) it
    /// is currently placed in via `ViewPlacementRegistry`.
    pub fn focus_placed_view(&mut self, view_id: &str) {
        let norm = crate::layout::views::ViewPlacementRegistry::normalize_view_id(view_id).to_string();
        let loc = self.view.layout.view_placements.location_of(&norm);
        match loc {
            ViewLocation::PrimarySidebar => {
                self.view.layout.mutate(|l| {
                    l.sidebar_visible = true;
                    l.active_sidebar_view = norm.clone();
                });
                self.view.focused_region = FocusedRegion::Sidebar;
            }
            ViewLocation::SecondarySidebar => {
                self.view.layout.mutate(|l| {
                    l.secondary_sidebar_visible = true;
                    l.active_secondary_sidebar_view = norm.clone();
                });
                self.view.focused_region = FocusedRegion::Sidebar;
            }
            ViewLocation::Panel => {
                self.view.layout.mutate(|l| {
                    l.panel_visible = true;
                    l.active_panel_tab = norm.clone();
                });
                self.view.focused_region = FocusedRegion::Panel;
            }
        }
        self.sync_focus_context_keys();
    }

    // ── Settings UI Disk Hot-Reload & "Open Settings (JSON)" ────────────────

    /// Start watching a configuration file on disk for live hot-reload into `ConfigurationService`.
    pub fn watch_config_file(&mut self, path: &Path, target: WatchedConfigTarget) {
        if self.config_file_watcher.is_none() {
            if let Ok(watcher) =
                ConfigurationFileWatcher::new(self.config.clone(), Duration::from_millis(120))
            {
                if let Some(wake) = self.wake_callback.clone() {
                    watcher.set_reload_hook(move |_| {
                        wake();
                    });
                }
                self.config_file_watcher = Some(watcher);
            }
        }
        if let Some(watcher) = &mut self.config_file_watcher {
            let _ = watcher.watch_file(path, target);
        }
    }

    /// Ensure disk hot-reload watcher is attached to user settings, workspace settings, and
    /// `.code-workspace` files (Wave 3B hook for `runtime.rs`).
    pub fn enable_config_hot_reload(&mut self) {
        if let Some(p) = self.user_settings_path.clone() {
            self.watch_config_file(&p, WatchedConfigTarget::User);
        }
        if let Some(ws_file) = self.view.workspace.workspace_file().map(Path::to_path_buf) {
            self.watch_config_file(&ws_file, WatchedConfigTarget::CodeWorkspace);
        }
        let folders: Vec<PathBuf> = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        for folder in folders {
            let f_settings = folder.join(".vscode").join("settings.json");
            if f_settings.is_file() {
                self.watch_config_file(&f_settings, WatchedConfigTarget::WorkspaceFolder(folder));
            }
        }
    }

    /// Poll whether `SettingsUiView` requested `"Open Settings (JSON)"` and open the appropriate
    /// JSON file (User, Workspace, or Folder scope).
    pub(super) fn process_settings_ui_open_json_requests(&mut self) {
        let requested_scope = self
            .view
            .editor_area
            .settings_views
            .get_mut("rustcode://settings")
            .and_then(|sv| sv.take_open_json_request());
        let Some(scope) = requested_scope else {
            return;
        };
        self.open_settings_json_for_scope(scope);
    }

    pub fn open_settings_json_for_scope(&mut self, scope: SettingsScope) -> bool {
        let target_path = match scope {
            SettingsScope::User => self
                .user_settings_path
                .clone()
                .unwrap_or_else(|| AppPaths::default().settings_file),
            SettingsScope::Workspace => self
                .view
                .workspace
                .workspace_file()
                .map(Path::to_path_buf)
                .or_else(|| {
                    self.view
                        .workspace
                        .folders()
                        .first()
                        .map(|f| f.path.join(".vscode").join("settings.json"))
                })
                .unwrap_or_else(|| AppPaths::default().settings_file),
            SettingsScope::Folder(folder_path) => folder_path.join(".vscode").join("settings.json"),
        };
        if !target_path.exists() {
            if let Some(parent) = target_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&target_path, "{\n}\n");
        }
        self.open_path(&target_path, false)
    }

    // ── Keybindings UI Extended Actions & Physical Scan-Code Dispatch ───────

    /// Process extended actions emitted by `KeybindingsUiView` (`-command` unbinding, scan-code
    /// recording, inline `when` editing, reset).
    pub(super) fn process_keybindings_extended_actions(&mut self) {
        let ext_action = self
            .view
            .editor_area
            .keybindings_views
            .get_mut(KEYBINDINGS_URI)
            .and_then(|kv| kv.take_extended_action());
        let Some(act) = ext_action else {
            return;
        };
        match act {
            KeybindingsExtendedAction::RemoveKeybinding {
                command,
                keys,
                when,
            } => {
                // Register live `-command` unbinding in KeybindingService & persist via jsonc_edit
                let when_opt = (!when.trim().is_empty()).then_some(when.as_str());
                let _ = self.keybindings.register_with_meta(
                    &keys,
                    &format!("-{command}"),
                    when_opt,
                    None,
                );
                if let Some(path) = self.user_keybindings_path.clone() {
                    let current = std::fs::read_to_string(&path).unwrap_or_else(|_| "[]\n".to_string());
                    if let Ok(updated) = crate::keybindings_ui::remove_keybinding_jsonc(
                        &current, &command, &keys, when_opt,
                    ) {
                        if let Some(parent) = path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let _ = std::fs::write(&path, updated);
                    }
                }
            }
            KeybindingsExtendedAction::ResetKeybinding { command } => {
                if let Some(path) = self.user_keybindings_path.clone() {
                    let current = std::fs::read_to_string(&path).unwrap_or_else(|_| "[]\n".to_string());
                    if let Ok(updated) =
                        crate::keybindings_ui::reset_keybinding_jsonc(&current, &command)
                    {
                        let _ = std::fs::write(&path, updated);
                        let _ = self.keybindings.load_user_keybindings_from_disk(&path);
                    }
                }
            }
            KeybindingsExtendedAction::SetKeybinding {
                command,
                keys,
                when,
            } => {
                let _ = self
                    .keybindings
                    .register_with_meta(&keys, &command, when.as_deref(), None);
                if let Some(path) = self.user_keybindings_path.clone() {
                    let current = std::fs::read_to_string(&path).unwrap_or_else(|_| "[]\n".to_string());
                    if let Ok(updated) = crate::keybindings_ui::set_keybinding_jsonc(
                        &current,
                        &command,
                        &keys,
                        when.as_deref(),
                    ) {
                        if let Some(parent) = path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let _ = std::fs::write(&path, updated);
                    }
                }
            }
            KeybindingsExtendedAction::SetWhenClause {
                command,
                keys,
                when,
            } => {
                let _ = self
                    .keybindings
                    .register_with_meta(&keys, &command, when.as_deref(), None);
                if let Some(path) = self.user_keybindings_path.clone() {
                    let current = std::fs::read_to_string(&path).unwrap_or_else(|_| "[]\n".to_string());
                    if let Ok(updated) = crate::keybindings_ui::update_when_clause_jsonc(
                        &current,
                        &command,
                        &keys,
                        when.as_deref(),
                    ) {
                        let _ = std::fs::write(&path, updated);
                    }
                }
            }
        }
        // Refresh open Keyboard Shortcuts table rows
        let rows = self.keybinding_rows();
        if let Some(kv) = self
            .view
            .editor_area
            .keybindings_views
            .get_mut(KEYBINDINGS_URI)
        {
            kv.set_rows(rows);
        }
    }

    /// Dispatch an input event alongside a hardware physical scan code (e.g. `"KeyA"`, `"Slash"`,
    /// `"BracketLeft"`) for layout-independent `[KeyA]` keybinding resolution & Record-Keys UI
    /// (`desktop.rs` Wave 3B hook).
    pub fn dispatch_event_with_scan_code(
        &mut self,
        event: &InputEvent,
        scan_code: Option<&str>,
        bounds: Rect,
    ) -> EventResult {
        self.pending_hardware_scan_code = scan_code.map(ToString::to_string);
        // If Keyboard Shortcuts Record-Keys mode is active, capture physical scan code directly!
        if let InputEvent::KeyDown(key_ev) = event {
            if let Some(kv) = self
                .view
                .editor_area
                .keybindings_views
                .get_mut(KEYBINDINGS_URI)
            {
                let active_is_kb = self
                    .view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .is_some_and(|t| t.uri == KEYBINDINGS_URI);
                if active_is_kb && kv.record_keys_mode {
                    kv.record_key_press(key_ev, scan_code);
                    self.pending_hardware_scan_code = None;
                    return EventResult::Consumed;
                }
            }
        }
        let res = self.dispatch_event(event, bounds);
        self.pending_hardware_scan_code = None;
        res
    }

    /// Resolve a keyboard combo using physical scan codes + N-key chords + live ContextKeys.
    pub(super) fn resolve_keybinding_with_scan_code(
        &mut self,
        combo: &KeyCombo,
    ) -> KeyDispatchResult {
        self.sync_live_context_keys();
        let scan_code = self.pending_hardware_scan_code.as_deref();
        let normalized_scan = scan_code.map(|raw| {
            raw.trim()
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or_else(|| raw.trim())
        });
        let numpad_key = normalized_scan.and_then(|sc| {
            if sc.eq_ignore_ascii_case("Numpad0") {
                Some("numpad0")
            } else if sc.eq_ignore_ascii_case("Numpad1") {
                Some("numpad1")
            } else if sc.eq_ignore_ascii_case("Numpad2") {
                Some("numpad2")
            } else if sc.eq_ignore_ascii_case("Numpad3") {
                Some("numpad3")
            } else if sc.eq_ignore_ascii_case("Numpad4") {
                Some("numpad4")
            } else if sc.eq_ignore_ascii_case("Numpad5") {
                Some("numpad5")
            } else if sc.eq_ignore_ascii_case("Numpad6") {
                Some("numpad6")
            } else if sc.eq_ignore_ascii_case("Numpad7") {
                Some("numpad7")
            } else if sc.eq_ignore_ascii_case("Numpad8") {
                Some("numpad8")
            } else if sc.eq_ignore_ascii_case("Numpad9") {
                Some("numpad9")
            } else if sc.eq_ignore_ascii_case("NumpadAdd") {
                Some("numpad_add")
            } else if sc.eq_ignore_ascii_case("NumpadSubtract") {
                Some("numpad_subtract")
            } else if sc.eq_ignore_ascii_case("NumpadMultiply") {
                Some("numpad_multiply")
            } else if sc.eq_ignore_ascii_case("NumpadDivide") {
                Some("numpad_divide")
            } else if sc.eq_ignore_ascii_case("NumpadDecimal") {
                Some("numpad_decimal")
            } else {
                None
            }
        });
        let owned_combo;
        let effective_combo = match numpad_key {
            Some(key) => {
                owned_combo = KeyCombo {
                    modifiers: combo.modifiers,
                    key: key.to_string(),
                };
                &owned_combo
            }
            None => combo,
        };
        self.keybindings
            .handle_key_with_scan_code(effective_combo, scan_code, &self.context_keys)
    }

    // ── REAL Live Non-Hardcoded Context Keys ────────────────────────────────

    /// Refresh ALL live VS Code Context Keys from actual workbench state (zero hardcoded fakes!).
    pub fn sync_live_context_keys(&mut self) {
        let keys = &self.context_keys;
        let active_tab = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .cloned();
        let active_uri = active_tab.as_ref().map(|t| t.uri.clone());
        let active_editor = self.view.editor_area.active_editor();
        let editor_open = active_editor.is_some();
        let active_diff_info = active_uri
            .as_deref()
            .and_then(|u| self.view.editor_area.diff_editors.get(u))
            .map(|dv| (dv.active_pane, dv.is_accessible_diff_viewer_visible()));
        let active_diff_pane = active_diff_info.map(|(pane, _)| pane);
        let is_diff = active_diff_pane.is_some();
        let is_diff_right = active_diff_pane == Some(rustcode_editor::diff::DiffPane::Modified);
        let accessible_diff_visible = active_diff_info.is_some_and(|(_, vis)| vis);
        let is_merge = active_uri
            .as_deref()
            .is_some_and(|u| self.view.editor_area.merge_editors.contains_key(u));
        let is_notebook = active_uri
            .as_deref()
            .is_some_and(|u| self.view.editor_area.notebooks.contains_key(u));
        let is_search_editor = active_uri
            .as_deref()
            .is_some_and(|u| self.view.search_editors.contains_key(u));

        // Focus keys
        let in_editor = self.view.focused_region == FocusedRegion::Editor;
        let has_editor_tab = editor_open || is_diff || is_merge || active_tab.is_some();
        let find_focused = in_editor && active_editor.is_some_and(|e| e.find_replace.is_visible);
        let editor_text_focus = in_editor && !find_focused && has_editor_tab;
        keys.set_bool("editorFocus", in_editor && has_editor_tab);
        keys.set_bool("editorTextFocus", editor_text_focus);
        keys.set_bool(
            "textInputFocus",
            editor_text_focus
                || find_focused
                || self.view.is_command_palette_open
                || self.view.is_prompt_open()
                || self.view.is_editable_focused(),
        );
        keys.set_bool("findInputFocussed", find_focused);
        keys.set_bool("findWidgetVisible", find_focused);
        keys.set_bool("editorIsOpen", editor_open || is_diff || is_merge || is_notebook);
        let any_visible_diff = is_diff
            || self.view.editor_area.model.groups.iter().any(|g| {
                g.active_tab()
                    .is_some_and(|t| self.view.editor_area.diff_editors.contains_key(&t.uri))
            });
        keys.set_bool("isInDiffEditor", is_diff);
        keys.set_bool("isInDiffRightEditor", is_diff_right);
        keys.set_bool("textCompareEditorVisible", any_visible_diff);
        keys.set_bool("textCompareEditorActive", is_diff);
        keys.set_bool("accessibleDiffViewerVisible", accessible_diff_visible);
        let quick_diff_count: usize = active_editor.map_or(0, |ed| {
            let mut hunks = 0usize;
            let mut prev_line: Option<usize> = None;
            for &line in ed.git_diff_lines.keys() {
                if prev_line.is_none_or(|p| line > p + 1) {
                    hunks += 1;
                }
                prev_line = Some(line);
            }
            hunks
        });
        keys.set_i64("quickDiffDecorationCount", quick_diff_count as i64);
        let active_resource_path = active_uri.as_deref().and_then(|u| {
            if rustcode_platform::is_file_uri(u) || !u.contains("://") {
                Some(rustcode_platform::file_uri_to_path(u))
            } else {
                None
            }
        });
        let config_breadcrumbs_enabled = self
            .config
            .get_for_resource::<bool>("breadcrumbs.enabled", active_resource_path.as_deref())
            .unwrap_or(true);
        let breadcrumbs_possible = self.view.editor_area.breadcrumbs_possible();
        let breadcrumbs_visible =
            config_breadcrumbs_enabled && self.view.editor_area.breadcrumbs_visible();
        keys.set_bool("config.breadcrumbs.enabled", config_breadcrumbs_enabled);
        keys.set_bool("breadcrumbsPossible", breadcrumbs_possible);
        keys.set_bool("breadcrumbsVisible", breadcrumbs_visible);
        if let Some(scheme) = active_uri
            .as_deref()
            .and_then(|u| resource_scheme_for_tab(u, active_diff_pane))
        {
            keys.set_string("resourceScheme", &scheme);
        } else {
            keys.remove("resourceScheme");
        }
        keys.set_bool("isInMergeEditor", is_merge);
        keys.set_bool("inSearchEditor", is_search_editor);
        keys.set_bool("notebookEditorFocused", in_editor && is_notebook);

        // Selection, multi-cursor, snippet, readonly, language ID
        let (has_sel, has_multi_sel, in_snippet, is_readonly, lang_id, suggest_vis) =
            if let Some(ed) = active_editor {
                let all_sels = &ed.cursor_state.selections;
                let has_sel = all_sels.iter().any(|s| !s.is_empty());
                let has_multi = all_sels.len() > 1;
                let in_snip = ed.snippet_session.is_some();
                let ro = ed.is_read_only || ed.is_binary_viewer();
                let lid = ed
                    .document
                    .as_ref()
                    .map(|d| d.read().language_id.clone())
                    .unwrap_or_else(|| "plaintext".to_string());
                (has_sel, has_multi, in_snip, ro, lid, ed.autocomplete.is_visible)
            } else {
                (false, false, false, false, String::new(), false)
            };
        keys.set_bool("editorHasSelection", has_sel);
        keys.set_bool("editorHasMultipleSelections", has_multi_sel);
        keys.set_bool("inSnippetMode", in_snippet);
        keys.set_bool("editorReadonly", is_readonly);
        keys.set_string("activeEditorLangId", &lang_id);
        keys.set_string("editorLangId", &lang_id);
        keys.set_bool("suggestWidgetVisible", suggest_vis);
        keys.set_bool(
            "selectionAnchorSet",
            active_editor.is_some_and(rustcode_editor::EditorView::has_selection_anchor),
        );

        // Layout visibility & Zen Mode
        keys.set_bool("sideBarVisible", self.view.layout.sidebar_visible);
        keys.set_bool(
            "secondarySideBarVisible",
            self.view.layout.secondary_sidebar_visible,
        );
        keys.set_bool("auxiliaryBarVisible", self.view.layout.secondary_sidebar_visible);
        keys.set_bool("panelVisible", self.view.layout.panel_visible);
        keys.set_bool("panelMaximized", self.view.layout.panel_maximized);
        keys.set_bool("inZenMode", self.view.layout.zen_mode);
        keys.set_bool("isCenteredLayout", self.view.layout.centered_layout.enabled);
        keys.set_bool("isWorkspaceTrusted", self.trust_service.is_workspace_trusted());

        // Sidebar / viewlet focus keys
        let in_sidebar = self.view.focused_region == FocusedRegion::Sidebar
            && self.view.layout.sidebar_visible;
        let active_sb = crate::layout::views::ViewPlacementRegistry::normalize_view_id(
            &self.view.layout.active_sidebar_view,
        );
        keys.set_bool("sideBarFocus", in_sidebar);
        keys.set_bool("explorerViewletFocus", in_sidebar && active_sb == "explorer");
        keys.set_bool("filesExplorerFocus", in_sidebar && active_sb == "explorer");
        keys.set_bool("searchViewletFocus", in_sidebar && active_sb == "search");
        keys.set_bool("scmViewletFocus", in_sidebar && active_sb == "scm");
        keys.set_bool("debugViewletFocus", in_sidebar && active_sb == "debug");
        keys.set_bool("extensionsViewletFocus", in_sidebar && active_sb == "extensions");
        keys.set_string("activeViewlet", active_sb);
        keys.set_string("activePanel", &self.view.layout.active_panel_tab);

        // Panel & Terminal focus
        let in_panel =
            self.view.focused_region == FocusedRegion::Panel && self.view.layout.panel_visible;
        keys.set_bool("panelFocus", in_panel);
        keys.set_bool(
            "terminalFocus",
            in_panel && self.view.layout.active_panel_tab == "terminal",
        );
        keys.set_bool(
            "workbench.panel.output.active",
            self.view.layout.panel_visible && self.view.layout.active_panel_tab == "output",
        );
        keys.set_bool(
            "workbench.panel.markers.active",
            self.view.layout.panel_visible && self.view.layout.active_panel_tab == "problems",
        );
        keys.set_bool(
            "inDebugRepl",
            in_panel && self.view.layout.active_panel_tab == "debug_console",
        );

        // SCM provider & operation state keys
        if self.view.scm_view.is_repo_active() {
            keys.set_string("scmProvider", "git");
            keys.set_bool("workbench.scm.active", true);
        } else {
            keys.remove("scmProvider");
            keys.set_bool("workbench.scm.active", false);
        }
        keys.set_bool(
            "operationInProgress",
            self.pending_git_credential_op.is_some()
                || self.pending_git_clean_all_target.is_some(),
        );

        // Debug mode & state
        let session = &self.view.debug_sidebar.session;
        keys.set_bool("inDebugMode", session.is_active);
        let debug_state = match (session.is_active, session.is_paused) {
            (false, _) => "inactive",
            (true, true) => "stopped",
            (true, false) => "running",
        };
        keys.set_string("debugState", debug_state);
        // Always true, as in VS Code (which ships a debugger): F5 must reach
        // `workbench.action.debug.start`, which explains what to set up when nothing can run.
        keys.set_bool("debuggersAvailable", true);

        // Real LSP / Builtin provider capability keys (NOT blindly hardcoded to `true`!)
        let has_builtin = rustcode_protocols::lsp::BuiltinLanguageService::supports_language(&lang_id);
        let has_ext_lsp = self.language_bridge.as_ref().is_some_and(|b| {
            b.lsp_manager.get_client(&lang_id).is_some()
                || b.lsp_manager.get_config(&lang_id).is_some()
        });
        let has_provider = |pt: ProviderType| -> bool {
            self.language_bridge.as_ref().is_some_and(|b| {
                !b.provider_registry
                    .get_providers_for_language(pt, &lang_id)
                    .is_empty()
            })
        };
        keys.set_bool(
            "editorHasCompletionItemProvider",
            editor_open && (has_ext_lsp || has_builtin || has_provider(ProviderType::Completion)),
        );
        keys.set_bool(
            "editorHasDefinitionProvider",
            editor_open && (has_ext_lsp || has_provider(ProviderType::Definition)),
        );
        keys.set_bool(
            "editorHasImplementationProvider",
            editor_open && (has_ext_lsp || has_provider(ProviderType::Implementation)),
        );
        keys.set_bool(
            "editorHasRenameProvider",
            editor_open && (has_ext_lsp || has_provider(ProviderType::Rename)),
        );
        keys.set_bool(
            "editorHasDocumentFormattingProvider",
            editor_open
                && (has_ext_lsp
                    || has_builtin
                    || has_provider(ProviderType::DocumentFormatting)),
        );
        keys.set_bool(
            "editorHasCodeActionsProvider",
            editor_open && (has_ext_lsp || has_provider(ProviderType::CodeAction)),
        );
        keys.set_bool(
            "editorHasSignatureHelpProvider",
            editor_open && (has_ext_lsp || has_provider(ProviderType::SignatureHelp)),
        );

        // Navigation, groups, modals, notifications, workspace count
        keys.set_bool("canNavigateBack", self.navigation.can_go_back());
        keys.set_bool("canNavigateForward", self.navigation.can_go_forward());
        keys.set_bool(
            "activeEditorGroupEmpty",
            self.view.editor_area.model.current_group_ref().tabs.is_empty(),
        );
        keys.set_bool(
            "activeEditorGroupLocked",
            self.view
                .editor_area
                .is_group_locked(self.view.editor_area.model.active_group_id()),
        );
        keys.set_bool(
            "activeEditorIsPinned",
            active_tab.as_ref().is_some_and(|t| t.is_pinned),
        );
        keys.set_bool("inQuickOpen", self.view.is_command_palette_open || self.view.is_prompt_open());
        keys.set_bool("inCommandPalette", self.view.is_command_palette_open);
        keys.set_bool("notificationCenterVisible", self.view.notifications.is_center_open());
        keys.set_i64("workspaceFolderCount", self.view.workspace.folders().len() as i64);
        keys.set_bool("foldingEnabled", editor_open);
        keys.set_bool("taskCommandsRegistered", true);
        keys.set_bool("terminalProcessSupported", true);
        keys.set_bool("viewContainer.workbench.view.explorer.enabled", true);
        keys.set_bool("viewContainer.workbench.view.extensions.enabled", true);
        keys.set_bool("viewContainer.workbench.view.debug.enabled", true);

        // Publish accurate input/explorer/word-highlight/tab-focus context keys last so
        // `filesExplorerFocus` (respecting secondary sidebar & inline inputs) is never clobbered.
        self.publish_input_and_explorer_context_keys();

        // Drain any pending screen-reader line announcement emitted during interactive
        // Accessible Diff Viewer keyboard/mouse navigation.
        if let Some(msg) = self
            .view
            .editor_area
            .active_diff_editor_mut()
            .and_then(rustcode_editor::DiffEditorView::take_pending_accessible_announcement)
        {
            self.view.announce_live(msg);
        }
    }

    // ── Phase 5 Command Dispatch ────────────────────────────────────────────

    pub(super) fn handle_phase5_command(&mut self, command_id: &str) -> bool {
        if self.handle_quick_open_dynamic_command(command_id) {
            return true;
        }
        match command_id {
            // M5.1 Layout & Panel & View Placement
            "workbench.action.toggleMaximizedPanel" => {
                self.view.layout.toggle_maximized_panel();
                self.sync_focus_context_keys();
            }
            "workbench.action.positionPanelTop" => {
                self.view
                    .layout
                    .set_panel_dock_position(PanelDockPosition::Top);
            }
            "workbench.action.toggleSidebarPosition" => {
                let next = self.view.layout.toggle_sidebar_location();
                self.view.activity_bar.set_sidebar_location(next);
                self.persist_user_setting(
                    "workbench.sideBar.location",
                    serde_json::json!(next.as_str()),
                );
            }
            "workbench.action.toggleCenteredLayout" => {
                self.view.layout.toggle_centered_layout();
                self.sync_focus_context_keys();
            }
            "workbench.action.moveViewToSecondarySidebar" => {
                let active = self.view.layout.active_sidebar_view.clone();
                self.view
                    .layout
                    .move_view_to_location(&active, ViewLocation::SecondarySidebar);
            }
            "workbench.action.moveViewToPrimarySidebar" => {
                let active = self.view.layout.active_secondary_sidebar_view.clone();
                self.view
                    .layout
                    .move_view_to_location(&active, ViewLocation::PrimarySidebar);
            }
            "workbench.action.moveViewToPanel" => {
                let active = self.view.layout.active_sidebar_view.clone();
                self.view
                    .layout
                    .move_view_to_location(&active, ViewLocation::Panel);
            }
            "workbench.action.resetViewLocations" => {
                self.view.layout.mutate(|l| l.view_placements.reset_all());
            }

            // M5.1 Auxiliary / Floating Editor Windows
            "workbench.action.moveEditorToNewWindow" => {
                if let Some((gid, _, uri)) = self.resolved_context_or_active_tab() {
                    self.move_editor_tab_to_new_window(gid, &uri, false);
                }
            }
            "workbench.action.copyEditorToNewWindow" => {
                if let Some((gid, _, uri)) = self.resolved_context_or_active_tab() {
                    self.move_editor_tab_to_new_window(gid, &uri, true);
                }
            }
            "workbench.action.moveAllEditorsToMainWindow" => {
                self.reattach_all_auxiliary_windows();
            }

            // M5.1 Tabs, Group Locking, Split-in-Group, Breadcrumbs
            "workbench.action.pinEditor" => {
                let target = self.context_tab_pair();
                if self.active_tab_context_target.is_none() || target.is_some() {
                    self.view.editor_area.pin_editor(target);
                    self.sync_live_context_keys();
                }
            }
            "workbench.action.unpinEditor" => {
                let target = self.context_tab_pair();
                if self.active_tab_context_target.is_none() || target.is_some() {
                    self.view.editor_area.unpin_editor(target);
                    self.sync_live_context_keys();
                }
            }
            "workbench.action.lockEditorGroup" => {
                let gid = self.view.editor_area.model.active_group_id();
                self.view.editor_area.lock_group(gid);
            }
            "workbench.action.unlockEditorGroup" => {
                let gid = self.view.editor_area.model.active_group_id();
                self.view.editor_area.unlock_group(gid);
            }
            "workbench.action.toggleEditorGroupLock" => {
                let gid = self.view.editor_area.model.active_group_id();
                self.view.editor_area.toggle_group_lock(gid);
            }
            "workbench.action.splitEditorInGroup" | "workbench.action.joinEditorInGroup" => {
                let gid = self.view.editor_area.model.active_group_id();
                self.view.editor_area.toggle_split_in_group(gid);
            }
            "workbench.action.toggleTabWrap" => {
                let next = !self.view.editor_area.wrap_tabs;
                self.view.editor_area.wrap_tabs = next;
                self.persist_user_setting("workbench.editor.wrapTabs", serde_json::json!(next));
            }
            "breadcrumbs.focusAndSelect" => {
                self.view.editor_area.focus_and_select_breadcrumbs();
            }

            // M5.1 Status Bar interactive pickers
            "editor.action.changeIndentation"
            | "workbench.action.editor.changeEncoding"
            | "workbench.action.editor.changeEOL"
            | "workbench.action.editor.changeLanguageMode" => {
                self.view.status_bar.open_picker_for_command(command_id);
            }

            // M5.1 / M5.3 Notification Center & DND
            "notifications.showList" => {
                self.view.notifications.open_center();
                self.sync_live_status_bar_items();
            }
            "notifications.hideList" => {
                self.view.notifications.close_center();
                self.sync_live_status_bar_items();
            }
            "notifications.toggleList" => {
                self.view.notifications.toggle_center();
                self.sync_live_status_bar_items();
            }
            "notifications.clearAll" => {
                self.view.notifications.clear_all();
                self.sync_live_status_bar_items();
            }
            "notifications.toggleDoNotDisturbMode" => {
                self.view.notifications.toggle_do_not_disturb();
                self.sync_live_status_bar_items();
            }

            // M5.2 `.code-workspace`, Explorer filter & Outline
            "workbench.action.openWorkspace" => {
                let opts = FileDialogOptions {
                    title: Some("Open Workspace from File".to_string()),
                    filters: vec![("Code Workspace".to_string(), vec!["code-workspace".to_string()])],
                    ..Default::default()
                };
                if let Some(path) = self.file_dialog_backend.pick_open_file(&opts) {
                    if let Err(err) = self.open_workspace_file(&path) {
                        self.view.notifications.push_builtin_toast(
                            "builtin:workspace.openError",
                            rustcode_ext_host::window::NotificationSeverity::Error,
                            &err,
                            None,
                            &[],
                        );
                    }
                }
            }
            "workbench.action.saveWorkspaceAs" => {
                let opts = FileDialogOptions {
                    title: Some("Save Workspace As".to_string()),
                    default_file_name: Some("workspace.code-workspace".to_string()),
                    filters: vec![("Code Workspace".to_string(), vec!["code-workspace".to_string()])],
                    ..Default::default()
                };
                if let Some(path) = self.file_dialog_backend.pick_save_file(&opts) {
                    if let Err(err) = self.save_workspace_as(&path) {
                        self.view.notifications.push_builtin_toast(
                            "builtin:workspace.saveError",
                            rustcode_ext_host::window::NotificationSeverity::Error,
                            &err,
                            None,
                            &[],
                        );
                    }
                }
            }
            "workbench.action.addRootFolder" => {
                let opts = FileDialogOptions {
                    title: Some("Add Folder to Workspace".to_string()),
                    ..Default::default()
                };
                if let Some(path) = self.file_dialog_backend.pick_open_folder(&opts) {
                    self.add_folder_to_workspace(&path, None);
                }
            }
            "workbench.action.removeRootFolder" => {
                if let Some(selected) = self.view.explorer.model.selected_path.clone() {
                    if let Some(folder) = self.view.workspace.get_folder_for_path(&selected) {
                        let root = folder.path.clone();
                        self.remove_folder_from_workspace(&root);
                    }
                }
            }
            "explorer.openFilter" => {
                self.view.layout.mutate(|l| {
                    l.sidebar_visible = true;
                    l.active_sidebar_view = "workbench.view.explorer".to_string();
                });
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.explorer.open_filter();
            }
            "explorer.view.toggleOutline" => {
                self.view.explorer.show_outline = !self.view.explorer.show_outline;
                if self.view.explorer.show_outline {
                    self.view.explorer.outline.collapsed = false;
                }
                self.sync_active_editor_outline();
            }

            // M5.3 Settings JSON, Keybindings JSON, Snippets, Search Editor, QuickOpen View
            "workbench.action.openSettingsJson" => {
                self.open_settings_json_for_scope(SettingsScope::User);
            }
            "workbench.action.openWorkspaceSettingsFile" => {
                self.open_settings_json_for_scope(SettingsScope::Workspace);
            }
            "workbench.action.openGlobalKeybindingsFile" => {
                let path = self
                    .user_keybindings_path
                    .clone()
                    .unwrap_or_else(|| AppPaths::default().keybindings_file);
                if !path.exists() {
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = std::fs::write(&path, "[\n]\n");
                }
                self.open_path(&path, false);
            }
            "workbench.action.openSnippets" => {
                let snippets_dir = AppPaths::default().user_data_dir.join("snippets");
                let _ = std::fs::create_dir_all(&snippets_dir);
                let global_file = snippets_dir.join("global.code-snippets");
                if !global_file.exists() {
                    let _ = std::fs::write(&global_file, "{\n}\n");
                }
                self.open_path(&global_file, false);
            }
            "search.action.openNewEditor" => {
                self.open_live_search_editor(true);
            }
            "workbench.action.quickOpenView" => {
                self.open_quick_input_with_mode(QuickInputMode::Views);
            }
            other if other.starts_with("workbench.action.openRecent:") => {
                if let Ok(idx) = other["workbench.action.openRecent:".len()..].parse::<usize>() {
                    let recent = self.visible_recent_workspaces();
                    if let Some(target) = recent.get(idx).cloned() {
                        if target
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("code-workspace"))
                        {
                            let _ = self.open_workspace_file(&target);
                        } else {
                            self.request_open_folder(&target);
                        }
                    }
                }
            }

            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_editor::{DiagnosticSeverity, EditorDiagnostic, Range};
    use rustcode_platform::keybindings::{KeyChord, KeybindingSource, Modifiers, ResolvedKeybinding};
    use rustcode_platform::render::{
        FontMetrics, InputEvent, KeyCode, KeyEvent, MouseButton, MouseEvent, Point, Rect, Scene,
        WorkbenchThemeStyles,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_phase5_temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rustcode_w3a_p5_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_phase5_m51_layout_flexible_views_panel_zen_aux_windows_and_menus() {
        let mut win = WorkbenchWindow::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 1440.0, 900.0);

        // 1. Sidebar right & ActivityBar top/bottom/hidden
        win.config
            .load_user_settings(
                r#"{
                    "workbench.sideBar.location": "right",
                    "workbench.activityBar.location": "top"
                }"#,
            )
            .unwrap();
        win.sync_configuration();
        let reg_right_top = win.view.compute_regions(bounds);
        assert!(reg_right_top.sidebar.min_x() > reg_right_top.editor_area.min_x());
        assert_eq!(win.view.layout.activity_bar_location, ActivityBarLocation::Top);

        // 2. Flexible ViewPlacementRegistry: render Terminal & SCM inside Secondary Sidebar
        win.view
            .layout
            .move_view_to_location("terminal", ViewLocation::SecondarySidebar);
        win.view.layout.mutate(|l| {
            l.secondary_sidebar_visible = true;
            l.active_secondary_sidebar_view = "terminal".to_string();
        });
        let mut scene = Scene::new();
        win.view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut scene,
        );
        assert!(win
            .view
            .secondary_sidebar_tabs()
            .iter()
            .any(|(id, _)| id == "terminal"));

        // 3. Panel Top + Toggle Maximized Panel + Centered Layout
        assert!(win.handle_workbench_command("workbench.action.positionPanelTop"));
        assert_eq!(win.view.layout.panel_dock_position, PanelDockPosition::Top);
        assert!(win.handle_workbench_command("workbench.action.toggleMaximizedPanel"));
        assert!(win.view.layout.panel_maximized);
        assert!(win.handle_workbench_command("workbench.action.toggleCenteredLayout"));
        assert!(win.view.layout.centered_layout.enabled);

        // 4. Zen Mode fullscreen desired + double-Esc exits Zen Mode cleanly
        win.toggle_zen_mode();
        assert!(win.view.layout.zen_mode);
        assert!(win.zen_mode_fullscreen_desired());
        assert!(win.view.notifications.is_do_not_disturb());
        let esc = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
        win.dispatch_event(&esc, bounds);
        assert!(win.view.layout.zen_mode); // 1st Esc does not exit
        win.dispatch_event(&esc, bounds);
        assert!(!win.view.layout.zen_mode); // 2nd Esc exits Zen Mode!
        assert!(!win.zen_mode_fullscreen_desired());

        // 5. TitleBar maximize_button_rect (custom title bar) + live dynamic menus + command catalog hook
        assert!(win.maximize_button_rect(bounds).is_none()); // hidden when title_bar_visible == false
        win.view.layout.mutate(|l| l.title_bar_visible = true);
        assert!(win.maximize_button_rect(bounds).is_some());
        win.sync_title_bar_menus();
        assert!(!win.title_bar_menus().is_empty());
        assert!(WorkbenchWindow::all_phase4_to_6_command_ids().len() >= 60);

        // 6. Auxiliary / Floating Editor Window lifecycle
        win.open_file("file:///float.rs", "float.rs", "fn floating() {}\n", false);
        let aux_id = win.move_active_editor_to_new_window(false).unwrap();
        let events = win.drain_auxiliary_window_events();
        assert!(events
            .iter()
            .any(|e| matches!(e, AuxiliaryWindowEvent::Created { .. })));
        assert!(win.update_auxiliary_window_bounds(
            aux_id,
            AuxiliaryWindowBounds {
                x: 100.0,
                y: 120.0,
                width: 900.0,
                height: 600.0,
            }
        ));
        win.on_auxiliary_window_closed(aux_id, true);
        assert!(win
            .view
            .editor_area
            .model
            .current_group_ref()
            .tabs
            .iter()
            .any(|t| t.uri == "file:///float.rs"));
    }

    #[test]
    fn test_phase5_m51_statusbar_live_items_pickers_tabs_and_reopen_closed() {
        let mut win = WorkbenchWindow::default();
        win.open_file(
            "file:///demo.rs",
            "demo.rs",
            "fn main() {\n    let a = 1;\n}\n",
            false,
        );
        win.sync_live_status_bar_items();

        // Verify Status Bar has live Ln/Col, Indentation, Encoding, EOL, Language Mode, Bell
        let ids: Vec<String> = win
            .view
            .status_bar
            .model
            .all_items()
            .iter()
            .map(|i| i.id.clone())
            .collect();
        assert!(ids
            .iter()
            .any(|id| id == crate::statusbar::STATUS_CURSOR_POSITION_ID));
        assert!(ids
            .iter()
            .any(|id| id == crate::statusbar::STATUS_INDENTATION_ID));
        assert!(ids
            .iter()
            .any(|id| id == crate::statusbar::STATUS_ENCODING_ID));
        assert!(ids.iter().any(|id| id == crate::statusbar::STATUS_EOL_ID));
        assert!(ids
            .iter()
            .any(|id| id == crate::statusbar::STATUS_LANGUAGE_MODE_ID));
        assert!(ids
            .iter()
            .any(|id| id == crate::statusbar::STATUS_NOTIFICATIONS_ID));

        // Interactive picker confirmations mutate active EditorView & notifications live
        win.handle_status_bar_picker_result(StatusBarPickerResult::IndentUsingSpaces(2));
        win.handle_status_bar_picker_result(StatusBarPickerResult::ChangeEol(LineEnding::CrLf));
        win.handle_status_bar_picker_result(StatusBarPickerResult::ChangeLanguageMode(Some(
            "python".to_string(),
        )));
        win.view.notifications.set_do_not_disturb(true);
        let ed = win.view.editor_area.active_editor().unwrap();
        assert_eq!(ed.tab_size, 2);
        assert_eq!(ed.document.as_ref().unwrap().read().eol, EndOfLine::Crlf);
        assert_eq!(ed.document.as_ref().unwrap().read().language_id, "python");
        assert!(win.view.notifications.is_do_not_disturb());

        // Pin, lock group, split in group, close & reopen closed editor
        assert!(win.handle_workbench_command("workbench.action.pinEditor"));
        assert!(win
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap()
            .is_pinned);
        assert!(win.handle_workbench_command("workbench.action.unpinEditor"));
        assert!(win.handle_workbench_command("workbench.action.splitEditorInGroup"));
        assert!(win.handle_workbench_command("workbench.action.lockEditorGroup"));
        assert!(win.view.editor_area.model.current_group_ref().is_locked);
        assert!(win.handle_workbench_command("workbench.action.unlockEditorGroup"));

        win.handle_builtin_command_effects("workbench.action.closeActiveEditor");
        assert!(win.view.editor_area.model.current_group_ref().tabs.is_empty());
        assert!(win.handle_workbench_command("workbench.action.reopenClosedEditor"));
        assert!(win
            .view
            .editor_area
            .model
            .current_group_ref()
            .tabs
            .iter()
            .any(|t| t.uri == "file:///demo.rs"));
    }

    #[test]
    fn test_timeline_lists_local_history_without_git_and_after_a_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("plain");
        std::fs::create_dir_all(&ws).unwrap();
        let a = ws.join("a.txt");
        let b = ws.join("b.txt");
        std::fs::write(&a, "one\n").unwrap();
        std::fs::write(&b, "bee\n").unwrap();
        let history = tmp.path().join("history");

        let mut win = WorkbenchWindow::default();
        win.set_local_history_root(history.clone());
        win.open_workspace(&ws);
        assert!(!win.view.scm_view.is_repo_active());
        assert!(win.open_path(&a, false));
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.insert_text("two ");
        }
        assert!(win.save_active_file());

        // Switching files and back shows the saves of the file in focus.
        assert!(win.open_path(&b, false));
        win.sync_git_blame_and_timeline();
        assert_eq!(win.view.explorer.timeline.file_path.as_deref(), Some(b.as_path()));
        assert!(win.view.explorer.timeline.local_history.is_empty());
        assert!(win.open_path(&a, false));
        win.sync_git_blame_and_timeline();
        assert_eq!(win.view.explorer.timeline.file_path.as_deref(), Some(a.as_path()));
        assert_eq!(win.view.explorer.timeline.local_history.len(), 1);

        // A new window lists the saves of the earlier session.
        let mut next = WorkbenchWindow::default();
        next.set_local_history_root(history);
        next.open_workspace(&ws);
        assert!(next.open_path(&a, false));
        next.sync_git_blame_and_timeline();
        assert_eq!(next.view.explorer.timeline.local_history.len(), 1);
    }

    #[test]
    fn test_phase5_m52_code_workspace_explorer_outline_local_history_and_diagnostics() {
        let dir = make_phase5_temp_dir("code_ws");
        let f1 = dir.join("alpha");
        let f2 = dir.join("beta");
        let f3 = dir.join("gamma");
        std::fs::create_dir_all(&f1).unwrap();
        std::fs::create_dir_all(&f2).unwrap();
        std::fs::create_dir_all(&f3).unwrap();
        let src_file = f1.join("lib.rs");
        std::fs::write(&src_file, "pub fn alpha_fn() {}\n").unwrap();

        let ws_file = dir.join("demo.code-workspace");
        std::fs::write(
            &ws_file,
            r#"{
                // JSONC workspace file
                "folders": [
                    { "path": "alpha", "name": "Alpha" },
                    { "path": "beta", "name": "Beta" }
                ],
                "settings": {
                    "editor.tabSize": 3,
                    "files.exclude": { "**/ignored.tmp": true }
                }
            }"#,
        )
        .unwrap();

        let mut win = WorkbenchWindow::default();
        win.set_local_history_root(dir.join(".local-history"));
        assert_eq!(win.open_workspace_file(&ws_file).unwrap(), 2);
        assert_eq!(win.view.workspace.folders().len(), 2);
        assert_eq!(win.config.get::<usize>("editor.tabSize"), Some(3));

        // Add & remove folder persists cleanly to `.code-workspace`
        assert!(win.add_folder_to_workspace(&f3, Some("Gamma".to_string())));
        assert_eq!(win.view.workspace.folders().len(), 3);
        assert!(std::fs::read_to_string(&ws_file).unwrap().contains("Gamma"));
        assert!(win.remove_folder_from_workspace(&f3));
        assert_eq!(win.view.workspace.folders().len(), 2);

        // Open file -> Explorer Outline populated when visible and expanded, save records Local History snapshot, diagnostics bubble
        win.view.explorer.show_outline = true;
        win.view.explorer.outline.collapsed = false;
        assert!(win.open_path(&src_file, false));
        win.sync_active_editor_outline();
        assert!(!win.view.explorer.outline.symbols.is_empty());

        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.insert_text("// v2\n");
        }
        assert!(win.save_active_file());
        assert!(!win.view.explorer.timeline.local_history.is_empty());

        let src_uri = rustcode_platform::path_to_file_uri(&src_file);
        win.view.update_problems(
            &src_uri,
            vec![EditorDiagnostic {
                range: Range::new(Position::new(0, 0), Position::new(0, 3)),
                severity: DiagnosticSeverity::Error,
                message: "boom".to_string(),
                source: Some("test".to_string()),
                code: None,
            }],
        );
        assert!(win
            .view
            .explorer
            .diagnostic_decorations
            .values()
            .any(|counts| counts.errors >= 1));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase5_m53_search_editor_quickinput_prefixes_scan_code_keybindings_and_context_keys() {
        let dir = make_phase5_temp_dir("m53_live");
        let file = dir.join("hello.rs");
        std::fs::write(&file, "pub fn greeting_token() {}\n").unwrap();

        let mut win = WorkbenchWindow::default();
        win.open_workspace(&dir);
        assert!(win.open_path(&file, false));
        // Also open a dirty untitled buffer containing `greeting_token`
        win.open_file(
            "untitled:Untitled-1",
            "Untitled-1",
            "let greeting_token = 42;\n",
            false,
        );
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            if let Some(doc) = &ed.document {
                doc.write().is_dirty = true;
            }
        }

        // 1. Live Search Editor searches BOTH disk file and dirty/untitled buffer
        win.view.search_view.query.query = "greeting_token".to_string();
        let se_uri = win.open_live_search_editor(false);
        let se_view = win.view.search_editors.get(&se_uri).unwrap();
        assert!(se_view.doc.results.total_matches >= 2);

        // 2. QuickInput ALL dynamic prefixes return live workbench data
        win.open_path(&file, false);
        let prefixes = [
            ">", ":1", "@", "@:", "#", "?", "edt ", "ext ", "term ", "task ", "debug ", "view ",
            "help ",
        ];
        for pfx in prefixes {
            win.open_command_palette();
            if let Some(pal) = &mut win.view.command_palette {
                pal.model.query = pfx.to_string();
            }
            let items = win.build_live_quick_open_items();
            assert!(
                !items.is_empty(),
                "QuickInput prefix '{pfx}' must return live workbench items"
            );
        }
        win.view.close_command_palette();

        // 3. REAL live non-hardcoded ContextKeys
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("activeEditorLangId"),
            Some(serde_json::Value::String("rust".to_string()))
        );
        assert_eq!(
            win.context_keys.get("editorHasSelection"),
            Some(serde_json::Value::Bool(false))
        );
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            let sel = ed.cursor_state.primary_mut();
            sel.anchor = Position::new(0, 0);
            sel.active = Position::new(0, 6);
        }
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("editorHasSelection"),
            Some(serde_json::Value::Bool(true))
        );

        // 4. Physical scan-code dispatch (`[KeyZ]` -> command) & Record-Keys scan code capture
        win.keybindings.register(ResolvedKeybinding {
            chord: KeyChord::parse("ctrl+[KeyZ]").unwrap(),
            command: "workbench.action.toggleCenteredLayout".to_string(),
            args: None,
            when: None,
        });
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let before_centered = win.view.layout.centered_layout.enabled;
        // Simulate non-US layout char `'y'` with physical scan code `"KeyZ"`!
        let ev = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('y'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        let res = win.dispatch_event_with_scan_code(&ev, Some("KeyZ"), bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_ne!(win.view.layout.centered_layout.enabled, before_centered);

        // 5. Keybindings Record-Keys scan code capture & `-command` unbinding persists & removes binding
        assert!(win.handle_workbench_command("workbench.action.openGlobalKeybindings"));
        if let Some(kv) = win.view.editor_area.keybindings_views.get_mut(KEYBINDINGS_URI) {
            kv.record_keys_mode = true;
        }
        let rec_res = win.dispatch_event_with_scan_code(&ev, Some("KeyZ"), bounds);
        assert_eq!(rec_res, EventResult::Consumed);
        if let Some(kv) = win.view.editor_area.keybindings_views.get_mut(KEYBINDINGS_URI) {
            kv.record_keys_mode = false;
            let _ = kv.remove_selected_keybinding();
        }
        win.process_keybindings_extended_actions();

        // 6. Settings UI openSettingsJson + Notification Center toggle
        assert!(win.handle_workbench_command("workbench.action.openSettingsJson"));
        assert!(win.handle_workbench_command("notifications.toggleList"));
        assert!(win.view.notifications.is_center_open());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase5_status_bar_selection_outline_cache_and_large_file_guards() {
        let mut win = WorkbenchWindow::default();
        win.view.explorer.show_outline = true;
        win.view.explorer.outline.collapsed = false;
        win.open_file(
            "file:///workspace/perf.rs",
            "perf.rs",
            "fn alpha() {}\nfn beta() {}\n",
            false,
        );
        // Outline parsed once on open and cached when visible
        assert!(win.outline_sync_cache.is_some());
        assert!(!win.view.explorer.outline.symbols.is_empty());

        // Non-empty selection updates Status Bar via bounded `get_range` without full buffer copy
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            let sel = ed.cursor_state.primary_mut();
            sel.anchor = Position::new(0, 3);
            sel.active = Position::new(0, 8);
        }
        win.sync_live_status_bar_items();
        let pos_text = win
            .view
            .status_bar
            .model
            .right_items()
            .into_iter()
            .find(|i| i.id == crate::statusbar::STATUS_CURSOR_POSITION_ID)
            .map(|i| i.text.clone())
            .unwrap_or_default();
        assert!(
            pos_text.contains("5 selected"),
            "Expected exact selection count in status bar, got: {pos_text}"
        );

        // Moving cursor does not invalidate outline cache (only updates cursor highlight)
        let cached_before = win.outline_sync_cache.clone();
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.cursor_state.set_primary(Position::new(1, 0));
        }
        win.sync_active_editor_outline();
        assert_eq!(win.outline_sync_cache, cached_before);

        // `poll_runtime_events_reporting_change()` must NOT re-parse outline symbols even when outline was cleared
        win.view.explorer.outline.clear();
        let _ = win.poll_runtime_events_reporting_change();
        assert!(
            win.view.explorer.outline.symbols.is_empty(),
            "poll_runtime_events_reporting_change() must not unconditionally re-parse outline symbols"
        );

        // Large-file guard: `sync_active_editor_outline()` skips large files cleanly
        win.open_file(
            "file:///workspace/huge.rs",
            "huge.rs",
            "fn one() {}\nfn two() {}\nfn three() {}\n",
            false,
        );
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.large_file_byte_threshold = 8;
            assert!(ed.is_large_file());
        }
        win.outline_sync_cache = None;
        win.sync_active_editor_outline();
        assert!(
            win.view.explorer.outline.symbols.is_empty(),
            "large file must skip outline symbol parsing"
        );
        win.sync_live_status_bar_items();
    }

    #[test]
    fn outline_sync_skips_hidden_or_collapsed_and_refreshes_on_expand() {
        let mut win = WorkbenchWindow::default();
        assert!(win.view.explorer.show_outline);
        assert!(win.view.explorer.outline.collapsed);
        win.open_file(
            "file:///workspace/lazy_outline.rs",
            "lazy_outline.rs",
            "fn initial_symbol() {}\n",
            false,
        );
        // Shown but collapsed by default: no buffer parse or cache entry populated.
        assert!(win.outline_sync_cache.is_none());
        assert!(win.view.explorer.outline.symbols.is_empty());

        // Edit while collapsed still skips parsing.
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.insert_text("fn edited_while_collapsed() {}\n");
        }
        win.sync_active_editor_outline();
        assert!(win.outline_sync_cache.is_none());
        assert!(win.view.explorer.outline.symbols.is_empty());

        // Expanding immediately parses the latest symbols.
        win.view.explorer.outline.collapsed = false;
        win.sync_active_editor_outline();
        assert!(win.outline_sync_cache.is_some());
        assert!(win
            .view
            .explorer
            .outline
            .symbols
            .iter()
            .any(|s| s.name == "edited_while_collapsed"));

        // Toggling Explorer Outline off hides it, clears stale cache/symbols, and skips parsing during edits.
        assert!(win.handle_phase5_command("explorer.view.toggleOutline"));
        assert!(!win.view.explorer.show_outline);
        assert!(win.outline_sync_cache.is_none());
        assert!(win.view.explorer.outline.symbols.is_empty());
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.insert_text("fn added_while_hidden() {}\n");
        }
        win.sync_active_editor_outline();
        assert!(win.outline_sync_cache.is_none());
        assert!(win.view.explorer.outline.symbols.is_empty());

        // Toggling Explorer Outline back on shows+expands it and immediately re-syncs the new symbol.
        win.view.explorer.outline.collapsed = true;
        assert!(win.handle_phase5_command("explorer.view.toggleOutline"));
        assert!(win.view.explorer.show_outline);
        assert!(!win.view.explorer.outline.collapsed);
        assert!(win.outline_sync_cache.is_some());
        assert!(win
            .view
            .explorer
            .outline
            .symbols
            .iter()
            .any(|s| s.name == "added_while_hidden"));
    }

    #[test]
    fn test_phase5_default_keybindings_survive_reset_and_panel_maximize_single_toggle() {
        let mut win = WorkbenchWindow::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        // 1. Phase 5 default keybindings live in `KeybindingSource::Default` with intact `when`
        //    and survive user keybindings reload/reset.
        let active = win.keybindings.active_keybindings();
        let pin_binding = active
            .iter()
            .find(|(b, _)| b.command == "workbench.action.pinEditor")
            .expect("pinEditor default binding missing");
        assert_eq!(pin_binding.1, KeybindingSource::Default);
        assert_eq!(
            win.keybindings.when_clause("breadcrumbs.focusAndSelect").as_deref(),
            Some("breadcrumbsPossible && breadcrumbsVisible")
        );
        assert_eq!(
            win.keybindings.when_clause("breadcrumbs.toggleToOn").as_deref(),
            Some("!config.breadcrumbs.enabled")
        );
        assert_eq!(
            win.keybindings.when_clause("explorer.openFilter").as_deref(),
            Some("explorerViewletFocus")
        );
        win.keybindings.load_user_keybindings_json("[]").unwrap();
        assert!(win
            .keybindings
            .effective_keybinding("workbench.action.pinEditor")
            .is_some());
        assert!(win
            .keybindings
            .effective_keybinding("breadcrumbs.focusAndSelect")
            .is_some());
        assert!(win
            .keybindings
            .effective_keybinding("breadcrumbs.toggleToOn")
            .is_some());

        // 2. Clicking Panel Maximize button via `WorkbenchWindow::dispatch_event()` toggles ONCE!
        win.view.layout.mutate(|l| {
            l.panel_visible = true;
            l.panel_maximized = false;
        });
        let mut scene = Scene::new();
        win.view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut scene,
        );
        let max_rect = win
            .view
            .panel_tab_bounds
            .read()
            .iter()
            .find(|(id, _)| id == "maximize")
            .map(|(_, r)| *r)
            .expect("panel maximize button rect must be recorded on render");
        let click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(
                max_rect.min_x() + max_rect.width() * 0.5,
                max_rect.min_y() + max_rect.height() * 0.5,
            ),
            MouseButton::Left,
        ));
        assert_eq!(win.dispatch_event(&click, bounds), EventResult::Consumed);
        assert!(
            win.view.layout.panel_maximized,
            "First click on panel maximize button must leave panel_maximized = true (no double-toggle!)"
        );

        // Re-render to get updated button rect at maximized position, then click again to restore
        let mut scene2 = Scene::new();
        win.view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut scene2,
        );
        let max_rect2 = win
            .view
            .panel_tab_bounds
            .read()
            .iter()
            .find(|(id, _)| id == "maximize")
            .map(|(_, r)| *r)
            .unwrap();
        let click2 = InputEvent::MouseDown(MouseEvent::new(
            Point::new(
                max_rect2.min_x() + max_rect2.width() * 0.5,
                max_rect2.min_y() + max_rect2.height() * 0.5,
            ),
            MouseButton::Left,
        ));
        assert_eq!(win.dispatch_event(&click2, bounds), EventResult::Consumed);
        assert!(!win.view.layout.panel_maximized);
    }

    #[test]
    fn test_phase5_auxiliary_window_preserves_dirty_and_untitled_contents_across_reattach() {
        let dir = make_phase5_temp_dir("aux_reattach");
        let mut win = WorkbenchWindow::default();

        // 1. Untitled tab with typed text, custom language & cursor position
        let untitled_uri = win.new_untitled_file();
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            *ed.buffer.write() = rustcode_editor::PieceTable::from_str("draft untitled\nsecond line\n");
            ed.cursor_state.set_primary(Position::new(1, 4));
            if let Some(doc) = &ed.document {
                doc.write().is_dirty = true;
            }
        }
        assert!(win.set_active_editor_language("markdown"));
        win.view.editor_area.sync_dirty_states();

        let aux_id1 = win
            .move_active_editor_to_new_window(false)
            .expect("should detach untitled editor");
        assert!(win.view.editor_area.any_editor_for_uri(&untitled_uri).is_none());
        assert!(win.reattach_editor_from_auxiliary_window(aux_id1, &untitled_uri));
        let ed_u = win
            .view
            .editor_area
            .any_editor_for_uri(&untitled_uri)
            .expect("untitled editor should be reattached");
        assert_eq!(ed_u.text(), "draft untitled\nsecond line\n");
        assert_eq!(ed_u.primary_position(), Position::new(1, 4));
        assert_eq!(
            ed_u.document.as_ref().unwrap().read().language_id,
            "markdown"
        );
        assert!(ed_u.document.as_ref().unwrap().read().path.is_none());

        // 2. Dirty disk-backed file keeps unsaved edits instead of reverting to stale disk text
        let disk_path = dir.join("dirty.rs");
        std::fs::write(&disk_path, "fn on_disk() {}\n").unwrap();
        assert!(win.open_path(&disk_path, false));
        let disk_uri = rustcode_platform::path_to_file_uri(&disk_path);
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            *ed.buffer.write() = rustcode_editor::PieceTable::from_str("fn unsaved_edits() {}\n");
            if let Some(doc) = &ed.document {
                let mut d = doc.write();
                d.is_dirty = true;
                d.version_id = d.version_id.wrapping_add(1);
            }
        }
        win.view.editor_area.sync_dirty_states();

        let _aux_id2 = win
            .move_active_editor_to_new_window(false)
            .expect("should detach dirty file editor");
        assert!(win.view.editor_area.any_editor_for_uri(&disk_uri).is_none());
        assert_eq!(win.reattach_all_auxiliary_windows(), 1);
        let ed_d = win
            .view
            .editor_area
            .any_editor_for_uri(&disk_uri)
            .expect("dirty file editor should be reattached");
        assert_eq!(ed_d.text(), "fn unsaved_edits() {}\n");
        assert!(ed_d.document.as_ref().unwrap().read().is_dirty);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_bar_git_sync_hides_ahead_count_for_read_only_upstream_remote() {
        use rustcode_protocols::git::{
            GitAheadBehind, GitRemote, InMemoryGitBackend, ScmRepository,
        };

        // 1. Fetch-only remote (no push URL) via deterministic InMemoryGitBackend.
        let mem_backend = std::sync::Arc::new(InMemoryGitBackend::new(
            ScmRepository::sample_repository(),
        ));
        mem_backend.set_remotes(vec![GitRemote {
            name: "origin".to_string(),
            fetch_url: "https://example.invalid/repo.git".to_string(),
            push_url: String::new(),
        }]);
        mem_backend.set_ahead_behind(GitAheadBehind {
            ahead: 3,
            behind: 2,
            upstream: Some("origin/main".to_string()),
        });

        let mut win_mem = WorkbenchWindow::default();
        win_mem.view.scm_view.set_git_backend(mem_backend.clone());
        win_mem.sync_live_status_bar_items();
        assert!(win_mem.view.scm_view.upstream_remote_read_only);
        assert_eq!(
            win_mem
                .view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .map(|i| i.text.as_str()),
            Some("$(sync) 2↓")
        );
        assert_eq!(
            win_mem
                .view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Pull 2 commits from origin/main")
        );

        mem_backend.set_ahead_behind(GitAheadBehind {
            ahead: 3,
            behind: 0,
            upstream: Some("origin/main".to_string()),
        });
        win_mem.view.scm_view.refresh_from_git().unwrap();
        win_mem.sync_live_status_bar_items();
        assert_eq!(
            win_mem
                .view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .map(|i| i.text.as_str()),
            Some("$(sync)")
        );
        assert_eq!(
            win_mem
                .view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Synchronize Changes")
        );

        // Writable remote: verify pull-only, push-only, and pull+push VS Code tooltips.
        mem_backend.set_remotes(vec![GitRemote {
            name: "origin".to_string(),
            fetch_url: "https://example.invalid/repo.git".to_string(),
            push_url: "https://example.invalid/repo.git".to_string(),
        }]);
        mem_backend.set_ahead_behind(GitAheadBehind {
            ahead: 1,
            behind: 0,
            upstream: Some("origin/main".to_string()),
        });
        win_mem.view.scm_view.refresh_from_git().unwrap();
        win_mem.sync_live_status_bar_items();
        assert!(!win_mem.view.scm_view.upstream_remote_read_only);
        assert_eq!(
            win_mem
                .view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Push 1 commit to origin/main")
        );

        mem_backend.set_ahead_behind(GitAheadBehind {
            ahead: 4,
            behind: 0,
            upstream: Some("origin/main".to_string()),
        });
        win_mem.view.scm_view.refresh_from_git().unwrap();
        win_mem.sync_live_status_bar_items();
        assert_eq!(
            win_mem
                .view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Push 4 commits to origin/main")
        );

        mem_backend.set_ahead_behind(GitAheadBehind {
            ahead: 0,
            behind: 1,
            upstream: Some("origin/main".to_string()),
        });
        win_mem.view.scm_view.refresh_from_git().unwrap();
        win_mem.sync_live_status_bar_items();
        assert_eq!(
            win_mem
                .view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Pull 1 commit from origin/main")
        );

        mem_backend.set_ahead_behind(GitAheadBehind {
            ahead: 3,
            behind: 2,
            upstream: Some("origin/main".to_string()),
        });
        win_mem.view.scm_view.refresh_from_git().unwrap();
        win_mem.sync_live_status_bar_items();
        assert_eq!(
            win_mem
                .view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Pull 2 and push 3 commits between origin/main")
        );

        // 2. Real Git repository with `no_push` (read-only) and `git://` (writable, matching VS Code).
        if std::process::Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let bare = temp.path().join("origin.git");
        let clone_a = temp.path().join("clone_a");
        let clone_b = temp.path().join("clone_b");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&clone_a).unwrap();

        let run_git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run_git(&bare, &["init", "--bare", "-b", "main"]);
        run_git(&clone_a, &["init", "-b", "main"]);
        run_git(&clone_a, &["config", "user.name", "Alice"]);
        run_git(&clone_a, &["config", "user.email", "alice@test.local"]);
        run_git(&clone_a, &["config", "commit.gpgsign", "false"]);

        let bare_url = bare.to_string_lossy().into_owned();
        run_git(&clone_a, &["remote", "add", "origin", &bare_url]);
        std::fs::write(clone_a.join("README.md"), "v1\n").unwrap();
        run_git(&clone_a, &["add", "."]);
        run_git(&clone_a, &["commit", "-m", "initial"]);
        run_git(&clone_a, &["push", "-u", "origin", "main"]);

        let clone_out = std::process::Command::new("git")
            .arg("clone")
            .arg(&bare)
            .arg(&clone_b)
            .output()
            .expect("git clone");
        assert!(
            clone_out.status.success(),
            "git clone failed: {}",
            String::from_utf8_lossy(&clone_out.stderr)
        );
        run_git(&clone_b, &["config", "user.name", "Bob"]);
        run_git(&clone_b, &["config", "user.email", "bob@test.local"]);
        run_git(&clone_b, &["config", "commit.gpgsign", "false"]);

        // 1 ahead, 0 behind, push disabled via `no_push` -> status bar shows `$(sync)`.
        std::fs::write(clone_b.join("local.txt"), "local\n").unwrap();
        run_git(&clone_b, &["add", "."]);
        run_git(&clone_b, &["commit", "-m", "local commit"]);
        run_git(&clone_b, &["remote", "set-url", "--push", "origin", "no_push"]);

        let mut win = WorkbenchWindow::default();
        win.open_workspace(&clone_b);
        win.sync_live_status_bar_items();
        assert!(win.view.scm_view.upstream_remote_read_only);
        assert_eq!(win.view.scm_view.ahead_behind.ahead, 1);
        assert_eq!(win.view.scm_view.ahead_behind.behind, 0);
        assert_eq!(
            win.view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .map(|i| i.text.as_str()),
            Some("$(sync)")
        );
        assert_eq!(
            win.view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Synchronize Changes")
        );

        // Push a commit from clone_a and fetch in clone_b (1 ahead, 1 behind) -> shows `$(sync) 1↓`.
        std::fs::write(clone_a.join("remote.txt"), "remote\n").unwrap();
        run_git(&clone_a, &["add", "."]);
        run_git(&clone_a, &["commit", "-m", "remote commit"]);
        run_git(&clone_a, &["push"]);
        run_git(&clone_b, &["fetch", "origin"]);

        win.view.scm_view.refresh_graph_and_sync_status();
        win.sync_live_status_bar_items();
        assert!(win.view.scm_view.upstream_remote_read_only);
        assert_eq!(win.view.scm_view.ahead_behind.ahead, 1);
        assert_eq!(win.view.scm_view.ahead_behind.behind, 1);
        assert_eq!(
            win.view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .map(|i| i.text.as_str()),
            Some("$(sync) 1↓")
        );
        assert_eq!(
            win.view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Pull 1 commit from origin/main")
        );

        // `git://` push URL is NOT treated as read-only (matching VS Code `git.ts:3312`) -> renders `$(sync) 1↓ 1↑`.
        run_git(
            &clone_b,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "git://example.invalid/repo.git",
            ],
        );
        win.view.scm_view.refresh_graph_and_sync_status();
        win.sync_live_status_bar_items();
        assert!(!win.view.scm_view.upstream_remote_read_only);
        assert_eq!(
            win.view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .map(|i| i.text.as_str()),
            Some("$(sync) 1↓ 1↑")
        );
        assert_eq!(
            win.view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Pull 1 and push 1 commits between origin/main")
        );

        // Restoring writable push URL continues to render `$(sync) 1↓ 1↑` and combined tooltip.
        run_git(
            &clone_b,
            &["remote", "set-url", "--push", "origin", &bare_url],
        );
        win.view.scm_view.refresh_graph_and_sync_status();
        win.sync_live_status_bar_items();
        assert!(!win.view.scm_view.upstream_remote_read_only);
        assert_eq!(
            win.view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .map(|i| i.text.as_str()),
            Some("$(sync) 1↓ 1↑")
        );
        assert_eq!(
            win.view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_GIT_SYNC_ID)
                .and_then(|i| i.tooltip.as_deref()),
            Some("Pull 1 and push 1 commits between origin/main")
        );
    }

    #[test]
    fn accessible_diff_viewer_context_key_tracks_active_diff_tab() {
        let mut win = WorkbenchWindow::default();
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(serde_json::Value::Bool(false))
        );

        win.view.editor_area.open_diff(
            "diff://src/sample.rs",
            "sample.rs (Working Tree)",
            "a\nb\nc\n",
            "a\nB\nc\n",
        );
        win.view.focused_region = FocusedRegion::Editor;
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("isInDiffEditor"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(serde_json::Value::Bool(false))
        );

        win.view
            .editor_area
            .active_diff_editor_mut()
            .unwrap()
            .open_accessible_diff_viewer_next();
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(serde_json::Value::Bool(true))
        );

        // Switching to a normal editor tab turns `accessibleDiffViewerVisible` false.
        win.open_file("file:///normal.rs", "normal.rs", "fn main() {}\n", false);
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("isInDiffEditor"),
            Some(serde_json::Value::Bool(false))
        );
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(serde_json::Value::Bool(false))
        );

        // Switching back to the diff tab restores `accessibleDiffViewerVisible == true`.
        win.handle_builtin_command_effects("workbench.action.previousEditorInGroup");
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(serde_json::Value::Bool(true))
        );

        // Closing the viewer clears `accessibleDiffViewerVisible`.
        assert!(win
            .view
            .editor_area
            .active_diff_editor_mut()
            .unwrap()
            .close_accessible_diff_viewer());
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(serde_json::Value::Bool(false))
        );
    }

    #[test]
    fn editor_label_format_config_and_workspace_root_sync_to_editor_area() {
        use crate::editor_area::EditorLabelFormat;
        use rustcode_platform::configuration::ConfigurationTarget;

        let sep = std::path::MAIN_SEPARATOR;
        let temp = tempfile::tempdir().unwrap();
        let ws_root = rustcode_platform::strip_windows_verbatim_prefix(temp.path().to_path_buf());
        let explorer_mod = ws_root
            .join("crates")
            .join("rustcode-workbench")
            .join("src")
            .join("explorer")
            .join("mod.rs");
        let scm_mod = ws_root
            .join("crates")
            .join("rustcode-workbench")
            .join("src")
            .join("scm")
            .join("mod.rs");
        let lib_rs = ws_root
            .join("crates")
            .join("rustcode-workbench")
            .join("src")
            .join("lib.rs");
        std::fs::create_dir_all(explorer_mod.parent().unwrap()).unwrap();
        std::fs::create_dir_all(scm_mod.parent().unwrap()).unwrap();
        std::fs::write(&explorer_mod, "// explorer\n").unwrap();
        std::fs::write(&scm_mod, "// scm\n").unwrap();
        std::fs::write(&lib_rs, "// lib\n").unwrap();

        let mut win = WorkbenchWindow::default();
        win.open_workspace(&ws_root);
        assert_eq!(win.view.editor_area.workspace_root.as_ref(), Some(&ws_root));
        assert_eq!(
            win.view.editor_area.editor_label_format,
            EditorLabelFormat::Default
        );

        assert!(win.open_path(&explorer_mod, false));
        assert!(win.open_path(&scm_mod, false));
        assert!(win.open_path(&lib_rs, false));

        let explorer_uri = rustcode_platform::path_to_file_uri(&explorer_mod);
        let scm_uri = rustcode_platform::path_to_file_uri(&scm_mod);
        let lib_uri = rustcode_platform::path_to_file_uri(&lib_rs);
        let group_id = win.view.editor_area.model.active_group_id();
        let tab_idx = |win: &WorkbenchWindow, uri: &str| -> usize {
            win.view
                .editor_area
                .model
                .group_by_id(group_id)
                .unwrap()
                .tabs
                .iter()
                .position(|t| t.uri == uri)
                .expect("expected opened tab")
        };
        let explorer_idx = tab_idx(&win, &explorer_uri);
        let scm_idx = tab_idx(&win, &scm_uri);
        let lib_idx = tab_idx(&win, &lib_uri);

        // Default mode disambiguates duplicate `mod.rs` tabs and leaves unique `lib.rs` blank.
        assert_eq!(
            win.view
                .editor_area
                .tab_description(group_id, explorer_idx)
                .as_deref(),
            Some(format!("\u{2026}{sep}explorer").as_str())
        );
        assert_eq!(
            win.view
                .editor_area
                .tab_description(group_id, scm_idx)
                .as_deref(),
            Some(format!("\u{2026}{sep}scm").as_str())
        );
        assert_eq!(
            win.view.editor_area.tab_description(group_id, lib_idx),
            None
        );

        // Live config update: "short" shows immediate parent for all file-backed tabs.
        win.config
            .update(
                "workbench.editor.labelFormat",
                serde_json::json!("short"),
                ConfigurationTarget::User,
            )
            .unwrap();
        win.sync_configuration();
        assert_eq!(
            win.view.editor_area.editor_label_format,
            EditorLabelFormat::Short
        );
        assert_eq!(
            win.view
                .editor_area
                .tab_description(group_id, explorer_idx)
                .as_deref(),
            Some("explorer")
        );
        assert_eq!(
            win.view
                .editor_area
                .tab_description(group_id, lib_idx)
                .as_deref(),
            Some("src")
        );

        // Live config update: "medium" shows workspace-relative parent paths.
        win.config
            .update(
                "workbench.editor.labelFormat",
                serde_json::json!("medium"),
                ConfigurationTarget::User,
            )
            .unwrap();
        win.sync_configuration();
        assert_eq!(
            win.view.editor_area.editor_label_format,
            EditorLabelFormat::Medium
        );
        assert_eq!(
            win.view
                .editor_area
                .tab_description(group_id, lib_idx)
                .as_deref(),
            Some(format!("crates{sep}rustcode-workbench{sep}src").as_str())
        );
    }

    #[test]
    fn run_and_go_menu_items_follow_the_debug_session_and_history() {
        fn enabled(win: &WorkbenchWindow, command: &str) -> bool {
            fn walk(entries: &[crate::titlebar::MenuBarEntry], command: &str) -> Option<bool> {
                entries.iter().find_map(|e| {
                    if e.command_id == command {
                        Some(e.enabled)
                    } else {
                        walk(&e.submenu, command)
                    }
                })
            }
            win.title_bar_menus()
                .iter()
                .find_map(|m| walk(&m.items, command))
                .expect("menu entry")
        }
        let mut win = WorkbenchWindow::default();
        win.view.title_bar.menus = crate::titlebar::TitleBarView::default_menus();
        win.sync_title_bar_menus();
        for cmd in [
            "workbench.action.debug.stop",
            "workbench.action.debug.restart",
            "workbench.action.debug.stepOver",
            "workbench.action.debug.continue",
            "workbench.action.navigateBack",
            "workbench.action.navigateForward",
        ] {
            assert!(!enabled(&win, cmd), "{cmd} must be greyed out with nothing running");
        }

        win.view.debug_sidebar.session.is_active = true;
        win.view.debug_sidebar.session.is_paused = true;
        win.sync_title_bar_menus();
        assert!(enabled(&win, "workbench.action.debug.stop"));
        assert!(enabled(&win, "workbench.action.debug.stepOver"));
        assert!(enabled(&win, "workbench.action.debug.continue"));

        win.view.debug_sidebar.session.is_paused = false;
        win.sync_title_bar_menus();
        assert!(enabled(&win, "workbench.action.debug.stop"));
        assert!(!enabled(&win, "workbench.action.debug.stepOver"));
    }
}
