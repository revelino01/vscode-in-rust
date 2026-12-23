//! Live Integrated Terminal wiring: `terminal.integrated.*` settings sync, workbench theme
//! ANSI palette sync, `TerminalPanelEvent` draining, editor-area terminal tab hosting,
//! session persistence (`TerminalSessionStore`), OSC 633 shell integration forwarding to
//! `ExtHostTerminalManager`, `EnvironmentVariableCollection` reconciliation, and `Insert` key.

use super::{PendingLocalPrompt, WorkbenchWindow};
use crate::terminal_panel::{
    TerminalPanelEvent, TerminalSettingsSnapshot, TerminalTabsHideCondition,
};
use crate::workbench_view::FocusedRegion;
use rustcode_editor::Position;
use rustcode_platform::keybindings::{KeyCombo, Modifiers};
use rustcode_terminal::{
    ShellIntegrationEvent, TerminalKey, TerminalKeyModifiers, TerminalSessionStore,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Canonical editor-tab URI prefix for terminals hosted in the editor area.
pub const TERMINAL_EDITOR_URI_PREFIX: &str = "terminal-editor://";

/// Extract the terminal ID from a `terminal-editor://<id>` tab URI.
pub fn terminal_id_from_editor_uri(uri: &str) -> Option<&str> {
    uri.strip_prefix(TERMINAL_EDITOR_URI_PREFIX)
        .filter(|id| !id.is_empty())
}

/// Build the canonical `terminal-editor://<id>` URI for an editor-hosted terminal.
pub fn editor_uri_for_terminal(terminal_id: &str) -> String {
    format!("{TERMINAL_EDITOR_URI_PREFIX}{terminal_id}")
}

/// Default workbench and terminal command IDs that bypass the integrated terminal shell
/// when `terminalFocus` is active, matching VS Code 1.149 (`1.149.0` / `1.149.1`, identical on
/// `main` / `1.151.0`) `DEFAULT_COMMANDS_TO_SKIP_SHELL` (182 unique entries total):
///
/// - `src/vs/workbench/contrib/terminal/common/terminal.ts` (161 entries: 55 `TerminalCommandId.*`,
///   1 `AccessibilityCommandId.OpenAccessibilityHelp` from
///   `src/vs/workbench/contrib/accessibility/common/accessibilityCommands.ts`, and 105 literals)
/// - Via `src/vs/workbench/contrib/terminal/terminalContribExports.ts`
///   (`defaultTerminalContribCommandsToSkipShell`, 21 entries):
///   - `src/vs/workbench/contrib/terminalContrib/accessibility/common/terminal.accessibility.ts` (1)
///   - `src/vs/workbench/contrib/terminalContrib/find/common/terminal.find.ts` (8)
///   - `src/vs/workbench/contrib/terminalContrib/history/common/terminal.history.ts` (2)
///   - `src/vs/workbench/contrib/terminalContrib/suggest/common/terminal.suggest.ts` (10)
///
/// Strictly sorted in ASCII lexicographical order and deduplicated so default lookups run in
/// O(log N) via `binary_search` with zero heap allocations.
pub const DEFAULT_COMMANDS_TO_SKIP_SHELL: &[&str] = &[
    "editor.action.accessibilityHelp",
    "editor.action.toggleTabFocusMode",
    "notification.acceptPrimaryAction",
    "notifications.hideList",
    "notifications.hideToasts",
    "runCommands",
    "sessions.focusActiveSession",
    "sessions.focusSessionInGrid1",
    "sessions.focusSessionInGrid2",
    "sessions.focusSessionInGrid3",
    "sessions.focusSessionInGrid4",
    "sessions.focusSessionInGrid5",
    "sessions.focusSessionInGrid6",
    "sessions.focusSessionInGrid7",
    "sessions.focusSessionInGrid8",
    "sessions.focusSessionInGrid9",
    "sessions.goBack",
    "sessions.goForward",
    "sessionsViewPane.navigateNextSession",
    "sessionsViewPane.navigatePreviousSession",
    "workbench.action.agentToggleSidePanel",
    "workbench.action.chatWindow.toggleTerminal",
    "workbench.action.closeQuickOpen",
    "workbench.action.debug.continue",
    "workbench.action.debug.disconnect",
    "workbench.action.debug.pause",
    "workbench.action.debug.restart",
    "workbench.action.debug.run",
    "workbench.action.debug.start",
    "workbench.action.debug.stepInto",
    "workbench.action.debug.stepOut",
    "workbench.action.debug.stepOver",
    "workbench.action.debug.stop",
    "workbench.action.firstEditorInGroup",
    "workbench.action.focusActiveEditorGroup",
    "workbench.action.focusEighthEditorGroup",
    "workbench.action.focusFifthEditorGroup",
    "workbench.action.focusFirstEditorGroup",
    "workbench.action.focusFourthEditorGroup",
    "workbench.action.focusLastEditorGroup",
    "workbench.action.focusNextPart",
    "workbench.action.focusPreviousPart",
    "workbench.action.focusSecondEditorGroup",
    "workbench.action.focusSeventhEditorGroup",
    "workbench.action.focusSixthEditorGroup",
    "workbench.action.focusThirdEditorGroup",
    "workbench.action.lastEditorInGroup",
    "workbench.action.navigateDown",
    "workbench.action.navigateLeft",
    "workbench.action.navigateRight",
    "workbench.action.navigateUp",
    "workbench.action.nextEditor",
    "workbench.action.nextEditorInGroup",
    "workbench.action.nextPanelView",
    "workbench.action.nextSideBarView",
    "workbench.action.openNextRecentlyUsedEditor",
    "workbench.action.openNextRecentlyUsedEditorInGroup",
    "workbench.action.openPreviousRecentlyUsedEditor",
    "workbench.action.openPreviousRecentlyUsedEditorInGroup",
    "workbench.action.previousEditor",
    "workbench.action.previousEditorInGroup",
    "workbench.action.previousPanelView",
    "workbench.action.previousSideBarView",
    "workbench.action.quickOpen",
    "workbench.action.quickOpenLeastRecentlyUsedEditor",
    "workbench.action.quickOpenLeastRecentlyUsedEditorInGroup",
    "workbench.action.quickOpenPreviousEditor",
    "workbench.action.quickOpenPreviousRecentlyUsedEditor",
    "workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup",
    "workbench.action.quickOpenView",
    "workbench.action.showCommands",
    "workbench.action.tasks.build",
    "workbench.action.tasks.reRunTask",
    "workbench.action.tasks.rerunForActiveTerminal",
    "workbench.action.tasks.restartTask",
    "workbench.action.tasks.runTask",
    "workbench.action.tasks.showLog",
    "workbench.action.tasks.showTasks",
    "workbench.action.tasks.terminate",
    "workbench.action.tasks.test",
    "workbench.action.terminal.acceptSelectedSuggestion",
    "workbench.action.terminal.acceptSelectedSuggestionEnter",
    "workbench.action.terminal.chat.cancel",
    "workbench.action.terminal.chat.close",
    "workbench.action.terminal.chat.discard",
    "workbench.action.terminal.chat.feedbackHelpful",
    "workbench.action.terminal.chat.feedbackReportIssue",
    "workbench.action.terminal.chat.feedbackUnhelpful",
    "workbench.action.terminal.chat.insertCommand",
    "workbench.action.terminal.chat.makeRequest",
    "workbench.action.terminal.chat.runCommand",
    "workbench.action.terminal.chat.start",
    "workbench.action.terminal.chat.viewInChat",
    "workbench.action.terminal.clear",
    "workbench.action.terminal.clearSelection",
    "workbench.action.terminal.copyAndClearSelection",
    "workbench.action.terminal.copyLastCommand",
    "workbench.action.terminal.copyLastCommandAndLastCommandOutput",
    "workbench.action.terminal.copyLastCommandOutput",
    "workbench.action.terminal.copySelection",
    "workbench.action.terminal.copySelectionAsHtml",
    "workbench.action.terminal.deleteToLineStart",
    "workbench.action.terminal.deleteWordLeft",
    "workbench.action.terminal.deleteWordRight",
    "workbench.action.terminal.findNext",
    "workbench.action.terminal.findPrevious",
    "workbench.action.terminal.focus",
    "workbench.action.terminal.focusAccessibleBuffer",
    "workbench.action.terminal.focusAtIndex1",
    "workbench.action.terminal.focusAtIndex2",
    "workbench.action.terminal.focusAtIndex3",
    "workbench.action.terminal.focusAtIndex4",
    "workbench.action.terminal.focusAtIndex5",
    "workbench.action.terminal.focusAtIndex6",
    "workbench.action.terminal.focusAtIndex7",
    "workbench.action.terminal.focusAtIndex8",
    "workbench.action.terminal.focusAtIndex9",
    "workbench.action.terminal.focusFind",
    "workbench.action.terminal.focusHover",
    "workbench.action.terminal.focusNext",
    "workbench.action.terminal.focusNextPane",
    "workbench.action.terminal.focusPrevious",
    "workbench.action.terminal.focusPreviousPane",
    "workbench.action.terminal.goToRecentDirectory",
    "workbench.action.terminal.hideFind",
    "workbench.action.terminal.hideSuggestWidget",
    "workbench.action.terminal.kill",
    "workbench.action.terminal.killEditor",
    "workbench.action.terminal.moveToEditor",
    "workbench.action.terminal.moveToLineEnd",
    "workbench.action.terminal.moveToLineStart",
    "workbench.action.terminal.moveToTerminalPanel",
    "workbench.action.terminal.new",
    "workbench.action.terminal.newInActiveWorkspace",
    "workbench.action.terminal.newInNewWindow",
    "workbench.action.terminal.paste",
    "workbench.action.terminal.pastePwsh",
    "workbench.action.terminal.pasteSelection",
    "workbench.action.terminal.resizePaneDown",
    "workbench.action.terminal.resizePaneLeft",
    "workbench.action.terminal.resizePaneRight",
    "workbench.action.terminal.resizePaneUp",
    "workbench.action.terminal.runActiveFile",
    "workbench.action.terminal.runRecentCommand",
    "workbench.action.terminal.runSelectedText",
    "workbench.action.terminal.scrollDown",
    "workbench.action.terminal.scrollDownPage",
    "workbench.action.terminal.scrollToBottom",
    "workbench.action.terminal.scrollToNextCommand",
    "workbench.action.terminal.scrollToPreviousCommand",
    "workbench.action.terminal.scrollToTop",
    "workbench.action.terminal.scrollUp",
    "workbench.action.terminal.scrollUpPage",
    "workbench.action.terminal.searchWorkspace",
    "workbench.action.terminal.selectAll",
    "workbench.action.terminal.selectNextPageSuggestion",
    "workbench.action.terminal.selectNextSuggestion",
    "workbench.action.terminal.selectPrevPageSuggestion",
    "workbench.action.terminal.selectPrevSuggestion",
    "workbench.action.terminal.selectToNextCommand",
    "workbench.action.terminal.selectToNextLine",
    "workbench.action.terminal.selectToPreviousCommand",
    "workbench.action.terminal.selectToPreviousLine",
    "workbench.action.terminal.sendSequence",
    "workbench.action.terminal.sendSignal",
    "workbench.action.terminal.sizeToContentWidth",
    "workbench.action.terminal.split",
    "workbench.action.terminal.splitInActiveWorkspace",
    "workbench.action.terminal.stopVoice",
    "workbench.action.terminal.suggestToggleDetails",
    "workbench.action.terminal.suggestToggleDetailsFocus",
    "workbench.action.terminal.toggleFindCaseSensitive",
    "workbench.action.terminal.toggleFindRegex",
    "workbench.action.terminal.toggleFindWholeWord",
    "workbench.action.terminal.toggleTerminal",
    "workbench.action.terminal.triggerSuggest",
    "workbench.action.toggleFullScreen",
    "workbench.action.toggleMaximizedPanel",
    "workbench.action.togglePanel",
    "workbench.action.zoomIn",
    "workbench.action.zoomOut",
    "workbench.action.zoomReset",
];

/// Returns `true` when `command_id` belongs to [`DEFAULT_COMMANDS_TO_SKIP_SHELL`].
pub fn is_default_command_to_skip_shell(command_id: &str) -> bool {
    DEFAULT_COMMANDS_TO_SKIP_SHELL.binary_search(&command_id).is_ok()
}

pub(super) struct TerminalWiringState {
    /// Cached latest shell integration `(cwd, active_command_line)` per local terminal ID.
    shell_integration_ctx: HashMap<String, (Option<String>, String)>,
    /// Recently mirrored local terminal IDs currently synced to editor tabs.
    known_editor_terminals: HashSet<String>,
    /// Last applied theme palette cache key so redundant rebuilds are skipped.
    last_palette_key: Option<(String, rustcode_platform::ThemeKind, u64)>,
    /// Config revision for which the cached skip-shell overrides were parsed.
    skip_shell_config_revision: Option<u64>,
    /// Commands added via `terminal.integrated.commandsToSkipShell` (`"cmd"` or `"+cmd"`).
    skip_shell_additions: HashSet<String>,
    /// Commands removed via `terminal.integrated.commandsToSkipShell` (`"-cmd"`).
    skip_shell_removals: HashSet<String>,
    /// Cached `terminal.integrated.sendKeybindingsToShell` (default `false`).
    send_keybindings_to_shell: bool,
    /// Cached `terminal.integrated.allowChords` (default `true`).
    allow_chords: bool,
    /// Session store file used when no folder is open; folders get their own file beside it.
    session_store_base: Option<PathBuf>,
}

impl Default for TerminalWiringState {
    fn default() -> Self {
        Self {
            shell_integration_ctx: HashMap::new(),
            known_editor_terminals: HashSet::new(),
            last_palette_key: None,
            skip_shell_config_revision: None,
            skip_shell_additions: HashSet::new(),
            skip_shell_removals: HashSet::new(),
            send_keybindings_to_shell: false,
            allow_chords: true,
            session_store_base: None,
        }
    }
}

impl TerminalWiringState {
    fn should_skip_shell(&self, command_id: &str) -> bool {
        if self.send_keybindings_to_shell {
            return false;
        }
        if !self.skip_shell_removals.is_empty() && self.skip_shell_removals.contains(command_id) {
            return false;
        }
        (!self.skip_shell_additions.is_empty() && self.skip_shell_additions.contains(command_id))
            || is_default_command_to_skip_shell(command_id)
    }
}

fn is_safe_external_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

impl WorkbenchWindow {
    /// Open an external `http://`, `https://`, or `mailto:` URL via the extension host
    /// external URI opener (falling back to a user-visible notification when offline/headless).
    pub fn open_external_url(&self, url: &str) -> bool {
        let trimmed = url.trim();
        if !is_safe_external_url(trimmed) {
            self.view.notifications.push_builtin_info(
                "builtin:externalUrlBlocked",
                &format!("Blocked unsafe external URL: {trimmed}"),
                &[],
            );
            return false;
        }
        if let Some(bridge) = &self.language_bridge {
            if bridge.env_manager.open_external(trimmed) {
                return true;
            }
        }
        self.view.notifications.push_builtin_info(
            "builtin:externalUrl",
            &format!("External link: {trimmed}"),
            &[],
        );
        false
    }

    /// Resolve a file link (absolute, `file://`, or relative to `cwd_hint`/workspace root),
    /// open it in the editor area, and reveal optional 1-based `(line, column)`.
    pub fn open_file_link_at(
        &mut self,
        raw_path: &str,
        line_1based: Option<usize>,
        column_1based: Option<usize>,
        cwd_hint: Option<&Path>,
    ) -> bool {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return false;
        }
        let candidate = if rustcode_platform::is_file_uri(trimmed) {
            rustcode_platform::file_uri_to_path(trimmed)
        } else {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() {
                p
            } else if let Some(cwd) = cwd_hint {
                let joined = cwd.join(&p);
                if joined.exists() {
                    joined
                } else if let Some(root) = self.view.workspace.folders().first() {
                    root.path.join(&p)
                } else {
                    joined
                }
            } else if let Some(root) = self.view.workspace.folders().first() {
                root.path.join(&p)
            } else {
                p
            }
        };
        let opened = self.open_path(&candidate, false);
        if opened {
            if let Some(line) = line_1based {
                let target_line = line.saturating_sub(1);
                let target_col = column_1based.unwrap_or(1).saturating_sub(1);
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.jump_to_position_and_unfold(Position::new(target_line, target_col));
                }
            }
            self.view.focused_region = FocusedRegion::Editor;
            self.sync_focus_context_keys();
        }
        opened
    }

    /// Synchronize `terminal.integrated.*` settings into `TerminalPanelView::apply_settings`.
    pub fn sync_terminal_settings(&mut self) {
        #[cfg(target_os = "windows")]
        let (default_profile_key, profiles_key) = (
            "terminal.integrated.defaultProfile.windows",
            "terminal.integrated.profiles.windows",
        );
        #[cfg(target_os = "macos")]
        let (default_profile_key, profiles_key) = (
            "terminal.integrated.defaultProfile.osx",
            "terminal.integrated.profiles.osx",
        );
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let (default_profile_key, profiles_key) = (
            "terminal.integrated.defaultProfile.linux",
            "terminal.integrated.profiles.linux",
        );

        let snap = TerminalSettingsSnapshot {
            shell_integration_enabled: self
                .config
                .get::<bool>("terminal.integrated.shellIntegration.enabled"),
            scrollback: self
                .config
                .get::<u64>("terminal.integrated.scrollback")
                .map(|v| v as usize),
            sticky_scroll_enabled: self
                .config
                .get::<bool>("terminal.integrated.stickyScroll.enabled"),
            sticky_scroll_max_line_count: self
                .config
                .get::<u64>("terminal.integrated.stickyScroll.maxLineCount")
                .map(|v| v as usize),
            tabs_enabled: self.config.get::<bool>("terminal.integrated.tabs.enabled"),
            tabs_hide_condition: self
                .config
                .get::<String>("terminal.integrated.tabs.hideCondition")
                .map(|s| TerminalTabsHideCondition::from_setting(&s)),
            copy_on_selection: self
                .config
                .get::<bool>("terminal.integrated.copyOnSelection"),
            word_separators: self
                .config
                .get::<String>("terminal.integrated.wordSeparators"),
            suggest_enabled: self
                .config
                .get::<bool>("terminal.integrated.suggest.enabled"),
            enable_persistent_sessions: self
                .config
                .get::<bool>("terminal.integrated.enablePersistentSessions"),
            default_profile: self.config.get::<String>(default_profile_key),
            profiles_json: self.config.get_value(profiles_key),
        };
        self.view.terminal_panel.apply_settings(&snap);
        self.refresh_terminal_skip_shell_cache();
    }

    /// Refresh cached `terminal.integrated.commandsToSkipShell`, `sendKeybindingsToShell`, and
    /// `allowChords` whenever the configuration revision advances (zero work on cache hit).
    pub(super) fn refresh_terminal_skip_shell_cache(&mut self) {
        let rev = self.config.revision();
        if self.terminal_wiring.skip_shell_config_revision == Some(rev) {
            return;
        }
        self.terminal_wiring.skip_shell_config_revision = Some(rev);
        self.terminal_wiring.skip_shell_additions.clear();
        self.terminal_wiring.skip_shell_removals.clear();
        self.terminal_wiring.send_keybindings_to_shell = self
            .config
            .get::<bool>("terminal.integrated.sendKeybindingsToShell")
            .unwrap_or(false);
        self.terminal_wiring.allow_chords = self
            .config
            .get::<bool>("terminal.integrated.allowChords")
            .unwrap_or(true);
        if let Some(serde_json::Value::Array(entries)) =
            self.config.get_value("terminal.integrated.commandsToSkipShell")
        {
            for entry in entries {
                let Some(raw) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if let Some(removed) = raw.strip_prefix('-').map(str::trim).filter(|s| !s.is_empty())
                {
                    self.terminal_wiring.skip_shell_additions.remove(removed);
                    self.terminal_wiring
                        .skip_shell_removals
                        .insert(removed.to_string());
                } else {
                    let added = raw.strip_prefix('+').map(str::trim).unwrap_or(raw);
                    if !added.is_empty() {
                        self.terminal_wiring.skip_shell_removals.remove(added);
                        self.terminal_wiring
                            .skip_shell_additions
                            .insert(added.to_string());
                    }
                }
            }
        }
    }

    /// Returns `true` when focus is inside either the bottom-panel terminal or an editor-hosted
    /// terminal (`terminal-editor://<id>`).
    pub(super) fn is_terminal_focused(&self) -> bool {
        let in_panel_terminal = self.view.focused_region == FocusedRegion::Panel
            && self.view.layout.panel_visible
            && self.view.layout.active_panel_tab == "terminal";
        if in_panel_terminal {
            return true;
        }
        self.view.focused_region == FocusedRegion::Editor
            && self
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .is_some_and(|t| terminal_id_from_editor_uri(&t.uri).is_some())
    }

    /// Returns `true` if `command_id` should intercept a keybinding while the terminal has focus.
    pub(super) fn terminal_should_skip_shell(&mut self, command_id: &str) -> bool {
        self.refresh_terminal_skip_shell_cache();
        self.terminal_wiring.should_skip_shell(command_id)
    }

    /// Returns `true` if `terminal.integrated.sendKeybindingsToShell` is enabled.
    pub(super) fn terminal_send_keybindings_to_shell(&mut self) -> bool {
        self.refresh_terminal_skip_shell_cache();
        self.terminal_wiring.send_keybindings_to_shell
    }

    /// Returns `true` when the focused terminal should hold `pending` as a chord prefix
    /// instead of sending it to the shell: `terminal.integrated.allowChords` is on and some
    /// active keybinding continues the chord. Like VS Code, this does not depend on
    /// `commandsToSkipShell`, so `Ctrl+K Ctrl+O` works from the terminal.
    pub(super) fn terminal_captures_chord_prefix(&mut self, pending: &[KeyCombo]) -> bool {
        self.refresh_terminal_skip_shell_cache();
        if self.terminal_wiring.send_keybindings_to_shell || !self.terminal_wiring.allow_chords {
            return false;
        }
        let last_scan = self.pending_hardware_scan_code.as_deref();
        for (binding, _) in self.keybindings.active_keybindings() {
            let seq = binding.chord.sequence();
            if seq.len() <= pending.len() {
                continue;
            }
            let prefix_matches = seq.iter().zip(pending.iter()).enumerate().all(|(i, (b, p))| {
                let scan = if i + 1 == pending.len() {
                    last_scan
                } else {
                    None
                };
                b.matches_input(p, scan)
            });
            if !prefix_matches {
                continue;
            }
            if binding
                .when
                .as_ref()
                .is_some_and(|w| !w.evaluate(&self.context_keys))
            {
                continue;
            }
            return true;
        }
        false
    }

    /// Open a visible QuickInput input box (`local:terminal.rename`) prefilled with the active
    /// terminal's display title, matching VS Code's `workbench.action.terminal.rename`.
    /// Submitting an empty string resets the terminal title back to its default shell title.
    pub(super) fn prompt_rename_active_terminal(&mut self) {
        let editor_term_id = (self.view.focused_region == FocusedRegion::Editor)
            .then(|| {
                self.view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .and_then(|t| terminal_id_from_editor_uri(&t.uri))
                    .map(str::to_string)
            })
            .flatten();

        let (target, show_panel) = if let Some(tid) = editor_term_id {
            let info = self
                .view
                .terminal_panel
                .manager
                .terminal(&tid)
                .map(|t| (t.id.clone(), t.display_title().to_string()));
            (info, false)
        } else {
            let info = self
                .view
                .terminal_panel
                .manager
                .active_terminal()
                .map(|t| (t.id.clone(), t.display_title().to_string()));
            (info, true)
        };

        let Some((terminal_id, title)) = target else {
            return;
        };
        // Clear any stale inline sidebar rename so it cannot interfere after the prompt closes.
        self.view.terminal_panel.tabs_sidebar.cancel_rename();
        if show_panel {
            self.view.layout.mutate(|l| {
                l.panel_visible = true;
                l.set_panel_tab("terminal");
            });
            self.view.focused_region = FocusedRegion::Panel;
            self.view.secondary_sidebar_focused = false;
        }
        self.pending_local_prompt = Some(PendingLocalPrompt::TerminalRenameInput { terminal_id });
        self.view.prompt_overlay.open_local_input_box(
            "local:terminal.rename",
            Some("Rename Terminal".to_string()),
            Some("Enter terminal name".to_string()),
            Some("Leave empty to reset to default".to_string()),
            Some(title),
        );
        self.sync_focus_context_keys();
    }

    /// Synchronize the active workbench theme's ANSI 16-color palette into `TerminalPanelView`.
    pub fn sync_terminal_theme_palette(&mut self) {
        let current = self.theme.current();
        let key = (current.name.clone(), current.kind, self.config.revision());
        if self.terminal_wiring.last_palette_key.as_ref() == Some(&key) {
            return;
        }
        let styles = self.theme_styles();
        self.view.terminal_panel.apply_theme_palette(&styles);
        self.terminal_wiring.last_palette_key = Some(key);
    }

    /// Forward workspace folder paths to `terminal_panel.workspace_paths` for inline Suggest.
    pub fn sync_terminal_workspace_paths(&mut self) {
        let mut paths = Vec::new();
        for folder in self.view.workspace.folders() {
            paths.push(folder.path.to_string_lossy().into_owned());
            if let Ok(entries) = std::fs::read_dir(&folder.path) {
                for entry in entries.flatten().take(128) {
                    if let Some(name) = entry.file_name().to_str() {
                        if !name.starts_with('.') {
                            paths.push(name.to_string());
                        }
                    }
                }
            }
        }
        paths.sort();
        paths.dedup();
        self.view.terminal_panel.workspace_paths = paths;
    }

    /// Configure persistent terminal session storage and optionally restore saved sessions.
    ///
    /// `path` is used when no folder is open. Each workspace keeps its terminals in its own
    /// file next to it (`terminal-sessions/<hash>.json`), so one project's terminals are never
    /// restored into another.
    pub fn configure_terminal_session_store(
        &mut self,
        path: PathBuf,
        restore_now: bool,
    ) -> usize {
        self.terminal_wiring.session_store_base = Some(path);
        self.retarget_terminal_session_store();
        if !restore_now {
            return 0;
        }
        self.restore_terminal_sessions()
    }

    /// Restore saved terminals for the open workspace. A terminal saved in a folder outside
    /// the workspace starts in the workspace root.
    pub fn restore_terminal_sessions(&mut self) -> usize {
        self.retarget_terminal_session_store();
        let roots: Vec<PathBuf> = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        match self
            .view
            .terminal_panel
            .restore_sessions_in_workspace(true, &roots)
        {
            Ok(report) => {
                self.sync_editor_terminal_tabs();
                self.drain_terminal_panel_events();
                report.restored_count
            }
            Err(_) => 0,
        }
    }

    fn workspace_terminal_session_path(&self) -> Option<PathBuf> {
        let base = self.terminal_wiring.session_store_base.as_ref()?;
        let Some(root) = self.view.workspace.folders().first().map(|f| f.path.clone()) else {
            return Some(base.clone());
        };
        let key = rustcode_platform::strip_windows_verbatim_prefix(
            std::fs::canonicalize(&root).unwrap_or(root),
        )
        .to_string_lossy()
        .replace('\\', "/");
        let key = if cfg!(windows) { key.to_lowercase() } else { key };
        // FNV-1a: stable across Rust versions, unlike `DefaultHasher`.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in key.bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let dir = base
            .parent()
            .map(|p| p.join("terminal-sessions"))
            .unwrap_or_else(|| PathBuf::from("terminal-sessions"));
        Some(dir.join(format!("{hash:016x}.json")))
    }

    fn retarget_terminal_session_store(&mut self) {
        let Some(path) = self.workspace_terminal_session_path() else {
            return;
        };
        let next = match self.view.terminal_panel.session_store() {
            Some(store) if store.store_path() == path.as_path() => return,
            Some(store) => store.retargeted(path),
            None => TerminalSessionStore::new(path),
        };
        self.view.terminal_panel.set_session_store(Some(next));
    }

    /// Persist terminal sessions cleanly on window close / application exit.
    pub fn save_terminal_sessions_for_exit(&mut self) -> Result<usize, String> {
        if self.view.terminal_panel.session_store().is_none() {
            return Ok(0);
        }
        self.retarget_terminal_session_store();
        let res = self.view.terminal_panel.save_sessions();
        self.drain_terminal_panel_events();
        res
    }

    /// Persist and detach live PTY sessions so a window reload can reattach immediately.
    pub fn save_terminal_sessions_for_reload(&mut self) -> Result<(usize, usize), String> {
        if self.view.terminal_panel.session_store().is_none() {
            return Ok((0, 0));
        }
        self.retarget_terminal_session_store();
        let res = self.view.terminal_panel.save_and_detach_sessions();
        self.drain_terminal_panel_events();
        res
    }

    /// Route an OS `Insert` keypress directly to the focused terminal (panel or editor tab).
    pub fn send_terminal_insert_key(&mut self, modifiers: Modifiers) -> bool {
        let tk_mods = TerminalKeyModifiers {
            shift: modifiers.shift,
            alt: modifiers.alt,
            ctrl: modifiers.ctrl,
            meta: modifiers.meta,
        };
        let editor_term_id = (self.view.focused_region == FocusedRegion::Editor)
            .then(|| {
                self.view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .and_then(|t| terminal_id_from_editor_uri(&t.uri))
                    .map(str::to_string)
            })
            .flatten();
        if let Some(term_id) = editor_term_id {
            self.view.terminal_panel.manager.set_active_terminal(&term_id);
            let ok = self
                .view
                .terminal_panel
                .send_terminal_key(TerminalKey::Insert, tk_mods)
                .is_ok();
            if ok {
                self.poll_terminal_ptys();
            }
            return ok;
        }
        if self.view.focused_region == FocusedRegion::Panel
            && self.view.layout.panel_visible
            && self.view.layout.active_panel_tab == "terminal"
            && self.view.terminal_panel.is_focused
        {
            let ok = self
                .view
                .terminal_panel
                .send_terminal_key(TerminalKey::Insert, tk_mods)
                .is_ok();
            if ok {
                self.poll_terminal_ptys();
            }
            return ok;
        }
        false
    }

    /// Open or focus an editor tab representing an editor-hosted terminal (`terminal-editor://<id>`).
    fn ensure_editor_terminal_tab(&mut self, terminal_id: &str, title: &str, focus: bool) {
        let uri = editor_uri_for_terminal(terminal_id);
        let existing = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .find_map(|g| {
                g.tabs
                    .iter()
                    .position(|t| t.uri == uri)
                    .map(|idx| (g.id, idx))
            });
        if let Some((gid, idx)) = existing {
            if let Some(group) = self.view.editor_area.model.group_by_id_mut(gid) {
                if let Some(tab) = group.tabs.get_mut(idx) {
                    tab.title = title.to_string();
                }
                if focus {
                    group.active_tab_index = Some(idx);
                }
            }
            if focus {
                self.view.editor_area.focus_group(gid);
                self.view.focused_region = FocusedRegion::Editor;
            }
        } else {
            let gid = self.view.editor_area.model.active_group_id();
            if let Some(group) = self.view.editor_area.model.group_by_id_mut(gid) {
                group.open_tab(&uri, title, false);
            }
            if focus {
                self.view.focused_region = FocusedRegion::Editor;
            }
        }
        self.terminal_wiring
            .known_editor_terminals
            .insert(terminal_id.to_string());
        self.view.editor_area.sync_editor_focus();
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
    }

    /// Close the `terminal-editor://<id>` tab if present in any editor group.
    fn close_editor_terminal_tab(&mut self, terminal_id: &str) {
        let uri = editor_uri_for_terminal(terminal_id);
        self.close_webview_tab_by_key(&uri);
        self.terminal_wiring
            .known_editor_terminals
            .remove(terminal_id);
    }

    /// Reconcile `TerminalPanelView::editor_terminal_descriptors()` with open editor tabs,
    /// closing underlying editor terminals whose tab the user closed.
    pub fn sync_editor_terminal_tabs(&mut self) {
        let descriptors = self.view.terminal_panel.editor_terminal_descriptors();
        let active_ids: HashSet<String> = descriptors
            .iter()
            .map(|d| d.terminal_id.clone())
            .collect();

        // Collect all currently open `terminal-editor://` tab IDs in the editor area.
        let mut open_tab_ids = HashSet::new();
        for group in &self.view.editor_area.model.groups {
            for tab in &group.tabs {
                if let Some(id) = terminal_id_from_editor_uri(&tab.uri) {
                    open_tab_ids.insert(id.to_string());
                }
            }
        }

        // If a previously synced editor terminal tab was closed by the user, close the terminal.
        let user_closed: Vec<String> = self
            .terminal_wiring
            .known_editor_terminals
            .iter()
            .filter(|id| active_ids.contains(*id) && !open_tab_ids.contains(*id))
            .cloned()
            .collect();
        for id in user_closed {
            self.terminal_wiring.known_editor_terminals.remove(&id);
            self.close_ext_terminal_if_mapped(&id);
            self.view.terminal_panel.manager.close_terminal(&id);
        }

        // Ensure every live editor terminal descriptor has a tab with an up-to-date title.
        for desc in descriptors {
            if self.view.terminal_panel.manager.terminal(&desc.terminal_id).is_none() {
                continue;
            }
            self.ensure_editor_terminal_tab(&desc.terminal_id, &desc.title, false);
        }

        // Remove stale `terminal-editor://` tabs whose terminal no longer lives in editor area.
        let stale_tabs: Vec<String> = open_tab_ids
            .into_iter()
            .filter(|id| !active_ids.contains(id))
            .collect();
        for id in stale_tabs {
            self.close_editor_terminal_tab(&id);
        }
    }

    fn close_ext_terminal_if_mapped(&mut self, local_id: &str) {
        if let Some(ext_id) = self
            .ext_terminal_map
            .iter()
            .find(|(_, lid)| lid.as_str() == local_id)
            .map(|(eid, _)| eid.clone())
        {
            self.ext_terminal_map.remove(&ext_id);
            if let Some(bridge) = &self.language_bridge {
                bridge.terminal_manager.dispose_terminal(&ext_id);
            }
        }
    }

    /// Find the `ExtHostTerminalManager` terminal ID associated with a local terminal ID.
    pub(super) fn ext_id_for_local_terminal(&self, local_id: &str) -> Option<String> {
        self.ext_terminal_map
            .iter()
            .find(|(_, lid)| lid.as_str() == local_id)
            .map(|(eid, _)| eid.clone())
    }

    /// Compute the effective environment map and revision snapshot for an extension terminal
    /// *before* spawning its PTY, honoring `strictEnv`, scoped `EnvironmentVariableCollection`
    /// mutators, and per-terminal `TerminalOptions.env` overrides (`None` unsets a variable).
    pub(super) fn compute_ext_terminal_effective_env(
        &self,
        bridge: &Arc<rustcode_ext_host::provider::LanguageFeatureBridge>,
        ext_id: &str,
    ) -> (BTreeMap<String, String>, u64) {
        let env_mgr = bridge.env_var_manager();
        let env_rev = env_mgr.revision();
        let ws_scope = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| rustcode_platform::path_to_file_uri(&f.path));
        let base_env: HashMap<String, String> = std::env::vars().collect();
        let effective = bridge.terminal_manager.compute_effective_env_for_terminal(
            ext_id,
            Some(env_mgr),
            ws_scope.as_deref(),
            &base_env,
        );
        (effective.into_iter().collect(), env_rev)
    }

    /// Spawn a non-pseudoterminal extension terminal with its precomputed `effective_env`.
    /// When PTY mode is active and `TerminalOptions` specifies custom `env` overrides or
    /// `strictEnv`, spawns via `TerminalManager::create_pty_terminal_with_options` while
    /// bypassing `EnvMutatingPtySpawner` re-injection so `strictEnv` and `null` unsets hold.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_ext_terminal_with_effective_env(
        &mut self,
        bridge: &Arc<rustcode_ext_host::provider::LanguageFeatureBridge>,
        name: &str,
        shell_path: Option<&str>,
        shell_args: &[String],
        cwd: Option<PathBuf>,
        ext_state: Option<&rustcode_ext_host::terminal::ExtTerminalState>,
        effective_env: &BTreeMap<String, String>,
    ) -> String {
        let has_custom_env = ext_state.is_some_and(|s| s.strict_env || !s.env.is_empty());
        if has_custom_env && self.view.terminal_panel.should_spawn_pty() {
            let resolved_cwd = cwd.or_else(|| self.view.terminal_panel.default_cwd.clone());
            // No shell given: the default profile, as for `+` (hand-test notes T5).
            let (default_shell, default_args) = if shell_path.is_none() {
                self.view.terminal_panel.default_shell_launch()
            } else {
                (None, Vec::new())
            };
            let resolved_shell = shell_path.map(str::to_string).or(default_shell);
            let shell_args = if shell_path.is_none() && shell_args.is_empty() {
                default_args.as_slice()
            } else {
                shell_args
            };
            let rows = ext_state
                .and_then(|s| s.rows)
                .unwrap_or(rustcode_terminal::DEFAULT_TERMINAL_ROWS)
                .max(1);
            let cols = ext_state
                .and_then(|s| s.cols)
                .unwrap_or(rustcode_terminal::DEFAULT_TERMINAL_COLS)
                .max(1);
            let saved_mgr = Arc::new(bridge.env_var_manager().clone());
            // Bypass `EnvMutatingPtySpawner` re-merging because `effective_env` already resolved
            // host inheritance, scoped extension env collections, per-terminal overrides, `null`
            // unsets, and `strictEnv`.
            self.view.terminal_panel.set_env_var_manager(None);
            let spawn_res = self
                .view
                .terminal_panel
                .manager
                .create_pty_terminal_with_options(
                    Some(name),
                    resolved_shell.as_deref(),
                    shell_args,
                    resolved_cwd.clone(),
                    effective_env.clone(),
                    rows,
                    cols,
                )
                .map(|inst| inst.id.clone());
            self.view
                .terminal_panel
                .set_env_var_manager(Some(saved_mgr));
            let id = match spawn_res {
                Ok(id) => id,
                Err(err) => {
                    let fallback_id = self
                        .view
                        .terminal_panel
                        .manager
                        .create_terminal(Some(name), resolved_shell.as_deref(), resolved_cwd)
                        .id
                        .clone();
                    if let Some(term) = self
                        .view
                        .terminal_panel
                        .manager
                        .terminal_mut(&fallback_id)
                    {
                        term.shell_args = shell_args.to_vec();
                        let _ = term.resize(rows, cols);
                        term.write_output(&format!("[Failed to start PTY: {err}]"));
                    }
                    fallback_id
                }
            };
            self.view.terminal_panel.auto_scroll.insert(id.clone(), true);
            self.view.terminal_panel.is_focused = true;
            self.view.terminal_panel.last_action =
                Some(crate::terminal_panel::TerminalAction::NewTerminal { id: id.clone() });
            id
        } else {
            let id = self.view.terminal_panel.create_terminal_with_args(
                Some(name),
                shell_path,
                shell_args,
                cwd,
            );
            if let Some(ext_st) = ext_state {
                if let (Some(rows), Some(cols)) = (ext_st.rows, ext_st.cols) {
                    if let Some(term) = self.view.terminal_panel.manager.terminal_mut(&id) {
                        let _ = term.resize(rows.max(1), cols.max(1));
                    }
                }
            }
            id
        }
    }

    /// Apply extension terminal creation metadata (`icon_path`, `color`, `location`,
    /// `is_transient`), record the precomputed `effective_env` and `env_revision_at_spawn` on
    /// `TerminalInstance`, and mark the revision synced on `ExtHostTerminalManager`.
    pub(super) fn apply_ext_terminal_creation_metadata(
        &mut self,
        bridge: &Arc<rustcode_ext_host::provider::LanguageFeatureBridge>,
        ext_id: &str,
        local_id: &str,
        ext_state: Option<&rustcode_ext_host::terminal::ExtTerminalState>,
        effective_env: BTreeMap<String, String>,
        env_rev: u64,
    ) {
        if let Some(term) = self.view.terminal_panel.manager.terminal_mut(local_id) {
            term.env_vars = effective_env;
            term.env_revision_at_spawn = env_rev;
        }
        bridge.terminal_manager.mark_env_synced(ext_id, env_rev);

        let Some(state) = ext_state else {
            return;
        };
        if let Some(icon) = &state.icon_path {
            let _ = self
                .view
                .terminal_panel
                .set_terminal_icon(local_id, Some(icon.clone()));
        }
        if let Some(color) = &state.color {
            let _ = self
                .view
                .terminal_panel
                .set_terminal_color(local_id, Some(color.clone()));
        }
        if state
            .location
            .as_deref()
            .is_some_and(|loc| loc.eq_ignore_ascii_case("editor"))
            && self.view.terminal_panel.move_terminal_to_editor(local_id)
        {
            let title = state.name.clone();
            self.ensure_editor_terminal_tab(local_id, &title, true);
        }
        if state.is_transient {
            if let Some(term) = self.view.terminal_panel.manager.terminal_mut(local_id) {
                term.is_transient = true;
                if term.title.is_empty() {
                    term.title = state.name.clone();
                }
            }
        }
    }

    /// Forward OSC 633 shell integration events from all terminals to `ExtHostTerminalManager`.
    pub(super) fn forward_terminal_shell_integration_events(
        &mut self,
        bridge: &Arc<rustcode_ext_host::provider::LanguageFeatureBridge>,
    ) -> bool {
        let local_ids: Vec<String> = self
            .view
            .terminal_panel
            .manager
            .terminals()
            .iter()
            .map(|t| t.id.clone())
            .collect();
        let mut any = false;
        for local_id in local_ids {
            let events = match self.view.terminal_panel.manager.terminal_mut(&local_id) {
                Some(term) => term.drain_shell_integration_events(),
                None => continue,
            };
            if events.is_empty() {
                continue;
            }
            any = true;
            let ext_id = self
                .ext_id_for_local_terminal(&local_id)
                .unwrap_or_else(|| local_id.clone());
            let entry = self
                .terminal_wiring
                .shell_integration_ctx
                .entry(local_id.clone())
                .or_insert_with(|| (None, String::new()));
            for ev in events {
                match ev {
                    ShellIntegrationEvent::Property { name, value }
                        if name.eq_ignore_ascii_case("cwd") =>
                    {
                        entry.0 = Some(value);
                        bridge
                            .terminal_manager
                            .notify_did_change_terminal_shell_integration(
                                &bridge.rpc_bridge,
                                &ext_id,
                                entry.0.as_deref(),
                            );
                    }
                    ShellIntegrationEvent::PromptStart => {
                        bridge
                            .terminal_manager
                            .notify_did_change_terminal_shell_integration(
                                &bridge.rpc_bridge,
                                &ext_id,
                                entry.0.as_deref(),
                            );
                    }
                    ShellIntegrationEvent::CommandLine { command_line } => {
                        entry.1 = command_line;
                    }
                    ShellIntegrationEvent::CommandExecuted => {
                        bridge
                            .terminal_manager
                            .notify_did_start_terminal_shell_execution(
                                &bridge.rpc_bridge,
                                &ext_id,
                                &entry.1,
                                entry.0.as_deref(),
                            );
                    }
                    ShellIntegrationEvent::CommandFinished { exit_code } => {
                        bridge
                            .terminal_manager
                            .notify_did_end_terminal_shell_execution(
                                &bridge.rpc_bridge,
                                &ext_id,
                                &entry.1,
                                exit_code,
                            );
                        entry.1.clear();
                    }
                    ShellIntegrationEvent::CommandStart
                    | ShellIntegrationEvent::ContinuationStart
                    | ShellIntegrationEvent::ContinuationEnd
                    | ShellIntegrationEvent::RightPromptStart
                    | ShellIntegrationEvent::RightPromptEnd
                    | ShellIntegrationEvent::Property { .. } => {}
                }
            }
        }
        any
    }

    /// Drain and handle all pending [`TerminalPanelEvent`]s emitted by `TerminalPanelView`.
    pub fn drain_terminal_panel_events(&mut self) -> bool {
        let events = self.view.terminal_panel.take_pending_events();
        if events.is_empty() {
            return false;
        }
        for ev in events {
            match ev {
                TerminalPanelEvent::CopyToClipboard { text, .. } => {
                    let _ = self.clipboard_backend.write_text(&text);
                }
                TerminalPanelEvent::RequestPaste { terminal_id } => {
                    if let Ok(text) = self.clipboard_backend.read_text() {
                        if !text.is_empty() {
                            if let Some(exec_id) =
                                self.task_exec_id_for_local_terminal(&terminal_id)
                            {
                                let _ = self.task_runner.send_input(&exec_id, text.as_bytes());
                            } else {
                                self.view
                                    .terminal_panel
                                    .manager
                                    .set_active_terminal(&terminal_id);
                                let _ = self.view.terminal_panel.paste_text(&text);
                            }
                        }
                    }
                }
                TerminalPanelEvent::OpenUrl { url } => {
                    let _ = self.open_external_url(&url);
                }
                TerminalPanelEvent::OpenFileLink { path, line, column } => {
                    let cwd = self
                        .view
                        .terminal_panel
                        .manager
                        .active_terminal()
                        .map(|t| t.cwd.clone());
                    let _ = self.open_file_link_at(&path, line, column, cwd.as_deref());
                }
                TerminalPanelEvent::MoveToEditorArea { terminal_id, title } => {
                    self.ensure_editor_terminal_tab(&terminal_id, &title, true);
                    self.sync_focus_context_keys();
                }
                TerminalPanelEvent::MoveToPanel { terminal_id } => {
                    self.close_editor_terminal_tab(&terminal_id);
                    self.view
                        .terminal_panel
                        .manager
                        .set_active_terminal(&terminal_id);
                    self.view.layout.mutate(|l| {
                        l.panel_visible = true;
                        l.set_panel_tab("terminal");
                    });
                    self.view.terminal_panel.is_focused = true;
                    self.view.focused_region = FocusedRegion::Panel;
                    self.sync_focus_context_keys();
                }
                TerminalPanelEvent::ProfileSelected { terminal_id, .. } => {
                    self.view
                        .terminal_panel
                        .manager
                        .set_active_terminal(&terminal_id);
                    self.view.layout.mutate(|l| {
                        l.panel_visible = true;
                        l.set_panel_tab("terminal");
                    });
                    self.view.terminal_panel.is_focused = true;
                    self.view.focused_region = FocusedRegion::Panel;
                    self.sync_focus_context_keys();
                }
                TerminalPanelEvent::QuickFixApplied {
                    terminal_id,
                    command,
                    ..
                } => {
                    self.view
                        .announce_live(format!("Applied terminal quick fix: {command}"));
                    self.view
                        .terminal_panel
                        .manager
                        .set_active_terminal(&terminal_id);
                }
                TerminalPanelEvent::RelaunchForEnv { terminal_id } => {
                    // `relaunch_terminal_with_fresh_env` already relaunched the terminal before
                    // pushing this event; sync revision metadata on `ExtHostTerminalManager`.
                    if let Some(ext_id) = self.ext_id_for_local_terminal(&terminal_id) {
                        if let Some(bridge) = &self.language_bridge {
                            let rev = bridge.env_var_manager().revision();
                            bridge.terminal_manager.mark_env_synced(&ext_id, rev);
                        }
                    }
                    self.view
                        .announce_live("Relaunched terminal with updated environment");
                }
                TerminalPanelEvent::TerminalRenamed { terminal_id, title } => {
                    let uri = editor_uri_for_terminal(&terminal_id);
                    for group in &mut self.view.editor_area.model.groups {
                        for tab in &mut group.tabs {
                            if tab.uri == uri {
                                tab.title = title.clone();
                            }
                        }
                    }
                    if let Some(ext_id) = self.ext_id_for_local_terminal(&terminal_id) {
                        if let Some(bridge) = &self.language_bridge {
                            let _ = bridge.terminal_manager.handle_rpc_call(
                                "window.changeTerminalPtyName",
                                &serde_json::json!({ "id": ext_id, "name": title }),
                            );
                        }
                    }
                }
                TerminalPanelEvent::TerminalAppearanceChanged {
                    terminal_id,
                    icon,
                    color,
                } => {
                    if let Some(ext_id) = self.ext_id_for_local_terminal(&terminal_id) {
                        if let Some(bridge) = &self.language_bridge {
                            let _ = bridge.terminal_manager.handle_rpc_call(
                                "window.setTerminalAppearance",
                                &serde_json::json!({
                                    "id": ext_id,
                                    "iconPath": icon,
                                    "color": color,
                                }),
                            );
                        }
                    }
                }
                TerminalPanelEvent::SessionSaved { session_count, .. } => {
                    self.view.announce_live(format!(
                        "Saved {session_count} terminal session(s)"
                    ));
                }
                TerminalPanelEvent::SessionRestored {
                    restored_count,
                    reattached_live_count,
                } => {
                    self.sync_editor_terminal_tabs();
                    self.view.announce_live(format!(
                        "Restored {restored_count} terminal session(s) ({reattached_live_count} live)"
                    ));
                }
            }
        }
        true
    }

    /// Execute built-in terminal wiring commands (`moveToEditor`, `moveToTerminalPanel`,
    /// `createTerminalEditor`, `relaunch`, `openFind`). Returns `true` if handled.
    pub(super) fn handle_terminal_wiring_command(&mut self, command_id: &str) -> bool {
        match command_id {
            "workbench.action.terminal.moveToEditor" => {
                if let Some(tid) = self
                    .view
                    .terminal_panel
                    .manager
                    .active_terminal()
                    .map(|t| t.id.clone())
                {
                    if self.view.terminal_panel.move_terminal_to_editor(&tid) {
                        self.drain_terminal_panel_events();
                        self.sync_editor_terminal_tabs();
                    }
                }
                true
            }
            "workbench.action.terminal.moveToTerminalPanel" => {
                let tid = self
                    .view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .and_then(|t| terminal_id_from_editor_uri(&t.uri))
                    .map(str::to_string);
                if let Some(tid) = tid {
                    if self.view.terminal_panel.move_terminal_to_panel(&tid) {
                        self.drain_terminal_panel_events();
                        self.sync_editor_terminal_tabs();
                    }
                }
                true
            }
            "workbench.action.terminal.createTerminalEditor" => {
                self.sync_terminal_pty_mode();
                let cwd = self.view.terminal_panel.default_cwd.clone();
                let tid = self
                    .view
                    .terminal_panel
                    .create_editor_terminal(None, None, cwd);
                let title = self
                    .view
                    .terminal_panel
                    .manager
                    .terminal(&tid)
                    .map(|t| t.title.clone())
                    .unwrap_or_else(|| "Terminal".to_string());
                self.ensure_editor_terminal_tab(&tid, &title, true);
                self.drain_terminal_panel_events();
                true
            }
            "workbench.action.terminal.relaunch" => {
                if let Some(tid) = self
                    .view
                    .terminal_panel
                    .manager
                    .active_terminal()
                    .map(|t| t.id.clone())
                {
                    let _ = self
                        .view
                        .terminal_panel
                        .relaunch_terminal_with_fresh_env(&tid);
                    self.drain_terminal_panel_events();
                }
                true
            }
            "workbench.action.terminal.focusFind" => {
                self.view.layout.mutate(|l| {
                    l.panel_visible = true;
                    l.set_panel_tab("terminal");
                });
                self.view.terminal_panel.open_find(None);
                self.view.terminal_panel.is_focused = true;
                self.view.focused_region = FocusedRegion::Panel;
                true
            }
            "workbench.action.terminal.toggleTabsVisibility" => {
                let _ = self.view.terminal_panel.toggle_tabs_sidebar();
                true
            }
            "workbench.action.reloadWindow" => {
                let _ = self.save_terminal_sessions_for_reload();
                let _ = self.save_webview_states();
                self.pending_ext_host_restart_request = true;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::{InputEvent, KeyCode, KeyEvent, Rect};

    #[test]
    fn default_commands_to_skip_shell_is_sorted_unique_and_matches_upstream_count() {
        assert_eq!(DEFAULT_COMMANDS_TO_SKIP_SHELL.len(), 182);
        for pair in DEFAULT_COMMANDS_TO_SKIP_SHELL.windows(2) {
            assert!(
                pair[0] < pair[1],
                "DEFAULT_COMMANDS_TO_SKIP_SHELL must be strictly sorted and deduplicated: {:?} >= {:?}",
                pair[0],
                pair[1]
            );
        }
        for &cmd in DEFAULT_COMMANDS_TO_SKIP_SHELL {
            assert!(
                !cmd.is_empty() && cmd.trim() == cmd,
                "invalid whitespace in skip-shell command: {cmd:?}"
            );
            assert!(
                is_default_command_to_skip_shell(cmd),
                "binary_search failed to locate {cmd:?}"
            );
        }
    }

    #[test]
    fn removed_shell_bound_commands_pass_through_to_shell_by_default() {
        let state = TerminalWiringState::default();
        for cmd in [
            "editor.action.accessibleView",
            "notifications.clearAll",
            "notifications.focusFirstToast",
            "notifications.focusLastToast",
            "notifications.focusList",
            "notifications.showList",
            "notifications.toggleList",
            "workbench.action.clearCommandHistory",
            "workbench.action.closePanel",
            "workbench.action.closeSidebar",
            "workbench.action.closeWindow",
            "workbench.action.findInFiles",
            "workbench.action.focusAboveGroup",
            "workbench.action.focusBelowGroup",
            "workbench.action.focusLeftGroup",
            "workbench.action.focusNextGroup",
            "workbench.action.focusPanel",
            "workbench.action.focusPreviousGroup",
            "workbench.action.focusRightGroup",
            "workbench.action.focusSideBar",
            "workbench.action.navigateBack",
            "workbench.action.navigateForward",
            "workbench.action.newWindow",
            "workbench.action.openEditorAtIndex1",
            "workbench.action.openEditorAtIndex2",
            "workbench.action.openEditorAtIndex3",
            "workbench.action.openEditorAtIndex4",
            "workbench.action.openEditorAtIndex5",
            "workbench.action.openEditorAtIndex6",
            "workbench.action.openEditorAtIndex7",
            "workbench.action.openEditorAtIndex8",
            "workbench.action.openEditorAtIndex9",
            "workbench.action.openGlobalKeybindings",
            "workbench.action.openSettings",
            "workbench.action.openSettings2",
            "workbench.action.output.toggleOutput",
            "workbench.action.positionPanelBottom",
            "workbench.action.positionPanelLeft",
            "workbench.action.positionPanelRight",
            "workbench.action.positionPanelTop",
            "workbench.action.quickOpenNavigateNextInEditorPicker",
            "workbench.action.quickOpenNavigateNextInTerminalPicker",
            "workbench.action.quickOpenNavigateNextInViewPicker",
            "workbench.action.quickOpenNavigatePreviousInEditorPicker",
            "workbench.action.quickOpenNavigatePreviousInTerminalPicker",
            "workbench.action.quickOpenNavigatePreviousInViewPicker",
            "workbench.action.quit",
            "workbench.action.reloadWindow",
            "workbench.action.reopenClosedEditor",
            "workbench.action.replaceInFiles",
            "workbench.action.terminal.createTerminalEditor",
            "workbench.action.terminal.focusTabs",
            "workbench.action.terminal.killActiveTab",
            "workbench.action.terminal.killAll",
            "workbench.action.terminal.moveIntoNewWindow",
            "workbench.action.terminal.newLocal",
            "workbench.action.terminal.newWithCwd",
            "workbench.action.terminal.openDetectedLink",
            "workbench.action.terminal.relaunch",
            "workbench.action.terminal.rename",
            "workbench.action.terminal.renameWithArg",
            "workbench.action.terminal.selectDefaultProfile",
            "workbench.action.terminal.showQuickFixes",
            "workbench.action.terminal.switchTerminal",
            "workbench.action.terminal.toggleTabsVisibility",
            "workbench.action.toggleAuxiliaryBar",
            "workbench.action.toggleDevTools",
            "workbench.action.toggleZenMode",
            "workbench.actions.view.problems",
            "workbench.debug.action.toggleRepl",
            "workbench.view.debug",
            "workbench.view.explorer",
            "workbench.view.extensions",
            "workbench.view.scm",
            "workbench.view.search",
        ] {
            assert!(
                !is_default_command_to_skip_shell(cmd) && !state.should_skip_shell(cmd),
                "{cmd} must pass through to the shell by default"
            );
        }
    }

    #[test]
    fn added_upstream_commands_and_terminal_contribs_skip_shell_by_default() {
        let state = TerminalWiringState::default();
        for cmd in [
            // Core workbench & accessibility additions
            "editor.action.accessibilityHelp",
            "editor.action.toggleTabFocusMode",
            "notification.acceptPrimaryAction",
            "notifications.hideList",
            "notifications.hideToasts",
            "runCommands",
            "workbench.action.firstEditorInGroup",
            "workbench.action.quickOpenView",
            "workbench.action.tasks.rerunForActiveTerminal",
            "workbench.action.tasks.showLog",
            // Terminal word/line edit, copy, signal, paste, window, voice, hover additions
            "workbench.action.terminal.copyAndClearSelection",
            "workbench.action.terminal.copyLastCommandAndLastCommandOutput",
            "workbench.action.terminal.copyLastCommandOutput",
            "workbench.action.terminal.deleteToLineStart",
            "workbench.action.terminal.deleteWordLeft",
            "workbench.action.terminal.deleteWordRight",
            "workbench.action.terminal.focusHover",
            "workbench.action.terminal.moveToLineEnd",
            "workbench.action.terminal.moveToLineStart",
            "workbench.action.terminal.newInNewWindow",
            "workbench.action.terminal.pastePwsh",
            "workbench.action.terminal.sendSignal",
            "workbench.action.terminal.stopVoice",
            // terminalContrib/accessibility (1)
            "workbench.action.terminal.focusAccessibleBuffer",
            // terminalContrib/find (8)
            "workbench.action.terminal.focusFind",
            "workbench.action.terminal.hideFind",
            "workbench.action.terminal.findNext",
            "workbench.action.terminal.findPrevious",
            "workbench.action.terminal.toggleFindRegex",
            "workbench.action.terminal.toggleFindWholeWord",
            "workbench.action.terminal.toggleFindCaseSensitive",
            "workbench.action.terminal.searchWorkspace",
            // terminalContrib/history (2)
            "workbench.action.terminal.goToRecentDirectory",
            "workbench.action.terminal.runRecentCommand",
            // terminalContrib/suggest (10)
            "workbench.action.terminal.acceptSelectedSuggestion",
            "workbench.action.terminal.acceptSelectedSuggestionEnter",
            "workbench.action.terminal.hideSuggestWidget",
            "workbench.action.terminal.selectNextPageSuggestion",
            "workbench.action.terminal.selectNextSuggestion",
            "workbench.action.terminal.selectPrevPageSuggestion",
            "workbench.action.terminal.selectPrevSuggestion",
            "workbench.action.terminal.suggestToggleDetails",
            "workbench.action.terminal.suggestToggleDetailsFocus",
            "workbench.action.terminal.triggerSuggest",
            // Terminal chat & Agents/Sessions window commands
            "workbench.action.terminal.chat.cancel",
            "workbench.action.terminal.chat.close",
            "workbench.action.terminal.chat.discard",
            "workbench.action.terminal.chat.feedbackHelpful",
            "workbench.action.terminal.chat.feedbackReportIssue",
            "workbench.action.terminal.chat.feedbackUnhelpful",
            "workbench.action.terminal.chat.insertCommand",
            "workbench.action.terminal.chat.makeRequest",
            "workbench.action.terminal.chat.runCommand",
            "workbench.action.terminal.chat.start",
            "workbench.action.terminal.chat.viewInChat",
            "sessions.focusActiveSession",
            "sessions.focusSessionInGrid1",
            "sessions.focusSessionInGrid9",
            "sessions.goBack",
            "sessions.goForward",
            "sessionsViewPane.navigateNextSession",
            "sessionsViewPane.navigatePreviousSession",
            "workbench.action.agentToggleSidePanel",
            "workbench.action.chatWindow.toggleTerminal",
        ] {
            assert!(
                is_default_command_to_skip_shell(cmd) && state.should_skip_shell(cmd),
                "{cmd} must skip the shell by default"
            );
        }
    }

    #[test]
    fn terminal_dispatch_passes_removed_keys_and_intercepts_added_skip_shell_commands() {
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let mut win = WorkbenchWindow::default();
        // Register unguarded user bindings so the skip-shell table itself decides routing.
        win.keybindings
            .load_user_keybindings_json(
                r#"[
                  {"key":"alt+left","command":"workbench.action.navigateBack"},
                  {"key":"alt+right","command":"workbench.action.navigateForward"},
                  {"key":"alt+1","command":"workbench.action.openEditorAtIndex1"},
                  {"key":"ctrl+shift+f","command":"workbench.action.findInFiles"},
                  {"key":"ctrl+shift+e","command":"workbench.view.explorer"},
                  {"key":"ctrl+e z","command":"workbench.action.toggleZenMode"},
                  {"key":"ctrl+m","command":"editor.action.toggleTabFocusMode"},
                  {"key":"ctrl+shift+a","command":"workbench.action.firstEditorInGroup"},
                  {"key":"ctrl+q","command":"workbench.action.quickOpenView"}
                ]"#,
            )
            .unwrap();

        win.open_file("file:///first.rs", "first.rs", "fn first() {}", false);
        win.open_file("file:///second.rs", "second.rs", "fn second() {}", false);
        let initial_sidebar_view = win.view.layout.active_sidebar_view.clone();

        let (tid, pty) = win.view.terminal_panel.create_extension_pty_terminal(
            "ext-skiplist",
            "bash",
            Some(24),
            Some(80),
        );
        win.view.terminal_panel.manager.set_active_terminal(&tid);
        win.view.terminal_panel.is_focused = true;
        win.view.layout.mutate(|l| {
            l.panel_visible = true;
            l.set_panel_tab("terminal");
        });
        win.view.focused_region = FocusedRegion::Panel;

        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::none()
        };

        // Removed entries pass straight through to the PTY instead of firing workbench commands.
        for (key, mods, expected, label) in [
            (KeyCode::ArrowLeft, alt, "\x1b[1;3D", "Alt+Left"),
            (KeyCode::ArrowRight, alt, "\x1b[1;3C", "Alt+Right"),
            (KeyCode::Char('1'), alt, "\x1b1", "Alt+1"),
            (KeyCode::Char('f'), ctrl_shift, "\x06", "Ctrl+Shift+F"),
            (KeyCode::Char('e'), ctrl_shift, "\x05", "Ctrl+Shift+E"),
        ] {
            win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(key, mods)), bounds);
            assert_eq!(
                pty.drain_input().concat(),
                expected,
                "{label} should pass through to the shell"
            );
        }
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///second.rs"
        );
        assert_eq!(win.view.focused_region, FocusedRegion::Panel);
        assert_eq!(win.view.layout.active_sidebar_view, initial_sidebar_view);

        // Chord prefixes ignore `commandsToSkipShell` (only `allowChords` lets them through, as in
        // VS Code): a prefix leading to removed `toggleZenMode` is still held, and Escape ends it
        // without reaching the PTY.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('e'), ctrl)),
            bounds,
        );
        assert!(!win.keybindings.pending_chord_sequence().is_empty());
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(win.keybindings.pending_chord_sequence().is_empty());
        assert!(!win.view.layout.zen_mode);
        assert!(pty.drain_input().is_empty());

        // Added skip-shell commands intercept keybindings and do not leak bytes to the PTY.
        assert!(!win.tab_focus_mode);
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('m'), ctrl)),
            bounds,
        );
        assert!(win.tab_focus_mode);
        assert!(pty.drain_input().is_empty());

        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('a'), ctrl_shift)),
            bounds,
        );
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///first.rs"
        );
        assert!(pty.drain_input().is_empty());

        win.view.focused_region = FocusedRegion::Panel;
        win.view.terminal_panel.is_focused = true;
        assert!(!win.view.is_command_palette_open);
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('q'), ctrl)),
            bounds,
        );
        assert!(win.view.is_command_palette_open);
        assert!(pty.drain_input().is_empty());
    }

    #[test]
    fn default_settings_start_the_default_profile_shell() {
        // No built-in `terminal.integrated.shell.<os>` value may override the default profile,
        // or new terminals would open a different shell than the list marks "(default)".
        let mut win = WorkbenchWindow::default();
        win.sync_configuration();
        assert_eq!(win.view.terminal_panel.default_shell, None);
        let default = win.view.terminal_panel.default_profile().cloned();
        let (shell, args) = win.view.terminal_panel.default_shell_launch();
        assert_eq!(shell, default.as_ref().map(|p| p.path.clone()));
        assert_eq!(win.task_runner.configured_shell, shell);
        assert_eq!(args, default.map(|p| p.args).unwrap_or_default());
    }

    #[test]
    fn escape_closes_the_terminal_shell_list_wherever_focus_is() {
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let mut win = WorkbenchWindow::default();
        win.view.terminal_panel.profile_dropdown.open = true;
        win.view.focused_region = FocusedRegion::Editor;
        let escape = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
        assert_eq!(
            win.dispatch_event(&escape, bounds),
            rustcode_platform::render::EventResult::Consumed
        );
        assert!(!win.view.terminal_panel.profile_dropdown.open);
    }
}
