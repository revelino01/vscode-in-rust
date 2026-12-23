//! VS Code workbench, editor, debug, terminal, SCM, timeline, and menu commands
//! closing the parity audit against VS Code 1.149.
//!
//! Group and tab navigation semantics follow VS Code's
//! `src/vs/workbench/browser/parts/editor/editorCommands.ts`.

use super::*;
use crate::debug::DebugExtendedAction;
use crate::editor_area::{EditorLayoutPreset, GroupDirection, MoveEditorTarget};
use crate::layout::ViewLocation;
use crate::navigation::NavLocation;
use crate::quickinput::QuickInputMode;
use rustcode_editor::diff::{compute_line_hunks, split_diff_lines};
use rustcode_editor::EditorView;
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::render::{KeyCode, KeyEvent, Point};
use rustcode_platform::storage::MementoScope;
use rustcode_protocols::dap::SourceBreakpoint;
use rustcode_protocols::git::{GitGutterChange, GitGutterChangeKind};
use rustcode_protocols::lsp::{emmet_html_abbreviation_start, expand_emmet_css, expand_emmet_html};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const DOCUMENTATION_URL: &str = "https://code.visualstudio.com/docs";
const TIPS_AND_TRICKS_URL: &str = "https://code.visualstudio.com/docs/getstarted/tips-and-tricks";
#[cfg(target_os = "macos")]
const KEYBINDINGS_REFERENCE_URL: &str =
    "https://code.visualstudio.com/shortcuts/keyboard-shortcuts-macos.pdf";
#[cfg(all(unix, not(target_os = "macos")))]
const KEYBINDINGS_REFERENCE_URL: &str =
    "https://code.visualstudio.com/shortcuts/keyboard-shortcuts-linux.pdf";
#[cfg(windows)]
const KEYBINDINGS_REFERENCE_URL: &str =
    "https://code.visualstudio.com/shortcuts/keyboard-shortcuts-windows.pdf";
const CLEARED_RECENT_EXT_ID: &str = "workbench";
const CLEARED_RECENT_KEY: &str = "clearedRecentWorkspaces";
const PROCESS_EXPLORER_URI: &str = "rustcode://process-explorer";
const DEVTOOLS_URI: &str = "rustcode://devtools";
pub(super) const GIT_CLEAN_ALL_CONFIRM_ID: &str = "builtin:git.cleanAllConfirm";

/// Return 1-based inclusive line ranges covering every selection in `editor`
/// (excluding a trailing line when a multi-line selection ends at column 0).
fn selected_line_ranges(editor: &EditorView) -> Vec<(usize, usize)> {
    editor
        .cursor_state
        .selections
        .iter()
        .map(|sel| {
            let start = sel.start();
            let end = sel.end();
            let end_zero = if end.line > start.line && end.column == 0 {
                end.line - 1
            } else {
                end.line
            };
            (start.line + 1, end_zero + 1)
        })
        .collect()
}

/// Compute structured gutter changes between a base document (index/`HEAD`) and working text.
fn gutter_changes_from_texts(base: &str, working: &str) -> Vec<GitGutterChange> {
    let orig_lines: Vec<&str> = split_diff_lines(base)
        .into_iter()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mod_lines: Vec<&str> = split_diff_lines(working)
        .into_iter()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut changes = Vec::new();
    for h in compute_line_hunks(&orig_lines, &mod_lines) {
        let orig_len = h.orig_end.saturating_sub(h.orig_start);
        let mod_len = h.mod_end.saturating_sub(h.mod_start);
        let (kind, start_line, end_line) = match (orig_len > 0, mod_len > 0) {
            (false, false) => continue,
            (false, true) => (GitGutterChangeKind::Added, h.mod_start + 1, h.mod_end),
            (true, false) => (GitGutterChangeKind::Deleted, h.mod_start, h.mod_start),
            (true, true) => (GitGutterChangeKind::Modified, h.mod_start + 1, h.mod_end),
        };
        changes.push(GitGutterChange {
            kind,
            start_line,
            end_line,
            old_start_line: if orig_len > 0 {
                h.orig_start + 1
            } else {
                h.orig_start.max(1)
            },
            old_lines: orig_lines[h.orig_start..h.orig_end]
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            new_lines: mod_lines[h.mod_start..h.mod_end]
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        });
    }
    changes
}

/// Revert only the gutter changes intersecting `selected_ranges` (1-based inclusive),
/// splicing from bottom to top so earlier line indices remain valid.
/// When `working_text` is empty (full-file deletion), `base_hint` preserves the original
/// line ending style and trailing newline when provided.
fn revert_selected_gutter_changes_in_text(
    working_text: &str,
    changes: &[GitGutterChange],
    selected_ranges: &[(usize, usize)],
    base_hint: Option<&str>,
) -> Option<String> {
    if changes.is_empty() || selected_ranges.is_empty() {
        return None;
    }
    let mut matching: Vec<&GitGutterChange> = changes
        .iter()
        .filter(|c| {
            selected_ranges.iter().any(|&(s, e)| match c.kind {
                GitGutterChangeKind::Deleted => {
                    (s.saturating_sub(1)..=e).contains(&c.start_line)
                }
                GitGutterChangeKind::Added | GitGutterChangeKind::Modified => {
                    c.start_line <= e && c.end_line >= s
                }
            })
        })
        .collect();
    if matching.is_empty() {
        return None;
    }
    matching.sort_by(|a, b| {
        (
            b.start_line,
            matches!(b.kind, GitGutterChangeKind::Deleted),
            b.end_line,
        )
            .cmp(&(
                a.start_line,
                matches!(a.kind, GitGutterChangeKind::Deleted),
                a.end_line,
            ))
    });

    let eol = if working_text.contains("\r\n")
        || (working_text.is_empty() && base_hint.is_some_and(|b| b.contains("\r\n")))
    {
        "\r\n"
    } else {
        "\n"
    };
    let trailing_nl = working_text.ends_with('\n')
        || (working_text.is_empty() && base_hint.is_some_and(|b| b.ends_with('\n')));
    let mut lines: Vec<String> = if working_text.is_empty() {
        Vec::new()
    } else {
        let mut v: Vec<String> = working_text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
            .collect();
        if trailing_nl && v.last().is_some_and(String::is_empty) {
            v.pop();
        }
        v
    };

    for change in matching {
        match change.kind {
            GitGutterChangeKind::Deleted => {
                let insert_at = change.start_line.min(lines.len());
                lines.splice(insert_at..insert_at, change.old_lines.iter().cloned());
            }
            GitGutterChangeKind::Added => {
                let s = change.start_line.saturating_sub(1).min(lines.len());
                let e = change.end_line.min(lines.len()).max(s);
                lines.drain(s..e);
            }
            GitGutterChangeKind::Modified => {
                let s = change.start_line.saturating_sub(1).min(lines.len());
                let e = change.end_line.min(lines.len()).max(s);
                lines.splice(s..e, change.old_lines.iter().cloned());
            }
        }
    }

    let mut out = lines.join(eol);
    if trailing_nl && !out.is_empty() {
        out.push_str(eol);
    }
    (out != working_text).then_some(out)
}

/// Palette titles of all commands handled in this module.
pub(super) fn parity_command_title(command_id: &str) -> Option<&'static str> {
    Some(match command_id {
        // Menu commands (File, Selection, Run)
        "workbench.profiles.actions.newWindowWithProfile" => "New Window with Profile...",
        "workbench.action.duplicateWorkspaceInNewWindow" => "Duplicate As Workspace in New Window",
        "workbench.action.toggleMultiCursorModifier" => "Toggle Multi-Cursor Modifier",
        "editor.action.toggleColumnSelection" => "Toggle Column Selection Mode",
        "debug.installAdditionalDebuggers" => "Debug: Install Additional Debuggers...",
        // Editor groups & directional focus
        "workbench.action.focusThirdEditorGroup" => "View: Focus Third Editor Group",
        "workbench.action.focusFourthEditorGroup" => "View: Focus Fourth Editor Group",
        "workbench.action.focusFifthEditorGroup" => "View: Focus Fifth Editor Group",
        "workbench.action.focusSixthEditorGroup" => "View: Focus Sixth Editor Group",
        "workbench.action.focusSeventhEditorGroup" => "View: Focus Seventh Editor Group",
        "workbench.action.focusEighthEditorGroup" => "View: Focus Eighth Editor Group",
        "workbench.action.focusLastEditorGroup" => "View: Focus Last Editor Group",
        "workbench.action.focusLeftGroup" => "View: Focus Left Editor Group",
        "workbench.action.focusRightGroup" => "View: Focus Right Editor Group",
        "workbench.action.focusAboveGroup" | "workbench.action.focusUpGroup" => {
            "View: Focus Editor Group Above"
        }
        "workbench.action.focusBelowGroup" | "workbench.action.focusDownGroup" => {
            "View: Focus Editor Group Below"
        }
        // Tab index, cycle, move, picker & workbench parts
        "workbench.action.openEditorAtIndex1" => "View: Open First Editor in Group",
        "workbench.action.openEditorAtIndex2" => "View: Open Second Editor in Group",
        "workbench.action.openEditorAtIndex3" => "View: Open Third Editor in Group",
        "workbench.action.openEditorAtIndex4" => "View: Open Fourth Editor in Group",
        "workbench.action.openEditorAtIndex5" => "View: Open Fifth Editor in Group",
        "workbench.action.openEditorAtIndex6" => "View: Open Sixth Editor in Group",
        "workbench.action.openEditorAtIndex7" => "View: Open Seventh Editor in Group",
        "workbench.action.openEditorAtIndex8" => "View: Open Eighth Editor in Group",
        "workbench.action.openEditorAtIndex9" => "View: Open Ninth Editor in Group",
        "workbench.action.firstEditorInGroup" => "View: Open First Editor in Group",
        "workbench.action.lastEditorInGroup" => "View: Open Last Editor in Group",
        "workbench.action.nextEditorInGroup" => "View: Open Next Editor in Group",
        "workbench.action.previousEditorInGroup" => "View: Open Previous Editor in Group",
        "workbench.action.moveEditorLeftInGroup" => "View: Move Editor Left",
        "workbench.action.moveEditorRightInGroup" => "View: Move Editor Right",
        "workbench.action.moveEditorToNextGroup" => "View: Move Editor into Next Group",
        "workbench.action.moveEditorToPreviousGroup" => "View: Move Editor into Previous Group",
        "workbench.action.moveEditorToFirstGroup" => "View: Move Editor into First Group",
        "workbench.action.moveEditorToLastGroup" => "View: Move Editor into Last Group",
        "workbench.action.moveEditorToLeftGroup" => "View: Move Editor into Left Group",
        "workbench.action.moveEditorToRightGroup" => "View: Move Editor into Right Group",
        "workbench.action.moveEditorToAboveGroup" => "View: Move Editor into Group Above",
        "workbench.action.moveEditorToBelowGroup" => "View: Move Editor into Group Below",
        "workbench.action.closeGroup" => "View: Close Editor Group",
        "workbench.action.closeAllGroups" => "View: Close All Editor Groups",
        "workbench.action.closeEditorsToTheRight" => "View: Close Editors to the Right in Group",
        "workbench.action.toggleMaximizeEditorGroup" => "View: Toggle Maximize Editor Group",
        "workbench.action.evenEditorWidths" => "View: Reset Editor Group Sizes",
        "workbench.action.toggleEditorGroupLayout" => "View: Toggle Editor Group Layout",
        "workbench.action.moveActiveEditorGroupLeft" => "View: Move Editor Group Left",
        "workbench.action.moveActiveEditorGroupRight" => "View: Move Editor Group Right",
        "workbench.action.moveActiveEditorGroupUp" => "View: Move Editor Group Up",
        "workbench.action.moveActiveEditorGroupDown" => "View: Move Editor Group Down",
        "workbench.action.keepEditor" => "View: Keep Editor",
        "workbench.action.quickOpenLeastRecentlyUsedEditorInGroup" => {
            "View: Quick Open Least Recently Used Editor in Group"
        }
        "workbench.action.quickOpenNavigateNextInEditorPicker" => {
            "View: Navigate Next in Editor Picker"
        }
        "workbench.action.quickOpenNavigatePreviousInEditorPicker" => {
            "View: Navigate Previous in Editor Picker"
        }
        "workbench.action.showAllEditors" => "View: Show All Editors By Appearance",
        "workbench.action.focusNextPart" => "View: Focus Next Part",
        "workbench.action.focusPreviousPart" => "View: Focus Previous Part",
        // Splits & editor layouts
        "workbench.action.splitEditorRight" => "View: Split Editor Right",
        "workbench.action.splitEditorLeft" => "View: Split Editor Left",
        "workbench.action.splitEditorUp" => "View: Split Editor Up",
        "workbench.action.splitEditorOrthogonal" => "View: Split Editor Orthogonal",
        "workbench.action.editorLayoutSingle" => "View: Single Column Editor Layout",
        "workbench.action.editorLayoutTwoColumns" => "View: Two Columns Editor Layout",
        "workbench.action.editorLayoutThreeColumns" => "View: Three Columns Editor Layout",
        "workbench.action.editorLayoutTwoRows" => "View: Two Rows Editor Layout",
        "workbench.action.editorLayoutTwoByTwoGrid" => "View: Grid Editor Layout (2x2)",
        // Editor editing, selection, highlights, LSP & navigation
        "editor.action.clipboardCopyAction" => "Copy",
        "editor.action.clipboardCutAction" => "Cut",
        "editor.action.clipboardPasteAction" => "Paste",
        "editor.action.selectAll" => "Select All",
        "editor.action.duplicateSelection" => "Duplicate Selection",
        "editor.action.addSelectionToPreviousFindMatch" => {
            "Add Selection To Previous Find Match"
        }
        "editor.action.nextSelectionMatchFindAction" => "Find Next Selection",
        "editor.action.previousSelectionMatchFindAction" => "Find Previous Selection",
        "editor.action.showContextMenu" => "Show Editor Context Menu",
        "editor.action.inPlaceReplace.up" => "Replace with Previous Value",
        "editor.action.inPlaceReplace.down" => "Replace with Next Value",
        "editor.action.setSelectionAnchor" => "Set Selection Anchor",
        "editor.action.selectFromAnchorToCursor" => "Select from Anchor to Cursor",
        "editor.action.cancelSelectionAnchor" => "Cancel Selection Anchor",
        "editor.action.goToSelectionAnchor" => "Go to Selection Anchor",
        "editor.action.changeAll" => "Change All Occurrences",
        "editor.action.refactor" => "Refactor...",
        "editor.action.sourceAction" => "Source Action...",
        "editor.action.organizeImports" => "Organize Imports",
        "editor.action.wordHighlight.next" => "Go to Next Symbol Highlight",
        "editor.action.wordHighlight.prev" => "Go to Previous Symbol Highlight",
        "editor.action.accessibleDiffViewer.next" => {
            "Accessible Diff Viewer: Go to Next Difference"
        }
        "editor.action.accessibleDiffViewer.prev" => {
            "Accessible Diff Viewer: Go to Previous Difference"
        }
        "editor.action.toggleTabFocusMode" => "Toggle Tab Key Moves Focus",
        "editor.toggleFold" => "Toggle Fold",
        "editor.toggleFoldRecursively" => "Toggle Fold Recursively",
        "editor.foldAllExcept" => "Fold All Regions Except Selected",
        "editor.unfoldAllExcept" => "Unfold All Regions Except Selected",
        "editor.action.showHover" => "Show or Focus Hover",
        "editor.action.revealDeclaration" => "Go to Declaration",
        "editor.action.revealDefinitionAside" => "Open Definition to the Side",
        "editor.emmet.action.expandAbbreviation" => "Emmet: Expand Abbreviation",
        "workbench.action.editor.nextChange" => "Go to Next Change",
        "workbench.action.editor.previousChange" => "Go to Previous Change",
        "workbench.action.navigateToLastEditLocation" => "Go to Last Edit Location",
        // File, Explorer, View & Help
        "workbench.action.files.saveAll" | "saveAll" => "File: Save All",
        "workbench.action.files.saveWithoutFormatting" => "File: Save without Formatting",
        "workbench.action.closeFolder" => "File: Close Folder",
        "workbench.action.closeWindow" => "Close Window",
        "workbench.action.clearRecentFiles" => "File: Clear Recently Opened...",
        "copyFilePath" | "workbench.action.copyPath" => "File: Copy Path of Active File",
        "copyRelativeFilePath" => "File: Copy Relative Path of Active File",
        "workbench.action.files.copyPathOfActiveFile" => "File: Copy Path of Active File",
        "revealFileInOS" | "workbench.action.files.revealActiveFileInWindows" => {
            "File: Reveal Active File in File Explorer"
        }
        "revealInExplorer" | "workbench.files.action.showActiveFileInExplorer" => {
            "File: Reveal Active File in Explorer View"
        }
        "workbench.files.action.refreshFilesExplorer" => "File: Refresh Explorer",
        "workbench.files.action.collapseExplorerFolders" => "File: Collapse Folders in Explorer",
        "workbench.files.action.focusOpenEditorsView" => "File: Focus on Open Editors View",
        "workbench.action.search.toggleQueryDetails" => "Search: Toggle Query Details",
        "workbench.action.closePanel" => "View: Hide Panel",
        "workbench.actions.view.problems" => "View: Toggle Problems",
        "workbench.debug.action.toggleRepl" => "View: Toggle Debug Console",
        "workbench.action.toggleStatusbarVisibility" => "View: Toggle Status Bar Visibility",
        "breadcrumbs.toggle" => "View: Toggle Breadcrumbs",
        "breadcrumbs.toggleToOn" => "View: Enable Breadcrumbs",
        "editor.action.toggleStickyScroll" => "View: Toggle Editor Sticky Scroll",
        "workbench.action.toggleAutoSave" | "file.autoSave" => "File: Toggle Auto Save",
        "workbench.action.openView" => "View: Open View...",
        "workbench.action.openWalkthrough" => "Welcome: Open Walkthrough...",
        "welcome.showNewFileEntries" => "Create: New File...",
        "update.showCurrentReleaseNotes" => "Show Release Notes",
        "workbench.action.openDocumentationUrl" => "Help: Documentation",
        "workbench.action.openTipsAndTricksUrl" => "Help: Tips and Tricks",
        "workbench.action.keybindingsReference" => "Help: Keyboard Shortcuts Reference",
        "workbench.action.showAboutDialog" => "Help: About",
        "workbench.action.openProcessExplorer" => "Developer: Open Process Explorer",
        "workbench.action.toggleDevTools" => "Developer: Toggle Developer Tools",
        // Activity bar account / sync / trust commands
        "workbench.userDataSync.actions.turnOn" => "Settings Sync: Turn On...",
        "workbench.editSessions.actions.turnOn" => "Cloud Changes: Turn on Cloud Changes...",
        "workbench.action.manageTrustedDomain" => "Manage Trusted Domains",
        // Debug, breakpoints, watch, variables & call stack
        "editor.debug.action.toggleBreakpoint" => "Debug: Toggle Breakpoint",
        "editor.debug.action.conditionalBreakpoint" => "Debug: Add Conditional Breakpoint...",
        "editor.debug.action.toggleInlineBreakpoint" => "Debug: Inline Breakpoint",
        "editor.debug.action.addLogPoint" => "Debug: Add Logpoint...",
        "workbench.debug.viewlet.action.addFunctionBreakpointAction" => {
            "Debug: Add Function Breakpoint..."
        }
        "workbench.debug.viewlet.action.enableAllBreakpoints" => "Debug: Enable All Breakpoints",
        "workbench.debug.viewlet.action.disableAllBreakpoints" => "Debug: Disable All Breakpoints",
        "workbench.debug.viewlet.action.removeAllBreakpoints" => "Debug: Remove All Breakpoints",
        "workbench.action.debug.configure" => "Debug: Open 'launch.json'",
        "debug.addConfiguration" => "Debug: Add Configuration...",
        "workbench.action.debug.run" => "Debug: Start Without Debugging",
        "debug.copyStackTrace" => "Debug: Copy Call Stack",
        "debug.copyValue" => "Debug: Copy Value",
        "debug.setVariable" => "Debug: Set Value",
        "debug.addToWatchExpressions" => "Debug: Add to Watch",
        "debug.removeWatchExpression" => "Debug: Remove Expression",
        // Terminal & Tasks
        "workbench.action.terminal.copySelection" => "Terminal: Copy Selection",
        "workbench.action.terminal.paste" => "Terminal: Paste into Active Terminal",
        "workbench.action.terminal.clear" => "Terminal: Clear",
        "workbench.action.terminal.rename" => "Terminal: Rename...",
        "workbench.action.terminal.runSelectedText" => {
            "Terminal: Run Selected Text In Active Terminal"
        }
        "workbench.action.terminal.runActiveFile" => "Terminal: Run Active File In Active Terminal",
        "workbench.action.tasks.showTasks" => "Tasks: Show Running Tasks",
        // SCM & Timeline
        "git.openChange" => "Git: Open Changes",
        "git.openFile" => "Git: Open File",
        "git.stage" => "Git: Stage Changes",
        "git.unstage" => "Git: Unstage Changes",
        "git.clean" => "Git: Discard Changes",
        "git.stageAll" => "Git: Stage All Changes",
        "git.unstageAll" => "Git: Unstage All Changes",
        "git.cleanAll" => "Git: Discard All Changes",
        "git.commit" => "Git: Commit",
        "git.commitAmend" => "Git: Commit (Amend)",
        "git.commitStagedSigned" => "Git: Commit Staged (Signed Off)",
        "git.commitNoVerify" => "Git: Commit (No Verify)",
        "git.revertSelectedRanges" => "Git: Revert Selected Ranges",
        "timeline.openDiff" => "Timeline: Compare with Current",
        _ => return None,
    })
}

/// Canonical command IDs exported via `WorkbenchWindow::all_phase4_to_6_command_ids()` and
/// registered in `WorkbenchWindow::register_phase_builtin_commands()`.
pub(super) const PARITY_COMMAND_IDS: &[&str] = &[
    super::menu_commands::NEW_WINDOW_WITH_PROFILE,
    super::menu_commands::DUPLICATE_WORKSPACE,
    super::menu_commands::TOGGLE_MULTI_CURSOR_MODIFIER,
    super::menu_commands::TOGGLE_COLUMN_SELECTION,
    super::menu_commands::INSTALL_ADDITIONAL_DEBUGGERS,
    "workbench.action.focusThirdEditorGroup",
    "workbench.action.focusFourthEditorGroup",
    "workbench.action.focusFifthEditorGroup",
    "workbench.action.focusSixthEditorGroup",
    "workbench.action.focusSeventhEditorGroup",
    "workbench.action.focusEighthEditorGroup",
    "workbench.action.focusLastEditorGroup",
    "workbench.action.focusLeftGroup",
    "workbench.action.focusRightGroup",
    "workbench.action.focusAboveGroup",
    "workbench.action.focusBelowGroup",
    "workbench.action.focusUpGroup",
    "workbench.action.focusDownGroup",
    "workbench.action.openEditorAtIndex1",
    "workbench.action.openEditorAtIndex2",
    "workbench.action.openEditorAtIndex3",
    "workbench.action.openEditorAtIndex4",
    "workbench.action.openEditorAtIndex5",
    "workbench.action.openEditorAtIndex6",
    "workbench.action.openEditorAtIndex7",
    "workbench.action.openEditorAtIndex8",
    "workbench.action.openEditorAtIndex9",
    "workbench.action.firstEditorInGroup",
    "workbench.action.lastEditorInGroup",
    "workbench.action.nextEditorInGroup",
    "workbench.action.previousEditorInGroup",
    "workbench.action.moveEditorLeftInGroup",
    "workbench.action.moveEditorRightInGroup",
    "workbench.action.moveEditorToNextGroup",
    "workbench.action.moveEditorToPreviousGroup",
    "workbench.action.moveEditorToFirstGroup",
    "workbench.action.moveEditorToLastGroup",
    "workbench.action.moveEditorToLeftGroup",
    "workbench.action.moveEditorToRightGroup",
    "workbench.action.moveEditorToAboveGroup",
    "workbench.action.moveEditorToBelowGroup",
    "workbench.action.closeGroup",
    "workbench.action.closeAllGroups",
    "workbench.action.closeEditorsToTheRight",
    "workbench.action.toggleMaximizeEditorGroup",
    "workbench.action.evenEditorWidths",
    "workbench.action.toggleEditorGroupLayout",
    "workbench.action.moveActiveEditorGroupLeft",
    "workbench.action.moveActiveEditorGroupRight",
    "workbench.action.moveActiveEditorGroupUp",
    "workbench.action.moveActiveEditorGroupDown",
    "workbench.action.keepEditor",
    "workbench.action.quickOpenLeastRecentlyUsedEditorInGroup",
    "workbench.action.quickOpenNavigateNextInEditorPicker",
    "workbench.action.quickOpenNavigatePreviousInEditorPicker",
    "workbench.action.showAllEditors",
    "workbench.action.focusNextPart",
    "workbench.action.focusPreviousPart",
    "workbench.action.splitEditorRight",
    "workbench.action.splitEditorLeft",
    "workbench.action.splitEditorUp",
    "workbench.action.splitEditorOrthogonal",
    "workbench.action.editorLayoutSingle",
    "workbench.action.editorLayoutTwoColumns",
    "workbench.action.editorLayoutThreeColumns",
    "workbench.action.editorLayoutTwoRows",
    "workbench.action.editorLayoutTwoByTwoGrid",
    "editor.action.clipboardCopyAction",
    "editor.action.clipboardCutAction",
    "editor.action.clipboardPasteAction",
    "editor.action.selectAll",
    "editor.action.duplicateSelection",
    "editor.action.addSelectionToPreviousFindMatch",
    "editor.action.nextSelectionMatchFindAction",
    "editor.action.previousSelectionMatchFindAction",
    "editor.action.showContextMenu",
    "editor.action.inPlaceReplace.up",
    "editor.action.inPlaceReplace.down",
    "editor.action.setSelectionAnchor",
    "editor.action.selectFromAnchorToCursor",
    "editor.action.cancelSelectionAnchor",
    "editor.action.goToSelectionAnchor",
    "editor.action.changeAll",
    "editor.action.refactor",
    "editor.action.sourceAction",
    "editor.action.organizeImports",
    "editor.action.wordHighlight.next",
    "editor.action.wordHighlight.prev",
    "editor.action.accessibleDiffViewer.next",
    "editor.action.accessibleDiffViewer.prev",
    "editor.action.toggleTabFocusMode",
    "editor.toggleFold",
    "editor.toggleFoldRecursively",
    "editor.foldAllExcept",
    "editor.unfoldAllExcept",
    "editor.action.showHover",
    "editor.action.revealDeclaration",
    "editor.action.revealDefinitionAside",
    "editor.emmet.action.expandAbbreviation",
    "workbench.action.editor.nextChange",
    "workbench.action.editor.previousChange",
    "workbench.action.navigateToLastEditLocation",
    "workbench.action.files.saveAll",
    "saveAll",
    "workbench.action.files.saveWithoutFormatting",
    "workbench.action.closeFolder",
    "workbench.action.closeWindow",
    "workbench.action.clearRecentFiles",
    "copyFilePath",
    "copyRelativeFilePath",
    "workbench.action.copyPath",
    "workbench.action.files.copyPathOfActiveFile",
    "revealFileInOS",
    "workbench.action.files.revealActiveFileInWindows",
    "revealInExplorer",
    "workbench.files.action.showActiveFileInExplorer",
    "workbench.files.action.refreshFilesExplorer",
    "workbench.files.action.collapseExplorerFolders",
    "workbench.files.action.focusOpenEditorsView",
    "workbench.action.search.toggleQueryDetails",
    "workbench.action.closePanel",
    "workbench.actions.view.problems",
    "workbench.debug.action.toggleRepl",
    "workbench.action.toggleStatusbarVisibility",
    "breadcrumbs.toggle",
    "breadcrumbs.toggleToOn",
    "editor.action.toggleStickyScroll",
    "workbench.action.toggleAutoSave",
    "file.autoSave",
    "workbench.action.openView",
    "workbench.action.openWalkthrough",
    "welcome.showNewFileEntries",
    "update.showCurrentReleaseNotes",
    "workbench.action.openDocumentationUrl",
    "workbench.action.openTipsAndTricksUrl",
    "workbench.action.keybindingsReference",
    "workbench.action.showAboutDialog",
    "workbench.action.openProcessExplorer",
    "workbench.action.toggleDevTools",
    "workbench.userDataSync.actions.turnOn",
    "workbench.editSessions.actions.turnOn",
    "workbench.action.manageTrustedDomain",
    "editor.debug.action.toggleBreakpoint",
    "editor.debug.action.conditionalBreakpoint",
    "editor.debug.action.toggleInlineBreakpoint",
    "editor.debug.action.addLogPoint",
    "workbench.debug.viewlet.action.addFunctionBreakpointAction",
    "workbench.debug.viewlet.action.enableAllBreakpoints",
    "workbench.debug.viewlet.action.disableAllBreakpoints",
    "workbench.debug.viewlet.action.removeAllBreakpoints",
    "workbench.action.debug.configure",
    "debug.addConfiguration",
    "workbench.action.debug.run",
    "debug.copyStackTrace",
    "debug.copyValue",
    "debug.setVariable",
    "debug.addToWatchExpressions",
    "debug.removeWatchExpression",
    "workbench.action.terminal.copySelection",
    "workbench.action.terminal.paste",
    "workbench.action.terminal.clear",
    "workbench.action.terminal.rename",
    "workbench.action.terminal.runSelectedText",
    "workbench.action.terminal.runActiveFile",
    "workbench.action.tasks.showTasks",
    "git.openChange",
    "git.openFile",
    "git.stage",
    "git.unstage",
    "git.clean",
    "git.stageAll",
    "git.unstageAll",
    "git.cleanAll",
    "git.commit",
    "git.commitAmend",
    "git.commitStagedSigned",
    "git.commitNoVerify",
    "git.revertSelectedRanges",
    "timeline.openDiff",
];

#[derive(Clone, Copy)]
enum ClipboardCommand {
    Copy,
    Cut,
    Paste,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkbenchPart {
    Editor,
    Panel,
    SecondarySidebar,
    StatusBar,
    ActivityBar,
    PrimarySidebar,
}

fn ordinal_group_index(command_id: &str) -> Option<usize> {
    Some(match command_id {
        "workbench.action.focusThirdEditorGroup" => 2,
        "workbench.action.focusFourthEditorGroup" => 3,
        "workbench.action.focusFifthEditorGroup" => 4,
        "workbench.action.focusSixthEditorGroup" => 5,
        "workbench.action.focusSeventhEditorGroup" => 6,
        "workbench.action.focusEighthEditorGroup" => 7,
        _ => return None,
    })
}

impl WorkbenchWindow {
    /// Resolve the active right-clicked tab from `editor/title/context` into `(group_id, index)`.
    /// Matches strictly by URI so closing a tab concurrently never retargets its neighbor.
    pub(super) fn context_tab_pair(&self) -> Option<(usize, usize)> {
        let target = self.active_tab_context_target.as_ref()?;
        let group = self.view.editor_area.model.group_by_id(target.group_id)?;
        let idx = group.tabs.iter().position(|t| t.uri == target.uri)?;
        Some((group.id, idx))
    }

    /// Resolve either the right-clicked tab from `editor/title/context` or the active tab in
    /// the focused group as `(group_id, tab_index, uri)`. Fails closed (`None`) when an explicit
    /// `active_tab_context_target` is stale so an unrelated active tab is never affected.
    pub(super) fn resolved_context_or_active_tab(&self) -> Option<(usize, usize, String)> {
        if self.active_tab_context_target.is_some() {
            let (gid, idx) = self.context_tab_pair()?;
            let uri = self.view.editor_area.tab_ref(gid, idx)?.uri.clone();
            return Some((gid, idx, uri));
        }
        let group = self.view.editor_area.model.current_group_ref();
        let idx = group.active_tab_index?;
        let tab = group.tabs.get(idx)?;
        Some((group.id, idx, tab.uri.clone()))
    }

    /// Split the right-clicked tab (or active tab/empty group) into a new group in `direction`.
    pub(super) fn split_target_or_active_in_direction(&mut self, direction: GroupDirection) {
        let target = self.context_tab_pair();
        if self.active_tab_context_target.is_some() && target.is_none() {
            return;
        }
        if self.view.editor_area.split_tab(target, direction).is_none() {
            match direction {
                GroupDirection::Left => {
                    self.view.editor_area.split_left();
                }
                GroupDirection::Right => {
                    self.view.editor_area.split_right();
                }
                GroupDirection::Up => {
                    self.view.editor_area.split_up();
                }
                GroupDirection::Down => {
                    self.view.editor_area.split_down();
                }
            }
        }
        self.view.focused_region = FocusedRegion::Editor;
        self.view.secondary_sidebar_focused = false;
        self.wire_clipboard_on_open_editors();
    }

    /// Record the active editor's cursor as the most recent edit location for
    /// `workbench.action.navigateToLastEditLocation` (`Ctrl+K Ctrl+Q`).
    pub(super) fn record_active_edit_location(&mut self) {
        let uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());
        let pos = self
            .view
            .editor_area
            .active_editor()
            .map(EditorView::primary_position);
        if let (Some(uri), Some(pos)) = (uri, pos) {
            self.last_edit_location = Some(NavLocation {
                uri,
                line: pos.line,
                column: pos.column,
            });
        }
    }

    /// Open the MRU editor picker for the active group (`least_recent = false` for `Ctrl+Tab`,
    /// `least_recent = true` for `Ctrl+Shift+Tab`), listing every editor in the group in MRU
    /// order with the active editor first (index 0), matching VS Code.
    pub(super) fn open_mru_editor_picker_in_group(&mut self, least_recent: bool) {
        self.observe_navigation();
        let ordered: Vec<String> = self
            .view
            .editor_area
            .model
            .mru_tabs_in_active_group()
            .into_iter()
            .map(|(_, tab)| tab.uri.clone())
            .collect();
        if ordered.is_empty() {
            return;
        }
        let item_count = ordered.len();
        let items: Vec<Value> = ordered
            .iter()
            .map(|uri| {
                let label = uri.rsplit('/').next().unwrap_or(uri);
                json!({ "label": label, "description": uri, "uri": uri })
            })
            .collect();
        let title = if least_recent {
            "Least Recently Used Editors"
        } else {
            "Recently Used Editors"
        };
        self.show_pick(super::commands::RECENT_EDITORS_PICK, title, items);
        if item_count > 1 {
            // Index 0 is the active editor; forward preselects index 1 (previous MRU)
            // and backward wraps to `item_count - 1` (least recently used).
            self.navigate_editor_picker(!least_recent);
        }
    }

    /// Return recent workspaces excluding any entries cleared via `workbench.action.clearRecentFiles`.
    pub(super) fn visible_recent_workspaces(&self) -> Vec<PathBuf> {
        let cleared = self.load_cleared_recent_set();
        self.storage_backend
            .recent_workspaces()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !cleared.contains(&p.to_string_lossy().into_owned()))
            .collect()
    }

    fn load_cleared_recent_set(&self) -> BTreeSet<String> {
        self.storage_backend
            .memento_get(MementoScope::Global, CLEARED_RECENT_EXT_ID, CLEARED_RECENT_KEY)
            .ok()
            .flatten()
            .and_then(|v| v.as_array().cloned())
            .map(|arr| {
                arr.into_iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn save_cleared_recent_set(&self, set: &BTreeSet<String>) {
        let val = if set.is_empty() {
            None
        } else {
            Some(Value::Array(
                set.iter().map(|s| Value::String(s.clone())).collect(),
            ))
        };
        let _ = self.storage_backend.memento_update(
            MementoScope::Global,
            CLEARED_RECENT_EXT_ID,
            CLEARED_RECENT_KEY,
            val,
        );
    }

    /// Re-allow `path` to show in Recent Workspaces when the user opens it again.
    pub(super) fn unclear_recent_workspace(&self, path: &Path) {
        let normalized = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
        let mut cleared = self.load_cleared_recent_set();
        let removed_raw = cleared.remove(&path.to_string_lossy().into_owned());
        let removed_norm = cleared.remove(&normalized.to_string_lossy().into_owned());
        if removed_raw || removed_norm {
            self.save_cleared_recent_set(&cleared);
        }
    }

    fn clear_recent_workspaces(&mut self) {
        let mut cleared = self.load_cleared_recent_set();
        for p in self.storage_backend.recent_workspaces().unwrap_or_default() {
            cleared.insert(p.to_string_lossy().into_owned());
        }
        self.save_cleared_recent_set(&cleared);
        self.view.title_bar.set_recent_workspaces(&[]);
        for welcome in self.view.editor_area.welcome_views.values_mut() {
            welcome.set_recent_workspaces(Vec::new());
        }
        self.view.notifications.push_builtin_info(
            "builtin:clearRecentFiles",
            "Cleared recently opened folders and workspaces.",
            &[],
        );
    }

    fn navigate_accessible_diff_viewer(&mut self, forward: bool) {
        if let Some((announcement, line_kind, has_hunks)) = self
            .view
            .editor_area
            .active_diff_editor_mut()
            .map(|dv| {
                let msg = if forward {
                    dv.open_accessible_diff_viewer_next()
                } else {
                    dv.open_accessible_diff_viewer_prev()
                };
                let kind = dv.accessible_diff_viewer_focused_line().map(|l| l.kind);
                (msg, kind, dv.hunk_count() > 0)
            })
        {
            self.view.focused_region = FocusedRegion::Editor;
            if has_hunks {
                let signal = match line_kind {
                    Some(rustcode_editor::diff::AccessibleDiffLineKind::Inserted) => {
                        AccessibilitySignal::DiffLineInserted
                    }
                    Some(rustcode_editor::diff::AccessibleDiffLineKind::Deleted) => {
                        AccessibilitySignal::DiffLineDeleted
                    }
                    _ => AccessibilitySignal::DiffLineModified,
                };
                self.emit_accessibility_signal(signal, true, Some(&announcement));
            }
            self.view.announce_live(announcement);
        }
    }

    /// Dispatch parity commands; returns `true` when handled here.
    pub(super) fn handle_parity_command(&mut self, command_id: &str) -> bool {
        if let Some(index) = ordinal_group_index(command_id) {
            self.focus_editor_group_at(index);
            self.view
                .editor_area
                .sync_breadcrumbs(Some(&self.view.workspace));
            return true;
        }
        if let Some(n) = command_id
            .strip_prefix("workbench.action.openEditorAtIndex")
            .and_then(|n| n.parse::<usize>().ok())
        {
            if (1..=9).contains(&n) {
                self.open_editor_at_index(n - 1);
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
                return true;
            }
        }
        if let Some(account_id) = command_id.strip_prefix("workbench.action.accounts.manage:") {
            self.view.notifications.push_builtin_info(
                "builtin:accountManage",
                &format!("Signed-in account provider: {account_id}."),
                &[],
            );
            return true;
        }
        match command_id {
            // ── Editor Groups & Spatial Focus ─────────────────────────────
            "workbench.action.focusLastEditorGroup" => {
                if self.view.editor_area.focus_last_editor_group() {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.secondary_sidebar_focused = false;
                }
            }
            "workbench.action.focusLeftGroup" => {
                if self.view.editor_area.focus_left_group() {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.secondary_sidebar_focused = false;
                }
            }
            "workbench.action.focusRightGroup" => {
                if self.view.editor_area.focus_right_group() {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.secondary_sidebar_focused = false;
                }
            }
            "workbench.action.focusAboveGroup" | "workbench.action.focusUpGroup" => {
                if self.view.editor_area.focus_up_group() {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.secondary_sidebar_focused = false;
                }
            }
            "workbench.action.focusBelowGroup" | "workbench.action.focusDownGroup" => {
                if self.view.editor_area.focus_down_group() {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.secondary_sidebar_focused = false;
                }
            }

            // ── Tabs, MRU Pickers & Workbench Parts ───────────────────────
            "workbench.action.firstEditorInGroup" => {
                if self.view.editor_area.open_first_editor_in_group() {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.secondary_sidebar_focused = false;
                }
            }
            "workbench.action.lastEditorInGroup" => {
                if self.view.editor_area.open_last_editor_in_group() {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.secondary_sidebar_focused = false;
                }
            }
            "workbench.action.nextEditorInGroup" => {
                if self.view.editor_area.next_editor_in_group() {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.secondary_sidebar_focused = false;
                }
            }
            "workbench.action.previousEditorInGroup" => {
                if self.view.editor_area.previous_editor_in_group() {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.secondary_sidebar_focused = false;
                }
            }
            "workbench.action.moveEditorLeftInGroup" => {
                self.view.editor_area.move_active_tab_left();
            }
            "workbench.action.moveEditorRightInGroup" => {
                self.view.editor_area.move_active_tab_right();
            }
            "workbench.action.moveEditorToNextGroup" => {
                self.move_active_editor_to(MoveEditorTarget::Next);
            }
            "workbench.action.moveEditorToPreviousGroup" => {
                self.move_active_editor_to(MoveEditorTarget::Previous);
            }
            "workbench.action.moveEditorToFirstGroup" => {
                self.move_active_editor_to(MoveEditorTarget::First);
            }
            "workbench.action.moveEditorToLastGroup" => {
                self.move_active_editor_to(MoveEditorTarget::Last);
            }
            "workbench.action.moveEditorToLeftGroup" => {
                self.move_active_editor_to(MoveEditorTarget::Left);
            }
            "workbench.action.moveEditorToRightGroup" => {
                self.move_active_editor_to(MoveEditorTarget::Right);
            }
            "workbench.action.moveEditorToAboveGroup" => {
                self.move_active_editor_to(MoveEditorTarget::Up);
            }
            "workbench.action.moveEditorToBelowGroup" => {
                self.move_active_editor_to(MoveEditorTarget::Down);
            }
            "workbench.action.closeGroup" => {
                let group_id = self.active_tab_context_target.as_ref().map(|t| t.group_id);
                self.close_all_editors_in_group(group_id);
            }
            "workbench.action.closeAllGroups" => {
                self.close_all_groups();
            }
            "workbench.action.toggleMaximizeEditorGroup" => {
                self.view.editor_area.toggle_maximize_editor_group();
                self.view.focused_region = FocusedRegion::Editor;
                self.view.secondary_sidebar_focused = false;
            }
            "workbench.action.evenEditorWidths" => {
                self.view.editor_area.even_editor_widths();
            }
            "workbench.action.toggleEditorGroupLayout" => {
                self.view.editor_area.toggle_editor_group_layout();
            }
            "workbench.action.moveActiveEditorGroupLeft" => {
                self.move_active_editor_group_in_direction(GroupDirection::Left);
            }
            "workbench.action.moveActiveEditorGroupRight" => {
                self.move_active_editor_group_in_direction(GroupDirection::Right);
            }
            "workbench.action.moveActiveEditorGroupUp" => {
                self.move_active_editor_group_in_direction(GroupDirection::Up);
            }
            "workbench.action.moveActiveEditorGroupDown" => {
                self.move_active_editor_group_in_direction(GroupDirection::Down);
            }
            "workbench.action.closeEditorsToTheRight" => {
                let target = self.context_tab_pair();
                if self.active_tab_context_target.is_none() || target.is_some() {
                    self.close_editors_to_the_right_in_group(target);
                }
            }
            "workbench.action.keepEditor" => {
                let target = self.context_tab_pair();
                if self.active_tab_context_target.is_none() || target.is_some() {
                    self.view.editor_area.keep_editor_open(target);
                }
            }
            "workbench.action.quickOpenLeastRecentlyUsedEditorInGroup" => {
                self.open_mru_editor_picker_in_group(true);
            }
            "workbench.action.quickOpenNavigateNextInEditorPicker" => {
                self.navigate_editor_picker(true);
            }
            "workbench.action.quickOpenNavigatePreviousInEditorPicker" => {
                self.navigate_editor_picker(false);
            }
            "workbench.action.showAllEditors" => {
                self.open_quick_input_with_mode(QuickInputMode::OpenEditors);
            }
            "workbench.action.focusNextPart" => self.focus_adjacent_part(true),
            "workbench.action.focusPreviousPart" => self.focus_adjacent_part(false),

            // ── Splits & Editor Layouts ───────────────────────────────────
            "workbench.action.splitEditorRight" => {
                self.split_target_or_active_in_direction(GroupDirection::Right);
            }
            "workbench.action.splitEditorLeft" => {
                self.split_target_or_active_in_direction(GroupDirection::Left);
            }
            "workbench.action.splitEditorUp" => {
                self.split_target_or_active_in_direction(GroupDirection::Up);
            }
            "workbench.action.splitEditorOrthogonal" => {
                let dir = self.orthogonal_split_direction();
                self.split_target_or_active_in_direction(dir);
            }
            "workbench.action.editorLayoutSingle" => {
                self.apply_layout_preset(EditorLayoutPreset::Single);
            }
            "workbench.action.editorLayoutTwoColumns" => {
                self.apply_layout_preset(EditorLayoutPreset::TwoColumns);
            }
            "workbench.action.editorLayoutThreeColumns" => {
                self.apply_layout_preset(EditorLayoutPreset::ThreeColumns);
            }
            "workbench.action.editorLayoutTwoRows" => {
                self.apply_layout_preset(EditorLayoutPreset::TwoRows);
            }
            "workbench.action.editorLayoutTwoByTwoGrid" => {
                self.apply_layout_preset(EditorLayoutPreset::TwoByTwoGrid);
            }

            // ── Editor Clipboard, Selection, Highlights, LSP & Navigation ─
            "editor.action.clipboardCopyAction" => self.clipboard_command(ClipboardCommand::Copy),
            "editor.action.clipboardCutAction" => self.clipboard_command(ClipboardCommand::Cut),
            "editor.action.clipboardPasteAction" => self.clipboard_command(ClipboardCommand::Paste),
            "editor.action.selectAll" => {
                if self.terminal_has_focus() {
                    self.view.terminal_panel.select_all(None);
                } else if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.select_all();
                }
            }
            "editor.action.duplicateSelection" => {
                self.edit_active(EditorView::duplicate_selection);
            }
            "editor.action.addSelectionToPreviousFindMatch" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.add_selection_to_previous_find_match();
                }
            }
            "editor.action.nextSelectionMatchFindAction" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.next_selection_match_find();
                }
            }
            "editor.action.previousSelectionMatchFindAction" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.previous_selection_match_find();
                }
            }
            "editor.action.showContextMenu" => {
                self.show_editor_context_menu_at_caret();
            }
            "editor.action.inPlaceReplace.up" => {
                self.edit_active(EditorView::in_place_replace_up);
            }
            "editor.action.inPlaceReplace.down" => {
                self.edit_active(EditorView::in_place_replace_down);
            }
            "editor.action.setSelectionAnchor" => {
                if let Some(anchor) = self
                    .view
                    .editor_area
                    .active_editor_mut()
                    .map(EditorView::set_selection_anchor)
                {
                    self.context_keys.set("selectionAnchorSet", true);
                    self.view.announce_live(format!(
                        "Selection anchor set at Ln {}, Col {}",
                        anchor.line + 1,
                        anchor.column + 1
                    ));
                }
            }
            "editor.action.selectFromAnchorToCursor" => {
                if let Some((anchor, active)) =
                    self.view.editor_area.active_editor_mut().and_then(|ed| {
                        ed.select_from_anchor_to_cursor().then(|| {
                            let sel = ed.cursor_state.primary();
                            (sel.anchor, sel.active)
                        })
                    })
                {
                    self.context_keys.set("selectionAnchorSet", false);
                    self.view.announce_live(format!(
                        "Selected from Ln {}, Col {} to Ln {}, Col {}",
                        anchor.line + 1,
                        anchor.column + 1,
                        active.line + 1,
                        active.column + 1
                    ));
                }
            }
            "editor.action.cancelSelectionAnchor" => {
                if self
                    .view
                    .editor_area
                    .active_editor_mut()
                    .is_some_and(EditorView::cancel_selection_anchor)
                {
                    self.context_keys.set("selectionAnchorSet", false);
                    self.view.announce_live("Selection anchor cancelled");
                }
            }
            "editor.action.goToSelectionAnchor" => {
                if let Some(anchor) = self
                    .view
                    .editor_area
                    .active_editor_mut()
                    .and_then(|ed| ed.go_to_selection_anchor().then(|| ed.primary_position()))
                {
                    self.view.announce_live(format!(
                        "Moved to selection anchor at Ln {}, Col {}",
                        anchor.line + 1,
                        anchor.column + 1
                    ));
                }
            }
            "editor.action.changeAll" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.change_all_occurrences();
                }
            }
            "editor.action.refactor" => {
                self.trigger_filtered_code_actions(
                    "refactor",
                    false,
                    "No refactorings available.",
                );
            }
            "editor.action.sourceAction" => {
                self.trigger_filtered_code_actions(
                    "source",
                    false,
                    "No source actions available.",
                );
            }
            "editor.action.organizeImports" => {
                self.trigger_filtered_code_actions(
                    "source.organizeImports",
                    true,
                    "No organize imports action available.",
                );
            }
            "editor.action.wordHighlight.next" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.goto_word_highlight(true);
                }
            }
            "editor.action.wordHighlight.prev" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.goto_word_highlight(false);
                }
            }
            "editor.action.accessibleDiffViewer.next" => {
                self.navigate_accessible_diff_viewer(true);
            }
            "editor.action.accessibleDiffViewer.prev" => {
                self.navigate_accessible_diff_viewer(false);
            }
            "editor.action.toggleTabFocusMode" => {
                self.tab_focus_mode = !self.tab_focus_mode;
                let enabled = self.tab_focus_mode;
                self.view
                    .editor_area
                    .for_each_editor_mut(|_, ed| ed.set_tab_focus_mode(enabled));
                self.context_keys.set_bool("editorTabMovesFocus", enabled);
                let msg = if enabled {
                    "Tab Moves Focus enabled"
                } else {
                    "Tab Moves Focus disabled"
                };
                self.view.announce_live(msg);
            }
            "editor.toggleFold" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    if !editor.unfold_at_cursor() {
                        editor.fold_at_cursor();
                    }
                }
            }
            "editor.toggleFoldRecursively" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.toggle_fold_recursively_at_cursor();
                }
            }
            "editor.foldAllExcept" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.fold_all_except();
                }
            }
            "editor.unfoldAllExcept" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.unfold_all_except();
                }
            }
            "editor.action.showHover" => {
                let position = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(EditorView::primary_position);
                if let (Some(position), Some((uri, lang))) =
                    (position, self.active_editor_uri_and_lang())
                {
                    self.trigger_hover_at(uri, lang, position);
                }
            }
            "editor.action.revealDeclaration" => {
                if let Some(position) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(EditorView::primary_position)
                {
                    self.trigger_go_to_declaration_at(position);
                }
            }
            "editor.action.revealDefinitionAside" => {
                if let Some(position) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(EditorView::primary_position)
                {
                    self.trigger_go_to_definition_aside_at(position);
                }
            }
            "editor.emmet.action.expandAbbreviation" => {
                self.expand_emmet_at_cursor();
            }
            "workbench.action.editor.nextChange" => self.navigate_editor_change(true),
            "workbench.action.editor.previousChange" => self.navigate_editor_change(false),
            "workbench.action.navigateToLastEditLocation" => {
                if let Some(loc) = self.last_edit_location.clone() {
                    self.open_navigation_location(&loc);
                }
            }

            // ── File, Explorer, View & Help ───────────────────────────────
            "workbench.action.files.saveAll" | "saveAll" => self.save_all_editors(),
            "workbench.action.files.saveWithoutFormatting" => {
                if self.active_needs_save_as() {
                    self.save_active_file_as();
                } else {
                    self.save_active_file_without_format();
                }
                self.view.editor_area.sync_dirty_states();
            }
            "workbench.action.closeFolder" => self.close_workspace_folder(),
            "workbench.action.closeWindow" => self.pending_window_close_request = true,
            "workbench.action.clearRecentFiles" => self.clear_recent_workspaces(),
            "copyFilePath"
            | "workbench.action.copyPath"
            | "workbench.action.files.copyPathOfActiveFile" => {
                let explorer_first = command_id != "workbench.action.files.copyPathOfActiveFile";
                if let Some(path) = self.command_target_path(explorer_first) {
                    let _ = self.clipboard_backend.write_text(&path.to_string_lossy());
                }
            }
            "copyRelativeFilePath" => {
                if let Some(path) = self.command_target_path(true) {
                    let relative = self.workspace_relative_path(&path);
                    let _ = self.clipboard_backend.write_text(&relative);
                }
            }
            "revealFileInOS" | "workbench.action.files.revealActiveFileInWindows" => {
                let explorer_first = command_id == "revealFileInOS";
                if let Some(path) = self.command_target_path(explorer_first) {
                    reveal_in_file_manager(&path);
                }
            }
            "revealInExplorer" | "workbench.files.action.showActiveFileInExplorer" => {
                if let Some(path) = self.command_target_path(false) {
                    self.handle_builtin_command_effects("workbench.view.explorer");
                    self.view.layout.mutate(|l| l.sidebar_visible = true);
                    self.view.explorer.reveal_path(&path, None);
                    self.view.focused_region = FocusedRegion::Sidebar;
                    self.view.secondary_sidebar_focused = false;
                }
            }
            "workbench.files.action.refreshFilesExplorer" => {
                self.view.explorer.model.refresh_from_disk();
            }
            "workbench.files.action.collapseExplorerFolders" => {
                self.view.explorer.collapse_folders();
            }
            "workbench.files.action.focusOpenEditorsView" => {
                self.focus_open_editors_view();
            }
            "workbench.action.search.toggleQueryDetails" => {
                self.toggle_search_query_details();
            }
            "workbench.action.closePanel" => {
                self.view.layout.mutate(|l| l.panel_visible = false);
                if self.view.focused_region == FocusedRegion::Panel {
                    self.view.focused_region = FocusedRegion::Editor;
                }
            }
            "workbench.actions.view.problems" => self.toggle_panel_tab("problems"),
            "workbench.debug.action.toggleRepl" => self.toggle_panel_tab("debug_console"),
            "workbench.action.toggleStatusbarVisibility" => {
                let visible = !self.view.layout.status_bar_visible;
                self.view.layout.mutate(|l| l.status_bar_visible = visible);
                if !visible && self.view.focused_region == FocusedRegion::StatusBar {
                    self.view.focused_region = FocusedRegion::Editor;
                    self.view.sync_chrome_focus();
                }
                self.persist_user_setting("workbench.statusBar.visible", json!(visible));
                self.sync_title_bar_menus();
                self.sync_focus_context_keys();
            }
            "breadcrumbs.toggle" => self.toggle_bool_setting("breadcrumbs.enabled", true),
            "breadcrumbs.toggleToOn" => {
                self.enable_breadcrumbs_and_focus();
                self.view.sync_chrome_focus();
                self.sync_live_context_keys();
                return true;
            }
            "editor.action.toggleStickyScroll" => {
                self.toggle_bool_setting("editor.stickyScroll.enabled", true);
            }
            "workbench.action.toggleAutoSave" | "file.autoSave" => {
                let mode = self
                    .config
                    .get::<String>("files.autoSave")
                    .unwrap_or_else(|| "off".to_string());
                let next = if mode == "off" { "afterDelay" } else { "off" };
                self.persist_user_setting("files.autoSave", json!(next));
                self.sync_configuration();
            }
            "workbench.action.openView" => {
                self.handle_builtin_command_effects("workbench.action.quickOpenView");
            }
            "workbench.action.openWalkthrough" => {
                self.handle_workbench_command("workbench.action.showWelcomePage");
            }
            "welcome.showNewFileEntries" => {
                let items = vec![
                    json!({
                        "label": "Text File",
                        "description": "Open a new untitled text file",
                        "command": "workbench.action.files.newUntitledFile",
                    }),
                    json!({
                        "label": "Jupyter Notebook",
                        "description": "Open a new untitled notebook",
                        "command": "workbench.action.files.newUntitledNotebook",
                    }),
                    json!({
                        "label": "New File in Explorer...",
                        "description": "Create a named file in the workspace",
                        "command": "explorer.newFile",
                    }),
                ];
                self.pending_local_prompt = Some(PendingLocalPrompt::NewFileEntriesPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "local:welcome.newFile",
                    Some("Create: New File...".to_string()),
                    Some("Select file type to create".to_string()),
                    items,
                );
                self.sync_focus_context_keys();
            }
            "update.showCurrentReleaseNotes" => {
                self.handle_builtin_command_effects("update.showReleaseNotes");
            }
            "workbench.action.openDocumentationUrl" => {
                self.open_external_url(DOCUMENTATION_URL);
            }
            "workbench.action.openTipsAndTricksUrl" => {
                self.open_external_url(TIPS_AND_TRICKS_URL);
            }
            "workbench.action.keybindingsReference" => {
                self.open_external_url(KEYBINDINGS_REFERENCE_URL);
            }
            "workbench.action.showAboutDialog" => {
                let detail = format!(
                    "Version: {}\nOS: {} {}",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    std::env::consts::ARCH
                );
                self.view.notifications.push_builtin_modal(
                    "builtin:about",
                    rustcode_ext_host::window::NotificationSeverity::Info,
                    "RustCode",
                    Some(&detail),
                    &["OK"],
                );
            }
            "workbench.action.openProcessExplorer" => self.open_process_explorer(),
            "workbench.action.toggleDevTools" => self.toggle_dev_tools(),

            // ── Activity Bar Accounts / Sync / Trusted Domains ────────────
            "workbench.userDataSync.actions.turnOn" => {
                let items = vec![
                    json!({
                        "label": "Switch Profile...",
                        "description": "Manage local settings, keybindings, and extension profiles",
                        "command": "workbench.profiles.actions.switchProfile",
                    }),
                    json!({
                        "label": "Export Profile...",
                        "description": "Export current profile as .code-profile JSON",
                        "command": "workbench.profiles.actions.exportProfile",
                    }),
                    json!({
                        "label": "Open User Settings (JSON)",
                        "description": "Edit local settings.json directly",
                        "command": "workbench.action.openSettingsJson",
                    }),
                ];
                self.pending_local_prompt = Some(PendingLocalPrompt::UserDataSyncPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "local:userDataSync.turnOn",
                    Some("Settings Sync".to_string()),
                    Some("Remote Settings Sync requires an auth extension; pick a local profile action".to_string()),
                    items,
                );
                self.sync_focus_context_keys();
            }
            "workbench.editSessions.actions.turnOn" => {
                let items = vec![
                    json!({
                        "label": "Git: Stash Changes...",
                        "description": "Save current working tree changes locally with Git",
                        "command": "git.stash",
                    }),
                    json!({
                        "label": "Git: Pop Stash...",
                        "description": "Restore previously stashed working tree changes",
                        "command": "git.stashPop",
                    }),
                ];
                self.pending_local_prompt = Some(PendingLocalPrompt::EditSessionsPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "local:editSessions.turnOn",
                    Some("Cloud Changes".to_string()),
                    Some("Cloud Changes requires a remote provider; use Git stash locally".to_string()),
                    items,
                );
                self.sync_focus_context_keys();
            }
            "workbench.action.manageTrustedDomain" => self.open_manage_trusted_domains(),

            // ── Debug, Breakpoints, Watch, Variables & Call Stack ─────────
            "editor.debug.action.toggleBreakpoint" => self.toggle_breakpoint_at_cursor(),
            "editor.debug.action.conditionalBreakpoint" => {
                self.prompt_conditional_breakpoint(false);
            }
            "editor.debug.action.addLogPoint" => self.prompt_conditional_breakpoint(true),
            "editor.debug.action.toggleInlineBreakpoint" => {
                self.toggle_inline_breakpoint_at_cursor();
            }
            "workbench.debug.viewlet.action.addFunctionBreakpointAction" => {
                self.handle_builtin_command_effects("workbench.view.debug");
                self.pending_local_prompt = Some(PendingLocalPrompt::DebugFunctionBreakpointInput);
                self.view.prompt_overlay.open_local_input_box(
                    "local:debug.addFunctionBreakpoint",
                    Some("Add Function Breakpoint".to_string()),
                    Some("Enter the function name to break on".to_string()),
                    Some("main".to_string()),
                    None,
                );
                self.sync_focus_context_keys();
            }
            "workbench.debug.viewlet.action.enableAllBreakpoints" => {
                self.set_all_breakpoints_enabled(true);
            }
            "workbench.debug.viewlet.action.disableAllBreakpoints" => {
                self.set_all_breakpoints_enabled(false);
            }
            "workbench.debug.viewlet.action.removeAllBreakpoints" => {
                self.remove_all_breakpoints();
            }
            "workbench.action.debug.configure" | "debug.addConfiguration" => {
                self.configure_launch_json(command_id == "debug.addConfiguration");
            }
            "workbench.action.debug.run" => {
                if self.view.debug_sidebar.session.is_active {
                    self.handle_debug_toolbar_action(&DebugToolbarAction::Continue);
                } else if self.prompt_if_debugging_not_configured(true) {
                } else {
                    self.pending_debug_no_debug = true;
                    self.pending_debug_start = true;
                }
            }
            "debug.copyStackTrace" => self.copy_debug_call_stack(),
            "debug.copyValue" => self.copy_debug_variable_value(),
            "debug.setVariable" => self.prompt_set_debug_variable(),
            "debug.addToWatchExpressions" => self.add_debug_watch_expression(),
            "debug.removeWatchExpression" => self.remove_debug_watch_expression(),

            // ── Terminal & Tasks ──────────────────────────────────────────
            "workbench.action.terminal.copySelection" => {
                if let Some(text) = self.view.terminal_panel.copy_selection(None) {
                    let _ = self.clipboard_backend.write_text(&text);
                }
            }
            "workbench.action.terminal.paste" => {
                if let Ok(text) = self.clipboard_backend.read_text() {
                    if !text.is_empty() {
                        let _ = self.view.terminal_panel.paste_text(&text);
                    }
                }
            }
            "workbench.action.terminal.clear" => {
                self.view.terminal_panel.clear_active();
            }
            "workbench.action.terminal.rename" => {
                self.prompt_rename_active_terminal();
            }
            "workbench.action.terminal.runSelectedText" => self.run_selection_in_terminal(),
            "workbench.action.terminal.runActiveFile" => self.run_active_file_in_terminal(),
            "workbench.action.tasks.showTasks" => self.show_running_tasks_picker(),

            // ── SCM & Timeline ────────────────────────────────────────────
            "git.openFile" => {
                let target = self
                    .view
                    .scm_view
                    .context_file_path()
                    .or_else(|| self.active_context_path.clone());
                self.view.scm_view.clear_context_target();
                if let Some(path) = target {
                    let resolved = self.resolve_scm_path(&path);
                    if resolved.is_file() {
                        self.open_path(&resolved, false);
                        self.view.focused_region = FocusedRegion::Editor;
                    }
                }
            }
            "git.revertSelectedRanges" => self.revert_selected_git_ranges(),
            "git.cleanAll" => self.request_git_clean_all_confirmation(),
            cmd if cmd.starts_with("git.") && self.view.scm_view.run_context_command(cmd) => {
                self.finish_scm_context_command(false);
            }
            "timeline.openDiff" => self.open_timeline_compare_with_current(),
            _ => return false,
        }
        self.view.sync_chrome_focus();
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.sync_live_context_keys();
        true
    }

    /// Sync parity workbench settings from `ConfigurationService` at startup and on live reload.
    pub(super) fn sync_parity_configuration(&mut self) {
        let status_bar_visible = self
            .config
            .get::<bool>("workbench.statusBar.visible")
            .unwrap_or(true);
        self.view.layout.mutate(|l| {
            if !l.zen_mode {
                l.status_bar_visible = status_bar_visible;
            } else if let Some(snap) = l.zen_snapshot.as_mut() {
                snap.status_bar_visible = status_bar_visible;
            }
        });
        if !self.view.layout.status_bar_visible
            && self.view.focused_region == FocusedRegion::StatusBar
        {
            self.view.focused_region = FocusedRegion::Editor;
            self.view.sync_chrome_focus();
            self.sync_focus_context_keys();
        }
        self.sync_title_bar_menus();
    }

    /// Handle local quick-pick submissions created by parity commands.
    /// Returns `Some(state)` if `state` belongs to another subsystem.
    pub(super) fn handle_parity_local_quick_pick(
        &mut self,
        state: Option<PendingLocalPrompt>,
        value: &Value,
    ) -> Option<PendingLocalPrompt> {
        let state = state?;
        match state {
            PendingLocalPrompt::NewFileEntriesPick
            | PendingLocalPrompt::UserDataSyncPick
            | PendingLocalPrompt::EditSessionsPick => {
                if let Some(cmd) = value.get("command").and_then(Value::as_str) {
                    self.handle_builtin_command_effects(cmd);
                }
                None
            }
            PendingLocalPrompt::TaskShowRunningPick => {
                if let Some(tid) = value
                    .get("terminalId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.show_terminal_panel();
                    self.view.terminal_panel.manager.set_active_terminal(tid);
                    self.view.terminal_panel.is_focused = true;
                } else if let Some(channel_id) = value.get("channelId").and_then(Value::as_str) {
                    self.view.layout.mutate(|l| {
                        l.panel_visible = true;
                        l.set_panel_tab("output");
                    });
                    self.view.output_panel.select_channel(channel_id);
                    self.view.focused_region = FocusedRegion::Panel;
                }
                None
            }
            PendingLocalPrompt::DebugSetVariablePick => {
                let parent_ref = value
                    .get("variablesReference")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                if let Some(name) = value.get("name").and_then(Value::as_str) {
                    let current = value
                        .get("currentValue")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    self.open_set_variable_input(parent_ref, name, current);
                }
                None
            }
            PendingLocalPrompt::DebugRemoveWatchPick => {
                if let Some(id) = value.get("watchId").and_then(Value::as_u64) {
                    self.view.debug_sidebar.watch.remove_expression(id);
                }
                None
            }
            PendingLocalPrompt::DebugSelectDebuggerPick { goal } => {
                self.handle_select_debugger_pick(goal, value);
                None
            }
            PendingLocalPrompt::DebugSelectConfigPick { goal } => {
                self.handle_debug_config_pick(goal, value);
                None
            }
            PendingLocalPrompt::ManageTrustedDomainsPick => {
                if value.get("action").and_then(Value::as_str) == Some("add") {
                    self.pending_local_prompt = Some(PendingLocalPrompt::AddTrustedDomainInput);
                    self.view.prompt_overlay.open_local_input_box(
                        "local:trustedDomain.add",
                        Some("Add Trusted Domain".to_string()),
                        Some("Enter a domain or URL prefix (e.g. https://github.com)".to_string()),
                        Some("https://example.com".to_string()),
                        None,
                    );
                    self.sync_focus_context_keys();
                } else if let Some(domain) = value.get("removeDomain").and_then(Value::as_str) {
                    let mut domains = self.configured_trusted_domains();
                    domains.retain(|d| d != domain);
                    self.persist_user_setting("workbench.trustedDomains", json!(domains));
                }
                None
            }
            other => Some(other),
        }
    }

    /// Handle local input-box submissions created by parity commands.
    /// Returns `Some(state)` if `state` belongs to another subsystem.
    pub(super) fn handle_parity_local_input_box(
        &mut self,
        state: Option<PendingLocalPrompt>,
        value: &str,
    ) -> Option<PendingLocalPrompt> {
        let state = state?;
        let trimmed = value.trim();
        match state {
            PendingLocalPrompt::DebugConfigInput {
                goal,
                config,
                remaining,
            } => {
                self.handle_debug_config_input(goal, config, remaining, value);
                None
            }
            PendingLocalPrompt::DebugConditionalBreakpointInput { uri, line } => {
                let cond = (!trimmed.is_empty()).then(|| trimmed.to_string());
                self.view
                    .debug_sidebar
                    .breakpoints_state
                    .add_conditional_breakpoint(&uri, line, cond.clone(), None);
                self.upsert_session_breakpoint(&uri, line, None, cond, None);
                self.mark_editor_breakpoint(&uri, line as usize, true);
                self.sync_source_breakpoints_to_dap(&uri);
                None
            }
            PendingLocalPrompt::DebugLogpointInput { uri, line } => {
                if !trimmed.is_empty() {
                    self.view
                        .debug_sidebar
                        .breakpoints_state
                        .add_logpoint(&uri, line, trimmed);
                    self.upsert_session_breakpoint(
                        &uri,
                        line,
                        None,
                        None,
                        Some(trimmed.to_string()),
                    );
                    self.mark_editor_breakpoint(&uri, line as usize, true);
                    self.sync_source_breakpoints_to_dap(&uri);
                }
                None
            }
            PendingLocalPrompt::DebugFunctionBreakpointInput => {
                if self
                    .view
                    .debug_sidebar
                    .breakpoints_state
                    .add_function_breakpoint(trimmed)
                    .is_some()
                {
                    self.handle_debug_extended_action(DebugExtendedAction::SyncFunctionBreakpoints);
                }
                None
            }
            PendingLocalPrompt::DebugSetVariableInput {
                variables_reference,
                name,
            } => {
                if let Some(vars) = self
                    .view
                    .debug_sidebar
                    .session
                    .variables
                    .get_mut(&variables_reference)
                {
                    if let Some(var) = vars.iter_mut().find(|v| v.name == name) {
                        var.value = trimmed.to_string();
                    }
                }
                self.view.debug_sidebar.editing_variable = None;
                self.handle_debug_extended_action(DebugExtendedAction::SetVariable {
                    variables_reference,
                    name,
                    value: trimmed.to_string(),
                });
                None
            }
            PendingLocalPrompt::DebugAddWatchInput => {
                if let Some(id) = self.view.debug_sidebar.watch.add_expression(trimmed) {
                    self.view.debug_sidebar.watch.collapsed = false;
                    self.handle_debug_extended_action(DebugExtendedAction::EvaluateWatch {
                        id,
                        expression: trimmed.to_string(),
                    });
                }
                None
            }
            PendingLocalPrompt::AddTrustedDomainInput => {
                if !trimmed.is_empty() {
                    let mut domains = self.configured_trusted_domains();
                    if !domains.iter().any(|d| d == trimmed) {
                        domains.push(trimmed.to_string());
                        self.persist_user_setting("workbench.trustedDomains", json!(domains));
                    }
                }
                None
            }
            other => Some(other),
        }
    }

    // ── Focus, Parts & Panels ─────────────────────────────────────────────

    fn terminal_has_focus(&self) -> bool {
        self.view.focused_region == FocusedRegion::Panel
            && self.view.layout.panel_visible
            && self.view.layout.active_panel_tab == "terminal"
    }

    fn show_terminal_panel(&mut self) {
        self.view.layout.mutate(|l| {
            l.panel_visible = true;
            l.set_panel_tab("terminal");
        });
        self.view.focused_region = FocusedRegion::Panel;
        self.view.secondary_sidebar_focused = false;
    }

    /// Show the panel on `tab`, or hide it when `tab` is already showing.
    fn toggle_panel_tab(&mut self, tab: &str) {
        if self.view.layout.panel_visible && self.view.layout.active_panel_tab == tab {
            self.view.layout.mutate(|l| l.panel_visible = false);
            if self.view.focused_region == FocusedRegion::Panel {
                self.view.focused_region = FocusedRegion::Editor;
            }
        } else {
            let tab = tab.to_string();
            self.view.layout.mutate(|l| {
                l.panel_visible = true;
                l.set_panel_tab(&tab);
            });
            self.view.focused_region = FocusedRegion::Panel;
            self.view.secondary_sidebar_focused = false;
        }
    }

    /// Cycle keyboard focus across visible top-level workbench parts (`F6` / `Shift+F6`, and
    /// `Tab` / `Shift+Tab` while `tab_focus_mode` is enabled).
    ///
    /// Matches VS Code `navigationActions.ts` `findVisibleNeighbour`:
    /// Editor -> Panel -> Secondary Side Bar -> Status Bar -> Activity Bar -> Primary Side Bar
    /// (and exact reverse for `Shift+F6`), skipping hidden parts.
    pub(super) fn focus_adjacent_part(&mut self, forward: bool) {
        let activity_bar_visible = self.view.layout.is_activity_bar_effectively_visible();
        let mut parts = vec![WorkbenchPart::Editor];
        if self.view.layout.panel_visible {
            parts.push(WorkbenchPart::Panel);
        }
        if self.view.layout.secondary_sidebar_visible {
            parts.push(WorkbenchPart::SecondarySidebar);
        }
        if self.view.layout.status_bar_visible {
            parts.push(WorkbenchPart::StatusBar);
        }
        if activity_bar_visible {
            parts.push(WorkbenchPart::ActivityBar);
        }
        if self.view.layout.sidebar_visible {
            parts.push(WorkbenchPart::PrimarySidebar);
        }
        if parts.len() <= 1 {
            self.view.focused_region = FocusedRegion::Editor;
            self.view.secondary_sidebar_focused = false;
            self.view.sync_chrome_focus();
            self.sync_focus_context_keys();
            return;
        }
        let current = match self.view.focused_region {
            FocusedRegion::Panel if self.view.layout.panel_visible => WorkbenchPart::Panel,
            FocusedRegion::Sidebar
                if self.view.secondary_sidebar_focused
                    && self.view.layout.secondary_sidebar_visible =>
            {
                WorkbenchPart::SecondarySidebar
            }
            FocusedRegion::StatusBar if self.view.layout.status_bar_visible => {
                WorkbenchPart::StatusBar
            }
            FocusedRegion::ActivityBar if activity_bar_visible => WorkbenchPart::ActivityBar,
            FocusedRegion::Sidebar if self.view.layout.sidebar_visible => {
                WorkbenchPart::PrimarySidebar
            }
            _ => WorkbenchPart::Editor,
        };
        let pos = parts.iter().position(|&p| p == current).unwrap_or(0);
        let next = if forward {
            parts[(pos + 1) % parts.len()]
        } else {
            parts[(pos + parts.len() - 1) % parts.len()]
        };
        match next {
            WorkbenchPart::Editor => {
                self.view.focused_region = FocusedRegion::Editor;
                self.view.secondary_sidebar_focused = false;
            }
            WorkbenchPart::Panel => {
                self.view.focused_region = FocusedRegion::Panel;
                self.view.secondary_sidebar_focused = false;
            }
            WorkbenchPart::SecondarySidebar => {
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.secondary_sidebar_focused = true;
            }
            WorkbenchPart::StatusBar => {
                self.view.focused_region = FocusedRegion::StatusBar;
                self.view.secondary_sidebar_focused = false;
            }
            WorkbenchPart::ActivityBar => {
                self.view.focused_region = FocusedRegion::ActivityBar;
                self.view.secondary_sidebar_focused = false;
            }
            WorkbenchPart::PrimarySidebar => {
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.secondary_sidebar_focused = false;
            }
        }
        self.view.sync_chrome_focus();
        self.sync_focus_context_keys();
    }

    fn navigate_editor_picker(&mut self, forward: bool) {
        if self.view.is_prompt_open() {
            let key = if forward {
                KeyCode::ArrowDown
            } else {
                KeyCode::ArrowUp
            };
            let ev = InputEvent::KeyDown(KeyEvent::new(key, Modifiers::none()));
            let _ = self
                .view
                .prompt_overlay
                .handle_event(&ev, Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        } else if self.view.is_command_palette_open {
            if let Some(palette) = self.view.command_palette.as_mut() {
                if forward {
                    palette.model.select_next();
                } else {
                    palette.model.select_prev();
                }
            }
        } else {
            self.open_mru_editor_picker_in_group(!forward);
        }
    }

    fn toggle_bool_setting(&mut self, key: &str, default: bool) {
        let current = self.config.get::<bool>(key).unwrap_or(default);
        self.persist_user_setting(key, json!(!current));
        self.sync_configuration();
    }

    fn enable_breadcrumbs_and_focus(&mut self) {
        let active_path = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .and_then(|t| {
                if rustcode_platform::is_file_uri(&t.uri) || !t.uri.contains("://") {
                    Some(rustcode_platform::file_uri_to_path(&t.uri))
                } else {
                    None
                }
            });
        let enabled = self
            .config
            .get_for_resource::<bool>("breadcrumbs.enabled", active_path.as_deref())
            .unwrap_or(true);
        if !enabled {
            self.persist_user_setting("breadcrumbs.enabled", json!(true));
            if !self
                .config
                .get_for_resource::<bool>("breadcrumbs.enabled", active_path.as_deref())
                .unwrap_or(true)
            {
                let _ = self.config.update(
                    "breadcrumbs.enabled",
                    json!(true),
                    rustcode_platform::configuration::ConfigurationTarget::Workspace,
                );
                self.sync_configuration();
            }
        }
        if !self.view.editor_area.breadcrumbs_enabled {
            self.view.editor_area.set_breadcrumbs_enabled(true);
            self.view
                .editor_area
                .sync_breadcrumbs(Some(&self.view.workspace));
        }
        self.sync_title_bar_menus();
        self.view.editor_area.focus_and_select_breadcrumbs();
    }

    fn clipboard_command(&mut self, command: ClipboardCommand) {
        if self.terminal_has_focus() {
            match command {
                ClipboardCommand::Copy | ClipboardCommand::Cut => {
                    self.handle_parity_command("workbench.action.terminal.copySelection");
                }
                ClipboardCommand::Paste => {
                    self.handle_parity_command("workbench.action.terminal.paste");
                }
            }
            return;
        }
        let Some(editor) = self.view.editor_area.active_editor_mut() else {
            return;
        };
        let changed = match command {
            ClipboardCommand::Copy => {
                editor.copy();
                false
            }
            ClipboardCommand::Cut => editor.cut().is_some(),
            ClipboardCommand::Paste => editor.paste(),
        };
        if changed {
            self.record_active_edit_location();
            self.view.editor_area.sync_dirty_states();
            self.sync_document_lifecycle();
        }
    }

    // ── Editor Group Navigation, Splits & Layouts ─────────────────────────

    /// VS Code: focusing group N (N > 1) creates it when it is immediately after the last group.
    pub(super) fn focus_editor_group_at(&mut self, index: usize) {
        if self.view.editor_area.focus_editor_group_at_index(index) {
            self.view.focused_region = FocusedRegion::Editor;
            self.view.secondary_sidebar_focused = false;
        }
    }

    fn open_editor_at_index(&mut self, index: usize) {
        if self.view.editor_area.open_editor_at_index(index) {
            self.view.focused_region = FocusedRegion::Editor;
            self.view.secondary_sidebar_focused = false;
        }
    }

    fn move_active_editor_to(&mut self, target: MoveEditorTarget) {
        if self.view.editor_area.move_active_editor_to_group(target) {
            self.view.focused_region = FocusedRegion::Editor;
            self.view.secondary_sidebar_focused = false;
            self.wire_clipboard_on_open_editors();
        }
    }

    fn apply_layout_preset(&mut self, preset: EditorLayoutPreset) {
        if self.view.editor_area.apply_editor_layout(preset) {
            self.view.focused_region = FocusedRegion::Editor;
            self.view.secondary_sidebar_focused = false;
            self.wire_clipboard_on_open_editors();
        }
    }

    fn move_active_editor_group_in_direction(&mut self, direction: GroupDirection) {
        if self.view.editor_area.move_active_editor_group(direction) {
            self.view.focused_region = FocusedRegion::Editor;
            self.view.secondary_sidebar_focused = false;
        }
    }

    fn side_by_side_direction(&self) -> GroupDirection {
        let configured = self
            .config
            .get::<String>("workbench.editor.openSideBySideDirection")
            .unwrap_or_else(|| "right".to_string());
        if configured.eq_ignore_ascii_case("down") {
            GroupDirection::Down
        } else {
            GroupDirection::Right
        }
    }

    fn orthogonal_split_direction(&self) -> GroupDirection {
        match self.side_by_side_direction() {
            GroupDirection::Down => GroupDirection::Right,
            _ => GroupDirection::Down,
        }
    }

    fn reveal_placed_view(&mut self, view_id: &str) {
        let location = self.view.layout.view_placements.location_of(view_id);
        match location {
            ViewLocation::PrimarySidebar => {
                let sidebar_id = match view_id {
                    "explorer" => "workbench.view.explorer",
                    other => other,
                }
                .to_string();
                self.view.layout.mutate(|l| {
                    l.sidebar_visible = true;
                    l.active_sidebar_view = sidebar_id;
                });
                match view_id {
                    "explorer" => self.view.activity_bar.set_active_index(0),
                    "search" => self.view.activity_bar.set_active_index(1),
                    _ => {}
                }
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.secondary_sidebar_focused = false;
            }
            ViewLocation::SecondarySidebar => {
                let id = view_id.to_string();
                self.view.layout.mutate(|l| {
                    l.secondary_sidebar_visible = true;
                    l.active_secondary_sidebar_view = id;
                });
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.secondary_sidebar_focused = true;
            }
            ViewLocation::Panel => {
                let id = view_id.to_string();
                self.view.layout.mutate(|l| {
                    l.panel_visible = true;
                    l.set_panel_tab(&id);
                });
                self.view.focused_region = FocusedRegion::Panel;
                self.view.secondary_sidebar_focused = false;
            }
        }
        self.view.sync_chrome_focus();
    }

    fn toggle_search_query_details(&mut self) {
        self.reveal_placed_view("search");
        self.view.search_view.toggle_query_details();
        self.sync_focus_context_keys();
    }

    fn focus_open_editors_view(&mut self) {
        self.reveal_placed_view("explorer");
        *self.view.explorer.open_editors.write() = self.view.editor_area.open_editor_entries();
        self.view.explorer.focus_open_editors();
        self.sync_focus_context_keys();
    }

    fn show_editor_context_menu_at_caret(&mut self) {
        let content_rect = self.view.editor_area.active_editor_content_rect();
        let eff_font = self.view.effective_font_metrics(&self.font_metrics);
        let Some(anchor) = self.view.editor_area.active_editor_mut().map(|ed| {
            ed.context_menu.close();
            content_rect
                .and_then(|rect| ed.primary_cursor_screen_position(rect, &eff_font))
                .or_else(|| ed.last_primary_cursor_screen_position())
                .or_else(|| content_rect.map(|r| Point::new(r.min_x() + 8.0, r.min_y() + 8.0)))
                .unwrap_or_else(|| Point::new(8.0, 8.0))
        }) else {
            return;
        };
        self.sync_when_context_keys();
        self.view.scm_view.clear_context_target();
        let ctx = self.context_keys.clone();
        let location = crate::context_menu::MenuLocation::EditorContext.as_id();
        let entries = self.view.context_menu_registry.resolve(location, &ctx);
        self.view.context_menu.open(location, anchor, entries, None);
    }

    fn trigger_go_to_definition_aside_at(&self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        let wake = self.wake_callback.clone();
        handle.spawn(async move {
            let locations = bridge
                .request_definition(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            if !locations.is_empty() {
                queue
                    .lock()
                    .push(PendingLspResult::DefinitionAside { locations });
                if let Some(cb) = wake {
                    cb();
                }
            }
        });
    }

    /// Navigate to the first definition target inside an adjacent side editor group
    /// (`editor.action.revealDefinitionAside` / `Ctrl+K F12`).
    pub(super) fn navigate_to_definition_aside(&mut self, locations: &[LspLocation]) -> bool {
        if locations.is_empty() {
            return false;
        }
        let dir = self.side_by_side_direction();
        self.view.editor_area.focus_or_split_side_group(dir);
        let navigated = self.navigate_to_definition_locations(locations);
        self.wire_clipboard_on_open_editors();
        navigated
    }

    // ── Paths, Workspace & Inspector Tabs ─────────────────────────────────

    fn command_target_path(&self, explorer_first: bool) -> Option<PathBuf> {
        if let Some(tab_target) = &self.active_tab_context_target {
            // Explicit tab context target fails closed when stale or non-file (never falls
            // through to the active tab or explorer).
            let pair = self.context_tab_pair()?;
            return tab_target
                .path
                .clone()
                .or_else(|| self.view.editor_area.active_or_target_tab_path(Some(pair)));
        }
        if let Some(ctx_path) = &self.active_context_path {
            return Some(ctx_path.clone());
        }
        if explorer_first && self.view.focused_region == FocusedRegion::Sidebar {
            if let Some(path) = self.view.explorer.model.selected_path.clone() {
                return Some(path);
            }
        }
        self.view
            .editor_area
            .active_or_target_tab_path(None)
            .or_else(|| {
                self.view
                    .editor_area
                    .active_editor()
                    .and_then(|e| e.document.as_ref())
                    .and_then(|d| d.read().path.clone())
            })
    }

    fn workspace_relative_path(&self, path: &Path) -> String {
        let folder = self
            .view
            .workspace
            .folders()
            .iter()
            .find(|f| path.starts_with(&f.path))
            .map(|f| f.path.clone());
        let relative = match folder {
            Some(root) => path.strip_prefix(&root).unwrap_or(path).to_path_buf(),
            None => path.to_path_buf(),
        };
        let text = relative.to_string_lossy().into_owned();
        let separator = self
            .config
            .get::<String>("explorer.copyRelativePathSeparator")
            .unwrap_or_else(|| "auto".to_string());
        match separator.as_str() {
            "/" => text.replace('\\', "/"),
            "\\" => text.replace('/', "\\"),
            _ if cfg!(windows) => text.replace('/', "\\"),
            _ => text.replace('\\', "/"),
        }
    }

    fn request_git_clean_all_confirmation(&mut self) {
        let captured = self.view.scm_view.context_target().cloned();
        self.view.scm_view.clear_context_target();
        let detail = match &captured {
            Some(crate::scm::ScmContextHit::Group { group }) => format!(
                "Are you sure you want to discard ALL changes in '{group}'? This is irreversible."
            ),
            Some(crate::scm::ScmContextHit::Folder { dir, group }) => format!(
                "Are you sure you want to discard ALL changes under '{}' ({group})? This is irreversible.",
                dir.display()
            ),
            _ => "Are you sure you want to discard ALL modified and untracked changes? This is irreversible."
                .to_string(),
        };
        self.pending_git_clean_all_target = Some(captured);
        self.view.notifications.push_builtin_modal(
            GIT_CLEAN_ALL_CONFIRM_ID,
            rustcode_ext_host::window::NotificationSeverity::Warning,
            "Discard All Changes",
            Some(&detail),
            &["Discard All Changes", "Cancel"],
        );
        self.sync_focus_context_keys();
    }

    /// Execute or cancel a previously requested `git.cleanAll` confirmation modal.
    pub(super) fn confirm_git_clean_all(&mut self, confirmed: bool) {
        let Some(captured) = self.pending_git_clean_all_target.take() else {
            return;
        };
        if !confirmed {
            self.view.scm_view.clear_context_target();
            return;
        }
        self.view.scm_view.set_context_target(captured);
        if self.view.scm_view.run_context_command("git.cleanAll") {
            self.finish_scm_context_command(true);
        }
        self.view.scm_view.clear_context_target();
    }

    fn finish_scm_context_command(&mut self, refresh_open_files: bool) {
        self.view.sync_scm_status_bar();
        if let Some(action) = self.view.scm_view.last_action.take() {
            let action = match action {
                ScmAction::OpenDiff {
                    path,
                    title,
                    original,
                    modified,
                } => WorkbenchAction::OpenDiff {
                    path,
                    title,
                    original,
                    modified,
                },
                other => WorkbenchAction::ScmAction(other),
            };
            self.handle_workbench_action(action, &InputEvent::ImeEnabled, Rect::zero());
        }
        if refresh_open_files {
            let open_paths: Vec<PathBuf> = self
                .view
                .editor_area
                .editors
                .keys()
                .filter(|u| rustcode_platform::is_file_uri(u))
                .map(|u| rustcode_platform::file_uri_to_path(u))
                .collect();
            for p in open_paths {
                self.refresh_open_file_from_disk(&p);
            }
        }
        self.invalidate_git_caches();
        self.sync_active_editor_git_gutter();
    }

    fn close_workspace_folder(&mut self) {
        self.pending_close_folder = true;
        self.close_all_editors();
        self.maybe_finish_pending_close_folder();
    }

    /// Complete a deferred `workbench.action.closeFolder` once the unsaved-editors confirmation
    /// settles: if all tabs closed, tear down the workspace; if cancelled/aborted, keep it open.
    pub(super) fn maybe_finish_pending_close_folder(&mut self) {
        if !self.pending_close_folder || self.save_all_prompt.is_some() {
            return;
        }
        self.pending_close_folder = false;
        let all_closed = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .all(|g| g.tabs.is_empty());
        if all_closed {
            self.finalize_close_workspace_folder();
        }
    }

    fn finalize_close_workspace_folder(&mut self) {
        let existing: Vec<PathBuf> = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        for fp in &existing {
            self.config.remove_folder_settings(fp);
        }
        self.view.workspace = crate::workspace::Workspace::new("Empty");
        let _ = self.view.workspace.apply_to_configuration(&self.config);
        self.view.explorer.model.selected_path = None;
        self.view.explorer.model.expanded_paths.clear();
        self.view.terminal_panel.default_cwd = None;
        self.view.terminal_panel.set_workspace_scope(None);
        self.task_runner.set_workspace_scope(None);
        self.view.scm_view.clear_git_backend();
        self.view.sync_scm_status_bar();
        self.invalidate_git_caches();
        self.apply_workspace_after_folder_change();
        self.sync_window_title();
        self.sync_title_bar_menus();
        self.sync_focus_context_keys();
    }

    fn open_process_explorer(&mut self) {
        self.poll_tasks();
        let pid = std::process::id();
        let open_editors = self.view.editor_area.editors.len();
        let group_count = self.view.editor_area.model.groups.len();
        let terminal_count = self.view.terminal_panel.manager.terminal_count();
        let active_tasks = self.task_runner.active_executions();
        let debug_active = self.view.debug_sidebar.session.is_active;
        let ws_folders = self.view.workspace.folders().len();
        let mut report = format!(
            "RustCode Process Explorer\n\
             =========================\n\
             Main Process PID: {pid}\n\
             Version: {} ({} {})\n\
             Workspace Folders: {ws_folders}\n\
             Editor Groups: {group_count} | Open Text Editors: {open_editors}\n\
             Integrated Terminals: {terminal_count}\n\
             Running Tasks: {}\n\
             Debug Session Active: {debug_active}\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            active_tasks.len(),
        );
        if !active_tasks.is_empty() {
            report.push_str("\nRunning Tasks:\n");
            for task in &active_tasks {
                let task_pid = task
                    .process_id
                    .map(|p| format!("pid {p}"))
                    .unwrap_or_else(|| "no pid".to_string());
                report.push_str(&format!("  - {} ({}, {task_pid})\n", task.label, task.exec_id));
            }
        }
        report.push_str("\nExtension Host:\n");
        if let Some(bridge) = &self.language_bridge {
            report.push_str(&bridge.profiler.format_running_extensions_report());
        } else {
            report.push_str("  Extension host bridge not attached.\n");
        }
        self.open_file(PROCESS_EXPLORER_URI, "Process Explorer", &report, false);
        self.view.focused_region = FocusedRegion::Editor;
    }

    fn toggle_dev_tools(&mut self) {
        let existing = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .find_map(|g| {
                g.tabs
                    .iter()
                    .position(|t| t.uri == DEVTOOLS_URI)
                    .map(|idx| (g.id, idx))
            });
        if let Some((gid, idx)) = existing {
            self.view.editor_area.close_tab_in_group(gid, idx);
            self.sync_document_lifecycle();
            return;
        }
        self.sync_when_context_keys();
        let diag_count: usize = self
            .view
            .problems_panel
            .files
            .values()
            .map(Vec::len)
            .sum();
        let mut snapshot = format!(
            "RustCode Developer Tools\n\
             ========================\n\
             Focused Region: {:?} (secondary_sidebar={})\n\
             Sidebar Visible: {} (view={})\n\
             Secondary Sidebar Visible: {} (view={})\n\
             Panel Visible: {} (tab={})\n\
             Status Bar Visible: {} | Zen Mode: {} | Zoom: {:.2}\n\
             Registered Commands: {}\n\
             Open Editors: {} | Diagnostics: {}\n\n\
             Live Context Keys:\n",
            self.view.focused_region,
            self.view.secondary_sidebar_focused,
            self.view.layout.sidebar_visible,
            self.view.layout.active_sidebar_view,
            self.view.layout.secondary_sidebar_visible,
            self.view.layout.active_secondary_sidebar_view,
            self.view.layout.panel_visible,
            self.view.layout.active_panel_tab,
            self.view.layout.status_bar_visible,
            self.view.layout.zen_mode,
            self.view.layout.zoom_level,
            self.commands.list_commands().len(),
            self.view.editor_area.editors.len(),
            diag_count,
        );
        for key in [
            "editorFocus",
            "editorTextFocus",
            "textInputFocus",
            "inputFocus",
            "sideBarFocus",
            "filesExplorerFocus",
            "foldersViewVisible",
            "explorerResourceIsRoot",
            "panelFocus",
            "terminalFocus",
            "inDebugMode",
            "debugState",
            "hasWordHighlights",
            "editorTabMovesFocus",
            "activeEditorIsPinned",
            "activeEditorGroupEmpty",
            "selectionAnchorSet",
            "resourceScheme",
            "operationInProgress",
            "isInDiffEditor",
            "isInDiffRightEditor",
            "textCompareEditorVisible",
            "textCompareEditorActive",
            "accessibleDiffViewerVisible",
            "quickDiffDecorationCount",
            "breadcrumbsPossible",
            "breadcrumbsVisible",
            "config.breadcrumbs.enabled",
        ] {
            let val = self
                .context_keys
                .get(key)
                .map_or_else(|| "unset".to_string(), |v| v.to_string());
            snapshot.push_str(&format!("  {key} = {val}\n"));
        }
        self.open_file(DEVTOOLS_URI, "Developer Tools", &snapshot, false);
        self.view.focused_region = FocusedRegion::Editor;
    }

    fn configured_trusted_domains(&self) -> Vec<String> {
        self.config
            .get_value("workbench.trustedDomains")
            .and_then(|v| v.as_array().cloned())
            .map(|arr| {
                arr.into_iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn open_manage_trusted_domains(&mut self) {
        let mut items = vec![json!({
            "label": "$(add) Add Trusted Domain...",
            "description": "Allow opening external links to a domain without prompting",
            "action": "add",
        })];
        for domain in self.configured_trusted_domains() {
            items.push(json!({
                "label": domain,
                "description": "Select to remove from workbench.trustedDomains",
                "removeDomain": domain,
            }));
        }
        self.pending_local_prompt = Some(PendingLocalPrompt::ManageTrustedDomainsPick);
        self.view.prompt_overlay.open_local_quick_pick(
            "local:trustedDomains.manage",
            Some("Manage Trusted Domains".to_string()),
            Some("Add a trusted domain or select an existing entry to remove it".to_string()),
            items,
        );
        self.sync_focus_context_keys();
    }

    // ── LSP Declaration, Code Actions (Refactor / Organize Imports) & Emmet ──

    fn trigger_go_to_declaration_at(&self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        let wake = self.wake_callback.clone();
        let lsp_pos = LspPosition::new(pos.line as u32, pos.column as u32);
        handle.spawn(async move {
            let mut locations = if let Some(client) = bridge.lsp_manager.get_client(&lang_id) {
                client.declaration(&uri, lsp_pos).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            if locations.is_empty() {
                locations = bridge.request_definition(&uri, &lang_id, lsp_pos).await;
            }
            if !locations.is_empty() {
                queue
                    .lock()
                    .push(PendingLspResult::Definition { locations });
                if let Some(cb) = wake {
                    cb();
                }
            }
        });
    }

    fn trigger_filtered_code_actions(
        &mut self,
        kind_prefix: &'static str,
        auto_apply_first: bool,
        empty_message: &'static str,
    ) {
        let Some(tab) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
        else {
            return;
        };
        let uri = tab.uri.clone();
        let (lang_id, range) = if let Some(ed) = self.view.editor_area.active_editor() {
            let lang = ed
                .document
                .as_ref()
                .map(|doc| doc.read().language_id.clone())
                .unwrap_or_else(|| "*".to_string());
            let sel = ed.cursor_state.primary();
            let start = sel.anchor.min(sel.active);
            let end = sel.anchor.max(sel.active);
            let range = LspRange::new(
                LspPosition::new(start.line as u32, start.column as u32),
                LspPosition::new(end.line as u32, end.column as u32),
            );
            (lang, range)
        } else {
            (
                "*".to_string(),
                LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0)),
            )
        };

        if let Some(bridge) = self.language_bridge.clone() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let queue = Arc::clone(&self.pending_lsp_results);
                let wake = self.wake_callback.clone();
                handle.spawn(async move {
                    let diags = bridge.get_diagnostics(&uri);
                    let mut context = CodeActionContext::new(diags);
                    context.only = Some(vec![kind_prefix.to_string()]);
                    let actions = bridge
                        .request_code_actions(&uri, &lang_id, range, context)
                        .await;
                    queue.lock().push(PendingLspResult::FilteredCodeActions {
                        uri,
                        kind_prefix: kind_prefix.to_string(),
                        auto_apply_first,
                        empty_message,
                        actions,
                    });
                    if let Some(cb) = wake {
                        cb();
                    }
                });
                return;
            }
        }

        let cached = self.pending_code_actions.clone();
        self.present_filtered_code_actions(cached, kind_prefix, auto_apply_first, empty_message);
    }

    pub(super) fn present_filtered_code_actions(
        &mut self,
        actions: Vec<CodeAction>,
        kind_prefix: &str,
        auto_apply_first: bool,
        empty_message: &str,
    ) {
        let matching: Vec<CodeAction> = actions
            .into_iter()
            .filter(|a| {
                a.kind
                    .as_deref()
                    .is_some_and(|k| k == kind_prefix || k.starts_with(&format!("{kind_prefix}.")))
            })
            .collect();
        if matching.is_empty() {
            self.view
                .notifications
                .push_builtin_info("builtin:codeAction", empty_message, &[]);
            return;
        }
        if auto_apply_first {
            let first = matching[0].clone();
            self.apply_code_action(&first);
            self.record_active_edit_location();
            self.view.editor_area.sync_dirty_states();
            self.sync_document_lifecycle();
            return;
        }
        self.pending_code_actions = matching;
        let _ = self.show_quick_fixes_palette();
    }

    fn expand_emmet_at_cursor(&mut self) {
        if let Some((start_byte, end_byte, expanded)) = self.emmet_expansion_at_cursor(false) {
            self.edit_active(|ed| ed.replace_byte_range(start_byte, end_byte, &expanded));
        }
    }

    /// VS Code expands an Emmet abbreviation when `Tab` is pressed after it in HTML and
    /// style sheets. Returns `true` when the abbreviation before the cursor was expanded;
    /// otherwise `Tab` keeps its usual meaning.
    pub(super) fn try_expand_emmet_on_tab(&mut self) -> bool {
        let lang = self
            .active_editor_uri_and_lang()
            .map(|(_, l)| l.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(
            lang.as_str(),
            "html" | "css" | "scss" | "less" | "sass" | "stylus"
        ) {
            return false;
        }
        // With the suggest list open, `Tab` accepts its selection; when that is the Emmet
        // abbreviation, expand it here so the whole abbreviation is replaced and later lines
        // keep the line's indentation.
        let list_offers_emmet = |ed: &EditorView| {
            ed.autocomplete
                .selected_item()
                .is_some_and(|item| item.detail.as_deref() == Some("Emmet Abbreviation"))
        };
        let ready = self.view.editor_area.active_editor().is_some_and(|ed| {
            !ed.is_read_only
                && (!ed.autocomplete.is_visible || list_offers_emmet(ed))
                && !ed.find_replace.is_visible
                && !ed.rename_input.is_visible
                && ed.snippet_session.as_ref().is_none_or(|s| s.finished)
                && ed.cursor_state.selections.len() == 1
                && ed.cursor_state.primary().is_empty()
        });
        if !ready {
            return false;
        }
        match self.emmet_expansion_at_cursor(true) {
            Some((start_byte, end_byte, expanded)) => {
                self.edit_active(|ed| {
                    ed.autocomplete.hide();
                    ed.replace_byte_range(start_byte, end_byte, &expanded)
                });
                true
            }
            None => false,
        }
    }

    /// The abbreviation at the cursor (or the selection) and its expansion, as
    /// `(start_byte, end_byte, text)`. With `on_tab`, only text that reads as an
    /// abbreviation is taken, so `Tab` after plain words still indents.
    fn emmet_expansion_at_cursor(&self, on_tab: bool) -> Option<(usize, usize, String)> {
        let lang = self
            .active_editor_uri_and_lang()
            .map(|(_, l)| l.to_ascii_lowercase())
            .unwrap_or_default();
        let is_css = matches!(lang.as_str(), "css" | "scss" | "less" | "sass" | "stylus");
        let ed = self.view.editor_area.active_editor()?;
        let primary = ed.cursor_state.primary();
        let buf = ed.buffer.read();
        let anchor_line = primary.start().line;
        let line_start = buf.get_line_offsets(anchor_line).map(|(s, _)| s).unwrap_or(0);
        let (start_byte, end_byte, raw) = if !primary.is_empty() {
            let s = primary.start();
            let e = primary.end();
            let so = buf.position_to_offset(s.line, s.column);
            let eo = buf.position_to_offset(e.line, e.column);
            let (a, b) = if so <= eo { (so, eo) } else { (eo, so) };
            (a, b, buf.get_range(a, b))
        } else {
            let pos = primary.active;
            let cursor_off = buf.position_to_offset(pos.line, pos.column);
            let prefix = buf.get_range(line_start, cursor_off);
            let mut token_start_rel = prefix
                .rfind(|c: char| c.is_whitespace() || matches!(c, '<' | ';' | '(' | ','))
                .map_or(0, |idx| idx + prefix[idx..].chars().next().map_or(1, char::len_utf8));
            if !is_css {
                // After a tag that ends right before it: `<p>ul>li*3` gives `ul>li*3`.
                token_start_rel = token_start_rel.max(emmet_html_abbreviation_start(&prefix));
            }
            if on_tab && !is_css && cursor_inside_html_tag(&prefix[..token_start_rel]) {
                return None;
            }
            let token = prefix[token_start_rel..].to_string();
            (line_start + token_start_rel, cursor_off, token)
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if on_tab && !is_css && !is_html_abbreviation_for_tab(trimmed) {
            return None;
        }
        let expanded = if is_css {
            expand_emmet_css(trimmed)
        } else {
            expand_emmet_html(trimmed).or_else(|| expand_emmet_css(trimmed))
        }?;
        // Later lines of a multi-line expansion keep the indentation of the line it
        // starts on, as VS Code does.
        let line_text = buf.get_range(line_start, start_byte.max(line_start));
        let indent: String = line_text
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let expanded = if indent.is_empty() {
            expanded
        } else {
            expanded.replace('\n', &format!("\n{indent}"))
        };
        Some((start_byte, end_byte, expanded))
    }

    // ── Git Change Navigation, Revert & Timeline Diff ─────────────────────

    fn is_active_tab_diff(&self) -> bool {
        self.view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .is_some_and(|t| self.view.editor_area.diff_editors.contains_key(&t.uri))
    }

    fn navigate_editor_change(&mut self, forward: bool) {
        if self.is_active_tab_diff() {
            let cmd = if forward {
                "workbench.action.compareEditor.nextChange"
            } else {
                "workbench.action.compareEditor.previousChange"
            };
            let _ = self.handle_phase4_editor_command(cmd);
            return;
        }
        let needs_gutter = self
            .view
            .editor_area
            .active_editor()
            .is_some_and(|ed| ed.git_diff_lines.is_empty());
        if needs_gutter && self.view.scm_view.is_repo_active() {
            self.sync_active_editor_git_gutter();
        }
        if let Some(ed) = self.view.editor_area.active_editor_mut() {
            ed.goto_git_change(forward);
        }
    }

    fn revert_selected_git_ranges(&mut self) {
        if self.is_active_tab_diff() {
            let _ = self.handle_phase4_editor_command("workbench.action.compareEditor.revertHunk");
            return;
        }
        let Some(backend) = self.view.scm_view.git_backend.clone() else {
            return;
        };
        let Some(uri) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
        else {
            return;
        };
        if !rustcode_platform::is_file_uri(&uri)
            && (uri.contains("://") || uri.starts_with("untitled:"))
        {
            return;
        }
        let Some((selected_ranges, text, saved_selections, saved_scroll_top, saved_scroll_left)) =
            self.view.editor_area.active_editor().map(|ed| {
                let selections: Vec<(Position, Position)> = ed
                    .cursor_state
                    .selections
                    .iter()
                    .map(|sel| (sel.anchor, sel.active))
                    .collect();
                (
                    selected_line_ranges(ed),
                    ed.text(),
                    selections,
                    ed.scroll_top,
                    ed.scroll_left,
                )
            })
        else {
            return;
        };
        let abs = rustcode_platform::file_uri_to_path(&uri);
        let rel = rustcode_platform::path_strip_prefix(&abs, backend.root()).unwrap_or(abs);
        let base_text = backend
            .show_stage(&rel, 0)
            .ok()
            .flatten()
            .or_else(|| backend.show_head(&rel).ok().flatten());
        let changes = if let Some(base) = base_text.as_deref() {
            gutter_changes_from_texts(base, &text)
        } else {
            match backend.gutter_diff(&rel) {
                Ok(c) => c,
                Err(_) => return,
            }
        };
        let reverted = revert_selected_gutter_changes_in_text(
            &text,
            &changes,
            &selected_ranges,
            base_text.as_deref(),
        );
        if let Some(new_text) = reverted {
            self.view.gutter_diff_peek.close();
            if let Some(ed) = self.view.editor_area.active_editor_mut() {
                replace_editor_buffer_text(ed, &new_text);
                ed.set_selections_ranges(saved_selections.clone());
                ed.restore_scroll_position(saved_scroll_top, saved_scroll_left);
            }
            self.record_active_edit_location();
            self.view.editor_area.sync_dirty_states();
            let _ = self.save_active_file();
            if let Some(ed) = self.view.editor_area.active_editor_mut() {
                ed.set_selections_ranges(saved_selections);
                ed.restore_scroll_position(saved_scroll_top, saved_scroll_left);
            }
            let _ = self.view.refresh_scm();
            self.view.scm_view.refresh_graph_and_sync_status();
            self.view.sync_scm_status_bar();
            self.invalidate_git_caches();
            self.view.editor_area.sync_dirty_states();
            self.sync_document_lifecycle();
            self.sync_active_editor_git_gutter();
            self.sync_live_context_keys();
        } else {
            self.view.notifications.push_builtin_info(
                "builtin:git.revertSelectedRanges",
                "The selection range does not contain any changes.",
                &[],
            );
        }
    }

    fn open_timeline_compare_with_current(&mut self) {
        let timeline = &self.view.explorer.timeline;
        let Some(file_path) = timeline
            .file_path
            .clone()
            .or_else(|| self.command_target_path(false))
        else {
            return;
        };
        let file_uri = rustcode_platform::path_to_file_uri(&file_path);
        let current_text = self
            .view
            .editor_area
            .any_editor_for_uri(&file_uri)
            .map(EditorView::text)
            .or_else(|| std::fs::read_to_string(&file_path).ok())
            .unwrap_or_default();
        let file_name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();

        // 1. Prefer explicitly selected local history entry (or newest if no commit selected).
        let local_entry = timeline
            .selected_history_id
            .as_deref()
            .and_then(|id| timeline.local_history.iter().find(|e| e.id == id))
            .or_else(|| {
                if timeline.selected_hash.is_none() {
                    timeline.local_history.first()
                } else {
                    None
                }
            })
            .cloned();
        if let (Some(entry), Some(store)) = (local_entry, self.view.explorer.local_history_store.as_ref()) {
            if let Ok(snapshot) = store.read_snapshot(&entry) {
                let diff_uri = format!(
                    "timeline://local/{}/{}",
                    entry.id,
                    file_path.to_string_lossy().replace('\\', "/")
                );
                let title = format!("{file_name} (Local History) ↔ Current");
                self.view
                    .editor_area
                    .open_diff(&diff_uri, &title, &snapshot, &current_text);
                self.view.focused_region = FocusedRegion::Editor;
                return;
            }
        }

        // 2. Otherwise compare the selected (or latest) Git commit against current contents.
        let commit = timeline
            .selected_hash
            .as_deref()
            .and_then(|h| timeline.commits.iter().find(|c| c.hash == h))
            .or_else(|| timeline.commits.first())
            .cloned();
        let (Some(commit), Some(backend)) = (commit, self.view.scm_view.git_backend.as_ref().cloned())
        else {
            return;
        };
        let repo_root = self.view.scm_view.repo.root.clone();
        let rel = rustcode_platform::path_strip_prefix(&file_path, &repo_root)
            .unwrap_or_else(|| file_path.clone());
        let original = backend
            .show_at_revision(&commit.hash, &rel)
            .ok()
            .flatten()
            .unwrap_or_default();
        let short_hash = &commit.hash[..commit.hash.len().min(7)];
        let diff_uri = format!(
            "timeline://compare/{}/{}",
            short_hash,
            rel.to_string_lossy().replace('\\', "/")
        );
        let title = format!("{file_name} ({short_hash}) ↔ Current");
        self.view
            .editor_area
            .open_diff(&diff_uri, &title, &original, &current_text);
        self.view.focused_region = FocusedRegion::Editor;
    }

    // ── Debug Breakpoints, Variables, Watch & Call Stack ──────────────────

    fn active_editor_uri_and_cursor_1based(&self) -> Option<(String, u32, u32)> {
        let uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()?
            .uri
            .clone();
        let pos = self.view.editor_area.active_editor()?.primary_position();
        Some((uri, (pos.line + 1) as u32, (pos.column + 1) as u32))
    }

    fn upsert_session_breakpoint(
        &mut self,
        uri: &str,
        line: u32,
        column: Option<u32>,
        condition: Option<String>,
        log_message: Option<String>,
    ) {
        let list = self
            .view
            .debug_sidebar
            .session
            .breakpoints
            .entry(uri.to_string())
            .or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|b| b.line == line && b.column == column)
        {
            if condition.is_some() {
                existing.condition = condition;
            }
            if log_message.is_some() {
                existing.log_message = log_message;
            }
        } else {
            list.push(SourceBreakpoint {
                line,
                column,
                condition,
                hit_condition: None,
                log_message,
            });
        }
    }

    fn mark_editor_breakpoint(&mut self, uri: &str, line_1based: usize, present: bool) {
        self.view
            .editor_area
            .for_each_editor_for_uri_mut(uri, |ed| {
                if present {
                    ed.breakpoints.insert(line_1based);
                } else {
                    ed.breakpoints.remove(&line_1based);
                }
            });
    }

    fn sync_source_breakpoints_to_dap(&mut self, uri: &str) {
        self.handle_debug_extended_action(DebugExtendedAction::SyncSourceBreakpoints {
            path: Some(uri.to_string()),
        });
        self.handle_debug_view_action(&DebugViewAction::ToggleBreakpoint {
            path: uri.to_string(),
            line: 0,
        });
    }

    fn toggle_breakpoint_at_cursor(&mut self) {
        let Some((uri, line, _)) = self.active_editor_uri_and_cursor_1based() else {
            return;
        };
        let Some(editor) = self.view.editor_area.active_editor_mut() else {
            return;
        };
        let added = editor.toggle_breakpoint(line as usize);
        if added {
            // Insert idempotently so session state never desyncs if already present.
            self.upsert_session_breakpoint(&uri, line, None, None, None);
            self.view
                .debug_sidebar
                .breakpoints_state
                .add_source_breakpoint(&uri, line, None);
        } else {
            if let Some(bps) = self.view.debug_sidebar.session.breakpoints.get_mut(&uri) {
                bps.retain(|b| b.line != line);
            }
            let ids: Vec<u64> = self
                .view
                .debug_sidebar
                .breakpoints_state
                .source_breakpoints
                .iter()
                .filter(|b| b.path == uri && b.line == line)
                .map(|b| b.id)
                .collect();
            for id in ids {
                self.view
                    .debug_sidebar
                    .breakpoints_state
                    .remove_source_breakpoint(id);
            }
        }
        self.handle_debug_view_action(&DebugViewAction::ToggleBreakpoint { path: uri, line });
    }

    fn toggle_inline_breakpoint_at_cursor(&mut self) {
        let Some((uri, line, col)) = self.active_editor_uri_and_cursor_1based() else {
            return;
        };
        let existing_id = self
            .view
            .debug_sidebar
            .breakpoints_state
            .source_breakpoints
            .iter()
            .find(|b| b.path == uri && b.line == line && b.column == Some(col))
            .map(|b| b.id);
        if let Some(id) = existing_id {
            self.view
                .debug_sidebar
                .breakpoints_state
                .remove_source_breakpoint(id);
            if let Some(bps) = self.view.debug_sidebar.session.breakpoints.get_mut(&uri) {
                bps.retain(|b| !(b.line == line && b.column == Some(col)));
            }
            let still_has_line = self
                .view
                .debug_sidebar
                .breakpoints_state
                .source_breakpoints
                .iter()
                .any(|b| b.path == uri && b.line == line);
            self.mark_editor_breakpoint(&uri, line as usize, still_has_line);
        } else {
            self.view
                .debug_sidebar
                .breakpoints_state
                .add_source_breakpoint(&uri, line, Some(col));
            self.upsert_session_breakpoint(&uri, line, Some(col), None, None);
            self.mark_editor_breakpoint(&uri, line as usize, true);
        }
        self.sync_source_breakpoints_to_dap(&uri);
    }

    fn prompt_conditional_breakpoint(&mut self, is_logpoint: bool) {
        let Some((uri, line, _)) = self.active_editor_uri_and_cursor_1based() else {
            return;
        };
        let existing = self
            .view
            .debug_sidebar
            .breakpoints_state
            .source_breakpoints
            .iter()
            .find(|b| b.path == uri && b.line == line)
            .and_then(|b| {
                if is_logpoint {
                    b.log_message.clone()
                } else {
                    b.condition.clone()
                }
            });
        if is_logpoint {
            self.pending_local_prompt = Some(PendingLocalPrompt::DebugLogpointInput { uri, line });
            self.view.prompt_overlay.open_local_input_box(
                "local:debug.addLogPoint",
                Some(format!("Add Logpoint (Line {line})")),
                Some("Message to log when hit; expressions in {braces} are evaluated".to_string()),
                Some("x = {x}".to_string()),
                existing,
            );
        } else {
            self.pending_local_prompt =
                Some(PendingLocalPrompt::DebugConditionalBreakpointInput { uri, line });
            self.view.prompt_overlay.open_local_input_box(
                "local:debug.conditionalBreakpoint",
                Some(format!("Add Conditional Breakpoint (Line {line})")),
                Some("Break when expression evaluates to true".to_string()),
                Some("count > 10".to_string()),
                existing,
            );
        }
        self.sync_focus_context_keys();
    }

    fn set_all_breakpoints_enabled(&mut self, enable: bool) {
        let state = &mut self.view.debug_sidebar.breakpoints_state;
        if state.global_enabled != enable {
            state.toggle_global_enabled();
        }
        let src_ids: Vec<u64> = state
            .source_breakpoints
            .iter()
            .filter(|b| b.enabled != enable)
            .map(|b| b.id)
            .collect();
        for id in src_ids {
            state.toggle_source_enabled(id);
        }
        let fn_ids: Vec<u64> = state
            .function_breakpoints
            .iter()
            .filter(|b| b.enabled != enable)
            .map(|b| b.id)
            .collect();
        for id in fn_ids {
            state.toggle_function_enabled(id);
        }
        let data_ids: Vec<u64> = state
            .data_breakpoints
            .iter()
            .filter(|b| b.enabled != enable)
            .map(|b| b.id)
            .collect();
        for id in data_ids {
            state.toggle_data_enabled(id);
        }
        let affected_paths: BTreeSet<String> = state
            .source_breakpoints
            .iter()
            .map(|b| b.path.clone())
            .collect();
        for path in &affected_paths {
            let active = self
                .view
                .debug_sidebar
                .breakpoints_state
                .active_source_breakpoints_for(path);
            self.view
                .debug_sidebar
                .session
                .breakpoints
                .insert(path.clone(), active);
        }
        self.handle_debug_extended_action(DebugExtendedAction::SyncSourceBreakpoints { path: None });
        self.handle_debug_extended_action(DebugExtendedAction::SyncFunctionBreakpoints);
        self.handle_debug_extended_action(DebugExtendedAction::SyncExceptionBreakpoints);
        self.handle_debug_extended_action(DebugExtendedAction::SyncDataBreakpoints);
    }

    fn remove_all_breakpoints(&mut self) {
        let mut files: BTreeSet<String> = self
            .view
            .debug_sidebar
            .session
            .breakpoints
            .keys()
            .cloned()
            .collect();
        for bp in &self.view.debug_sidebar.breakpoints_state.source_breakpoints {
            files.insert(bp.path.clone());
        }
        self.view.debug_sidebar.breakpoints_state.remove_all();
        self.view.debug_sidebar.session.breakpoints.clear();
        self.view
            .editor_area
            .for_each_editor_mut(|_, editor| editor.breakpoints.clear());
        self.handle_debug_extended_action(DebugExtendedAction::SyncFunctionBreakpoints);
        self.handle_debug_extended_action(DebugExtendedAction::SyncExceptionBreakpoints);
        self.handle_debug_extended_action(DebugExtendedAction::SyncDataBreakpoints);
        for path in files {
            self.handle_debug_view_action(&DebugViewAction::ToggleBreakpoint { path, line: 0 });
        }
    }

    fn visible_debug_variables(&self) -> Vec<(u32, Variable)> {
        let session = &self.view.debug_sidebar.session;
        let mut out = Vec::new();
        for scope in &session.scopes {
            if let Some(vars) = session.variables.get(&scope.variables_reference) {
                for v in vars {
                    out.push((scope.variables_reference, v.clone()));
                }
            }
        }
        if out.is_empty() {
            let mut refs: Vec<u32> = session.variables.keys().copied().collect();
            refs.sort_unstable();
            for r in refs {
                if let Some(vars) = session.variables.get(&r) {
                    for v in vars {
                        out.push((r, v.clone()));
                    }
                }
            }
        }
        out
    }

    fn copy_debug_call_stack(&mut self) {
        let frames = &self.view.debug_sidebar.session.call_stack;
        if frames.is_empty() {
            return;
        }
        let text = frames
            .iter()
            .map(|f| {
                let source = f
                    .source
                    .as_ref()
                    .and_then(|s| s.path.as_deref().or(s.name.as_deref()))
                    .unwrap_or("<unknown>");
                format!("{} ({}:{}:{})", f.name, source, f.line, f.column)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let _ = self.clipboard_backend.write_text(&text);
    }

    fn copy_debug_variable_value(&mut self) {
        let target = if let Some((pref, name)) = &self.view.debug_sidebar.editing_variable {
            self.view
                .debug_sidebar
                .session
                .variables
                .get(pref)
                .and_then(|vars| vars.iter().find(|v| v.name == *name))
                .cloned()
        } else {
            self.visible_debug_variables().into_iter().next().map(|(_, v)| v)
        };
        if let Some(var) = target {
            let _ = self.clipboard_backend.write_text(&var.value);
        }
    }

    fn open_set_variable_input(&mut self, parent_ref: u32, name: &str, current: &str) {
        self.view
            .debug_sidebar
            .start_edit_variable(parent_ref, name, current);
        self.pending_local_prompt = Some(PendingLocalPrompt::DebugSetVariableInput {
            variables_reference: parent_ref,
            name: name.to_string(),
        });
        self.view.prompt_overlay.open_local_input_box(
            "local:debug.setVariable",
            Some(format!("Set Value for {name}")),
            Some("Enter new variable value".to_string()),
            Some(current.to_string()),
            Some(current.to_string()),
        );
        self.sync_focus_context_keys();
    }

    fn prompt_set_debug_variable(&mut self) {
        if let Some((pref, name)) = self.view.debug_sidebar.editing_variable.clone() {
            let current = self
                .view
                .debug_sidebar
                .session
                .variables
                .get(&pref)
                .and_then(|vars| vars.iter().find(|v| v.name == name))
                .map(|v| v.value.clone())
                .unwrap_or_default();
            self.open_set_variable_input(pref, &name, &current);
            return;
        }
        let vars = self.visible_debug_variables();
        match vars.len() {
            0 => {
                self.view.notifications.push_builtin_info(
                    "builtin:debugNoVariables",
                    "No active debug variables available to modify.",
                    &[],
                );
            }
            1 => {
                let (pref, var) = &vars[0];
                self.open_set_variable_input(*pref, &var.name, &var.value);
            }
            _ => {
                let items: Vec<Value> = vars
                    .into_iter()
                    .map(|(pref, v)| {
                        json!({
                            "label": v.name,
                            "description": v.value,
                            "variablesReference": pref,
                            "name": v.name,
                            "currentValue": v.value,
                        })
                    })
                    .collect();
                self.pending_local_prompt = Some(PendingLocalPrompt::DebugSetVariablePick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "local:debug.setVariablePick",
                    Some("Set Variable Value".to_string()),
                    Some("Select a variable to edit".to_string()),
                    items,
                );
                self.sync_focus_context_keys();
            }
        }
    }

    fn add_debug_watch_expression(&mut self) {
        let candidate = if let Some((pref, name)) = &self.view.debug_sidebar.editing_variable {
            self.view
                .debug_sidebar
                .session
                .variables
                .get(pref)
                .and_then(|vars| vars.iter().find(|v| v.name == *name))
                .map(|v| v.evaluate_name.clone().unwrap_or_else(|| v.name.clone()))
        } else if self.view.focused_region == FocusedRegion::Editor {
            self.view.editor_area.active_editor().and_then(|ed| {
                let primary = ed.cursor_state.primary();
                if primary.is_empty() {
                    return None;
                }
                let buf = ed.buffer.read();
                let s = primary.start();
                let e = primary.end();
                let so = buf.position_to_offset(s.line, s.column);
                let eo = buf.position_to_offset(e.line, e.column);
                let text = buf.get_range(so.min(eo), so.max(eo));
                let trimmed = text.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            })
        } else {
            self.visible_debug_variables()
                .into_iter()
                .next()
                .map(|(_, v)| v.evaluate_name.unwrap_or(v.name))
        };
        if let Some(expr) = candidate {
            if let Some(id) = self.view.debug_sidebar.watch.add_expression(&expr) {
                self.view.debug_sidebar.watch.collapsed = false;
                self.handle_debug_extended_action(DebugExtendedAction::EvaluateWatch {
                    id,
                    expression: expr,
                });
            }
        } else {
            self.pending_local_prompt = Some(PendingLocalPrompt::DebugAddWatchInput);
            self.view.prompt_overlay.open_local_input_box(
                "local:debug.addWatch",
                Some("Add Watch Expression".to_string()),
                Some("Expression to watch".to_string()),
                Some("variable".to_string()),
                None,
            );
            self.sync_focus_context_keys();
        }
    }

    fn remove_debug_watch_expression(&mut self) {
        if let Some(editing_id) = self.view.debug_sidebar.watch.editing_id {
            self.view.debug_sidebar.watch.remove_expression(editing_id);
            return;
        }
        let exprs = &self.view.debug_sidebar.watch.expressions;
        match exprs.len() {
            0 => {}
            1 => {
                let id = exprs[0].id;
                self.view.debug_sidebar.watch.remove_expression(id);
            }
            _ => {
                let items: Vec<Value> = exprs
                    .iter()
                    .map(|w| {
                        json!({
                            "label": w.expression,
                            "description": w.display_value(),
                            "watchId": w.id,
                        })
                    })
                    .collect();
                self.pending_local_prompt = Some(PendingLocalPrompt::DebugRemoveWatchPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "local:debug.removeWatch",
                    Some("Remove Watch Expression".to_string()),
                    Some("Select a watch expression to remove".to_string()),
                    items,
                );
                self.sync_focus_context_keys();
            }
        }
    }

    /// F5 with no launch configuration and no attached adapter (hand-test notes T1): reload
    /// launch.json in case it changed, and when it still has nothing to run open VS Code's
    /// `Select debugger` list, which starts the chosen debugger on the current file without
    /// writing launch.json. Returns `true` when it opened that list.
    pub(crate) fn prompt_if_debugging_not_configured(&mut self, no_debug: bool) -> bool {
        if self.dap_client.is_some() {
            return false;
        }
        self.reload_launch_configurations();
        if !self.view.debug_sidebar.launch_configurations.is_empty() {
            return false;
        }
        self.open_select_debugger(debug_setup::DebugSetupGoal::Start { no_debug });
        true
    }

    /// `Debug: Open 'launch.json'` opens the file when it has configurations; otherwise, like
    /// `Add Configuration...` and "Create launch.json", it asks for the debugger and writes a
    /// working entry for it (hand-test notes T2).
    pub(super) fn configure_launch_json(&mut self, add: bool) {
        let path = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.join(".vscode").join("launch.json"));
        let has_entries = path.as_deref().is_some_and(|p| {
            p.parent()
                .and_then(Path::parent)
                .and_then(|root| rustcode_protocols::dap::load_launch_json(root).ok())
                .is_some_and(|f| !f.configurations.is_empty() || !f.compounds.is_empty())
        });
        if !add && has_entries {
            self.open_launch_json(false);
        } else {
            self.open_select_debugger(debug_setup::DebugSetupGoal::WriteLaunchJson);
        }
    }

    pub(super) fn open_launch_json(&mut self, place_cursor_in_configs: bool) {
        let Some(root) = self.view.workspace.folders().first().map(|f| f.path.clone()) else {
            self.view.notifications.push_builtin_info(
                "builtin:launchJsonNoFolder",
                "Open a folder to configure debugging in launch.json.",
                &[],
            );
            return;
        };
        let path = root.join(".vscode").join("launch.json");
        if !path.exists() {
            let active_lang = self
                .view
                .editor_area
                .active_editor()
                .and_then(|ed| ed.document.as_ref())
                .map(|d| d.read().language_id.clone());
            let template = launch_json_template(active_lang.as_deref(), &root);
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::write(&path, &template).is_err() {
                return;
            }
        }
        self.open_path(&path, false);
        if place_cursor_in_configs {
            if let Some(ed) = self.view.editor_area.active_editor_mut() {
                let target_pos = {
                    let text = ed.text();
                    text.find("\"configurations\"").map(|idx| {
                        let bracket = text[idx..].find('[').map_or(idx, |rel| idx + rel + 1);
                        let (line, col) = ed.buffer.read().offset_to_position(bracket);
                        Position::new(line, col)
                    })
                };
                if let Some(pos) = target_pos {
                    ed.jump_to_position_and_unfold(pos);
                }
            }
        }
        self.view.focused_region = FocusedRegion::Editor;
    }

    // ── Terminal & Tasks ──────────────────────────────────────────────────

    fn active_terminal_id(&mut self) -> Option<String> {
        if self.view.terminal_panel.manager.active_terminal().is_none() {
            let cwd = self.view.workspace.folders().first().map(|f| f.path.clone());
            self.view.terminal_panel.ensure_default_terminal(cwd);
        }
        self.show_terminal_panel();
        self.view
            .terminal_panel
            .manager
            .active_terminal()
            .map(|t| t.id.clone())
    }

    /// VS Code sends the selection, or the current line when nothing is selected.
    fn run_selection_in_terminal(&mut self) {
        let Some(editor) = self.view.editor_area.active_editor() else {
            return;
        };
        let primary = editor.cursor_state.primary();
        let text = {
            let buffer = editor.buffer.read();
            if primary.is_empty() {
                buffer
                    .get_line_content(primary.active.line)
                    .unwrap_or_default()
                    .to_string()
            } else {
                let (s, e) = (primary.start(), primary.end());
                let start = buffer.position_to_offset(s.line, s.column);
                let end = buffer.position_to_offset(e.line, e.column);
                buffer.get_range(start.min(end), start.max(end))
            }
        };
        if text.trim().is_empty() {
            return;
        }
        if let Some(id) = self.active_terminal_id() {
            let _ = self
                .view
                .terminal_panel
                .send_text_to_terminal(&id, &text, true);
        }
    }

    /// VS Code sends the active file's path into the terminal and executes it.
    fn run_active_file_in_terminal(&mut self) {
        let Some(path) = self.command_target_path(false) else {
            return;
        };
        if self.active_needs_save_as() {
            return;
        }
        let text = path.to_string_lossy();
        let quoted = if text.contains(' ') {
            format!("\"{text}\"")
        } else {
            text.into_owned()
        };
        if let Some(id) = self.active_terminal_id() {
            let _ = self
                .view
                .terminal_panel
                .send_text_to_terminal(&id, &quoted, true);
        }
    }

    fn show_running_tasks_picker(&mut self) {
        self.poll_tasks();
        let active = self.task_runner.active_executions();
        if active.is_empty() {
            self.view.notifications.push_builtin_info(
                "builtin:noRunningTasks",
                "There are no running tasks.",
                &[],
            );
            return;
        }
        let items: Vec<Value> = active
            .iter()
            .map(|e| {
                let desc = e
                    .process_id
                    .map(|p| format!("{} (pid {p})", e.exec_id))
                    .unwrap_or_else(|| e.exec_id.clone());
                json!({
                    "label": e.label,
                    "description": desc,
                    "execId": e.exec_id,
                    "channelId": e.channel_id,
                    "terminalId": e.terminal_id,
                })
            })
            .collect();
        self.pending_local_prompt = Some(PendingLocalPrompt::TaskShowRunningPick);
        self.view.prompt_overlay.open_local_quick_pick(
            "local:tasks.showRunning",
            Some("Running Tasks".to_string()),
            Some("Select a running task to view its output".to_string()),
            items,
        );
        self.sync_focus_context_keys();
    }
}

/// Reveal `path` selected in the OS file manager (Explorer, Finder, or Linux default).
fn reveal_in_file_manager(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let folder = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        let _ = std::process::Command::new("xdg-open").arg(folder).spawn();
    }
}

pub(crate) const DEBUG_NOT_CONFIGURED_ID: &str = "builtin:debugNotConfigured";
pub(crate) const DEBUG_CREATE_LAUNCH_JSON: &str = "Create launch.json";
pub(crate) const DEBUG_FIND_EXTENSIONS: &str = "Find Debugger Extensions";

/// Starter `launch.json` for the active file's language, or the workspace's project kind
/// (Cargo, Python, Node), so Add Configuration doesn't leave an empty list (hand-test note T2).
fn launch_json_template(active_lang: Option<&str>, root: &std::path::Path) -> String {
    let rust = r#"{
			"type": "lldb",
			"request": "launch",
			"name": "Debug executable",
			"cargo": {
				"args": ["build"]
			},
			"args": [],
			"cwd": "${workspaceFolder}"
		}"#;
    let python = r#"{
			"name": "Python Debugger: Current File",
			"type": "debugpy",
			"request": "launch",
			"program": "${file}",
			"console": "integratedTerminal"
		}"#;
    let node = r#"{
			"type": "node",
			"request": "launch",
			"name": "Launch Program",
			"skipFiles": ["<node_internals>/**"],
			"program": "${file}"
		}"#;
    let config = match active_lang {
        Some("rust") => Some(rust),
        Some("python") => Some(python),
        Some("javascript" | "typescript" | "javascriptreact" | "typescriptreact") => Some(node),
        _ if root.join("Cargo.toml").is_file() => Some(rust),
        _ if root.join("pyproject.toml").is_file() || root.join("requirements.txt").is_file() => {
            Some(python)
        }
        _ if root.join("package.json").is_file() => Some(node),
        _ => None,
    };
    let configurations = match config {
        Some(c) => format!("[\n\t\t{c}\n\t]"),
        None => "[]".to_string(),
    };
    format!(
        "{{\n\
         \t// Use IntelliSense to learn about possible attributes.\n\
         \t// Hover to view descriptions of existing attributes.\n\
         \t// For more information, visit: https://go.microsoft.com/fwlink/?linkid=830387\n\
         \t\"version\": \"0.2.0\",\n\
         \t\"configurations\": {configurations}\n\
         }}\n"
    )
}


/// `true` when the text before an abbreviation leaves the cursor inside an open HTML tag,
/// such as `<div cla|`, where `Tab` must not expand.
fn cursor_inside_html_tag(before: &str) -> bool {
    matches!((before.rfind('<'), before.rfind('>')), (Some(open), close) if close.is_none_or(|c| c < open))
}

/// VS Code's check before `Tab` expands an HTML abbreviation: it starts and ends with
/// characters an abbreviation can have, and a bare word must be a known tag name, so
/// ordinary words in text are left alone.
fn is_html_abbreviation_for_tab(abbr: &str) -> bool {
    let starts_ok = abbr
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '!' | '(' | '[' | '#' | '.' | '{'));
    let ends_ok = abbr.chars().last().is_some_and(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '!' | ')' | ']' | '#' | '.' | '}' | '*' | '$')
    });
    if !starts_ok || !ends_ok {
        return false;
    }
    if abbr.chars().all(|c| c.is_ascii_alphanumeric()) {
        return abbr == "!" || EMMET_TAB_TAG_NAMES.contains(&abbr.to_ascii_lowercase().as_str());
    }
    abbr == "!" || abbr.chars().any(|c| matches!(c, '>' | '+' | '*' | '.' | '#' | '[' | '{' | '^' | '('))
}

const EMMET_TAB_TAG_NAMES: &[&str] = &[
    "a", "abbr", "address", "article", "aside", "audio", "b", "blockquote", "body", "br",
    "button", "canvas", "caption", "code", "col", "dd", "details", "dialog", "div", "dl", "dt",
    "em", "fieldset", "figcaption", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5",
    "h6", "head", "header", "hr", "html", "i", "iframe", "img", "input", "label", "legend",
    "li", "link", "main", "meta", "nav", "ol", "option", "p", "pre", "section", "select",
    "small", "span", "strong", "style", "summary", "table", "tbody", "td", "textarea", "tfoot",
    "th", "thead", "title", "tr", "u", "ul", "video",
];

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_protocols::dap::Source;

    fn make_window() -> WorkbenchWindow {
        WorkbenchWindow::default()
    }

    #[test]
    fn menu_and_palette_commands_are_registered_with_titles() {
        let win = make_window();
        let all = WorkbenchWindow::all_phase4_to_6_command_ids();
        for &id in PARITY_COMMAND_IDS {
            assert!(
                parity_command_title(id).is_some(),
                "missing palette title for {id}"
            );
            assert!(
                all.contains(&id),
                "missing from all_phase4_to_6_command_ids: {id}"
            );
            assert!(
                win.commands.has_command(id),
                "not registered in CommandRegistry: {id}"
            );
        }
    }

    #[test]
    fn focus_second_group_creates_split_and_close_empty_group_removes_it() {
        let mut win = make_window();
        win.open_file("file:///a.rs", "a.rs", "fn a() {}", false);
        assert_eq!(win.view.editor_area.model.groups.len(), 1);

        win.handle_builtin_command_effects("workbench.action.focusSecondEditorGroup");
        assert_eq!(win.view.editor_area.model.groups.len(), 2);
        assert!(win
            .view
            .editor_area
            .model
            .current_group_ref()
            .tabs
            .is_empty());

        // Ctrl+W inside an empty split group closes that split group.
        win.handle_builtin_command_effects("workbench.action.closeActiveEditor");
        assert_eq!(win.view.editor_area.model.groups.len(), 1);
    }

    #[test]
    fn spatial_group_focus_uses_grid_geometry() {
        let mut win = make_window();
        win.open_file("file:///a.rs", "a.rs", "a", false);
        let g1 = win.view.editor_area.model.active_group_id();
        win.handle_builtin_command_effects("workbench.action.editorLayoutTwoByTwoGrid");
        assert_eq!(win.view.editor_area.model.groups.len(), 4);
        assert_eq!(win.view.editor_area.model.active_group_id(), g1);

        win.handle_builtin_command_effects("workbench.action.focusRightGroup");
        let top_right = win.view.editor_area.model.active_group_id();
        assert_ne!(top_right, g1);

        win.handle_builtin_command_effects("workbench.action.focusBelowGroup");
        let bottom_right = win.view.editor_area.model.active_group_id();
        assert_ne!(bottom_right, top_right);

        win.handle_builtin_command_effects("workbench.action.focusLeftGroup");
        let bottom_left = win.view.editor_area.model.active_group_id();
        assert_ne!(bottom_left, bottom_right);
        assert_ne!(bottom_left, g1);

        win.handle_builtin_command_effects("workbench.action.focusAboveGroup");
        assert_eq!(win.view.editor_area.model.active_group_id(), g1);
    }

    #[test]
    fn tab_navigation_move_keep_and_close_preserve_pinned_tabs() {
        let mut win = make_window();
        win.open_file("file:///1.rs", "1.rs", "one", false);
        win.open_file("file:///2.rs", "2.rs", "two", true);
        assert!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .is_preview
        );
        // Un-preview via keepEditor so opening subsequent tabs does not replace 2.rs.
        win.handle_builtin_command_effects("workbench.action.keepEditor");
        assert!(
            !win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .is_preview
        );
        win.open_file("file:///3.rs", "3.rs", "three", false);
        win.open_file("file:///4.rs", "4.rs", "four", false);

        // Open by 1-based index
        win.handle_builtin_command_effects("workbench.action.openEditorAtIndex2");
        assert_eq!(
            win.view.editor_area.model.current_group_ref().active_tab().unwrap().uri,
            "file:///2.rs"
        );

        // Pin tab 1, jump to tab 2, closeOtherEditors keeps tab 1 (pinned) and tab 2 (active)
        win.handle_builtin_command_effects("workbench.action.openEditorAtIndex1");
        win.handle_builtin_command_effects("workbench.action.pinEditor");
        win.handle_builtin_command_effects("workbench.action.openEditorAtIndex2");
        win.handle_builtin_command_effects("workbench.action.closeOtherEditors");
        let remaining: Vec<&str> = win
            .view
            .editor_area
            .model
            .current_group_ref()
            .tabs
            .iter()
            .map(|t| t.uri.as_str())
            .collect();
        assert_eq!(remaining, vec!["file:///1.rs", "file:///2.rs"]);
    }

    #[test]
    fn tab_context_target_acts_on_inactive_right_clicked_tab() {
        let mut win = make_window();
        win.open_file("file:///a.rs", "a.rs", "a", false);
        win.open_file("file:///b.rs", "b.rs", "b", false);
        let gid = win.view.editor_area.model.active_group_id();
        assert_eq!(
            win.view.editor_area.model.current_group_ref().active_tab().unwrap().uri,
            "file:///b.rs"
        );

        // Simulate context menu command targeting inactive tab a.rs
        win.active_tab_context_target = Some(crate::context_menu::TabContextTarget {
            group_id: gid,
            tab_index: 0,
            uri: "file:///a.rs".to_string(),
            path: Some(PathBuf::from("/a.rs")),
            is_pinned: false,
            is_preview: false,
        });
        win.handle_builtin_command_effects("copyFilePath");
        assert_eq!(win.clipboard_backend.read_text().unwrap(), "/a.rs");

        win.handle_builtin_command_effects("workbench.action.pinEditor");
        assert!(win.view.editor_area.model.current_group_ref().tabs[0].is_pinned);
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///b.rs"
        );
        win.active_tab_context_target = None;
    }

    #[test]
    fn focus_next_and_previous_part_cycle_visible_regions() {
        let mut win = make_window();
        win.view.layout.mutate(|l| {
            l.sidebar_visible = true;
            l.panel_visible = true;
            l.secondary_sidebar_visible = true;
            l.status_bar_visible = true;
            l.activity_bar_visible = true;
            l.activity_bar_location = crate::layout::ActivityBarLocation::Default;
        });
        win.view.focused_region = FocusedRegion::Editor;
        win.view.secondary_sidebar_focused = false;
        win.view.sync_chrome_focus();

        // Forward (F6): Editor -> Panel -> Secondary Side Bar -> Status Bar -> Activity Bar -> Primary Side Bar -> Editor
        let expected_forward = [
            (FocusedRegion::Panel, false),
            (FocusedRegion::Sidebar, true),
            (FocusedRegion::StatusBar, false),
            (FocusedRegion::ActivityBar, false),
            (FocusedRegion::Sidebar, false),
            (FocusedRegion::Editor, false),
        ];
        for (region, secondary) in expected_forward {
            win.handle_builtin_command_effects("workbench.action.focusNextPart");
            assert_eq!(win.view.focused_region, region);
            assert_eq!(win.view.secondary_sidebar_focused, secondary);
            assert_eq!(
                win.view.status_bar.is_focused,
                region == FocusedRegion::StatusBar
            );
            assert_eq!(
                win.view.activity_bar.is_focused,
                region == FocusedRegion::ActivityBar
            );
            if matches!(region, FocusedRegion::StatusBar | FocusedRegion::ActivityBar) {
                assert_eq!(win.context_keys.get("editorTextFocus"), Some(json!(false)));
            }
        }

        // Reverse (Shift+F6): Editor -> Primary Side Bar -> Activity Bar -> Status Bar -> Secondary Side Bar -> Panel -> Editor
        let expected_reverse = [
            (FocusedRegion::Sidebar, false),
            (FocusedRegion::ActivityBar, false),
            (FocusedRegion::StatusBar, false),
            (FocusedRegion::Sidebar, true),
            (FocusedRegion::Panel, false),
            (FocusedRegion::Editor, false),
        ];
        for (region, secondary) in expected_reverse {
            win.handle_builtin_command_effects("workbench.action.focusPreviousPart");
            assert_eq!(win.view.focused_region, region);
            assert_eq!(win.view.secondary_sidebar_focused, secondary);
        }

        // Hidden parts (including compact Activity Bar when primary sidebar is hidden) are skipped
        win.view.layout.mutate(|l| {
            l.panel_visible = true;
            l.secondary_sidebar_visible = false;
            l.status_bar_visible = false;
            l.sidebar_visible = false;
            l.set_activity_bar_location(crate::layout::ActivityBarLocation::Top);
        });
        win.view.focused_region = FocusedRegion::Editor;
        win.handle_builtin_command_effects("workbench.action.focusNextPart");
        assert_eq!(win.view.focused_region, FocusedRegion::Panel);
        win.handle_builtin_command_effects("workbench.action.focusNextPart");
        assert_eq!(win.view.focused_region, FocusedRegion::Editor);

        // StatusBar and ActivityBar genuinely handle keyboard navigation while focused
        win.view.layout.mutate(|l| {
            l.panel_visible = false;
            l.status_bar_visible = true;
            l.sidebar_visible = true;
            l.set_activity_bar_location(crate::layout::ActivityBarLocation::Default);
        });
        win.view.status_bar.model.set_item(crate::statusbar::StatusBarItem {
            id: "test.left".to_string(),
            text: "Left".to_string(),
            tooltip: None,
            command: Some("test.cmdLeft".to_string()),
            alignment: crate::statusbar::StatusBarAlignment::Left,
            priority: 100,
        });
        win.view.status_bar.model.set_item(crate::statusbar::StatusBarItem {
            id: "test.right".to_string(),
            text: "Right".to_string(),
            tooltip: None,
            command: Some("test.cmdRight".to_string()),
            alignment: crate::statusbar::StatusBarAlignment::Right,
            priority: 100,
        });
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        win.view.focused_region = FocusedRegion::Editor;
        win.handle_builtin_command_effects("workbench.action.focusNextPart");
        assert_eq!(win.view.focused_region, FocusedRegion::StatusBar);
        let initial_sb_idx = win.view.status_bar.focused_item_index.unwrap();
        let right = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none()));
        assert_eq!(
            win.view.handle_event(&right, bounds),
            rustcode_platform::render::EventResult::Consumed
        );
        assert_ne!(win.view.status_bar.focused_item_index, Some(initial_sb_idx));

        win.handle_builtin_command_effects("workbench.action.focusNextPart");
        assert_eq!(win.view.focused_region, FocusedRegion::ActivityBar);
        let initial_ab_idx = win.view.activity_bar.focused_item_index.unwrap();
        let down = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none()));
        assert_eq!(
            win.view.handle_event(&down, bounds),
            rustcode_platform::render::EventResult::Consumed
        );
        assert_ne!(win.view.activity_bar.focused_item_index, Some(initial_ab_idx));
    }

    #[test]
    fn debug_breakpoints_watch_and_call_stack_commands_mutate_state() {
        let mut win = make_window();
        win.open_file("file:///main.rs", "main.rs", "fn main() {\n    let x = 1;\n}\n", false);
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(1, 4));

        // Toggle breakpoint on line 2
        win.handle_builtin_command_effects("editor.debug.action.toggleBreakpoint");
        assert_eq!(
            win.view
                .debug_sidebar
                .breakpoints_state
                .source_breakpoints
                .len(),
            1
        );

        // Disable & enable all breakpoints
        win.handle_builtin_command_effects("workbench.debug.viewlet.action.disableAllBreakpoints");
        assert!(!win.view.debug_sidebar.breakpoints_state.global_enabled);
        assert!(
            !win.view.debug_sidebar.breakpoints_state.source_breakpoints[0].enabled
        );
        win.handle_builtin_command_effects("workbench.debug.viewlet.action.enableAllBreakpoints");
        assert!(win.view.debug_sidebar.breakpoints_state.global_enabled);
        assert!(
            win.view.debug_sidebar.breakpoints_state.source_breakpoints[0].enabled
        );

        // Remove all breakpoints
        win.handle_builtin_command_effects("workbench.debug.viewlet.action.removeAllBreakpoints");
        assert!(win
            .view
            .debug_sidebar
            .breakpoints_state
            .source_breakpoints
            .is_empty());
        assert!(win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .breakpoints
            .is_empty());

        // Hand-test note T1: with nothing configured, F5 asks which debugger to use.
        assert!(win.view.debug_sidebar.launch_configurations.is_empty());
        win.handle_builtin_command_effects("workbench.action.debug.start");
        assert!(!win.pending_debug_start);
        assert_eq!(
            win.view.prompt_overlay.active_prompt().map(|p| p.id).as_deref(),
            Some(debug_setup::SELECT_DEBUGGER_PICK_ID)
        );
        win.view.prompt_overlay.close_local_prompt();
        win.pending_local_prompt = None;
        win.view
            .debug_sidebar
            .launch_configurations
            .push(rustcode_protocols::dap::LaunchConfiguration {
                name: "Launch".to_string(),
                adapter_type: "lldb".to_string(),
                request: "launch".to_string(),
                program: None,
                args: Vec::new(),
                cwd: None,
                env: HashMap::new(),
                stop_on_entry: None,
                pre_launch_task: None,
                extra: serde_json::Map::new(),
            });

        // Run without debugging sets both pending flags; subsequent debug.start clears noDebug
        win.handle_builtin_command_effects("workbench.action.debug.run");
        assert!(win.pending_debug_start);
        assert!(win.pending_debug_no_debug);
        win.handle_builtin_command_effects("workbench.action.debug.start");
        assert!(win.pending_debug_start);
        assert!(!win.pending_debug_no_debug);

        // Copy call stack
        win.view.debug_sidebar.session.call_stack = vec![StackFrame {
            id: 1,
            name: "main".to_string(),
            source: Some(Source {
                name: Some("main.rs".to_string()),
                path: Some("/src/main.rs".to_string()),
                source_reference: None,
            }),
            line: 2,
            column: 5,
        }];
        win.handle_builtin_command_effects("debug.copyStackTrace");
        assert_eq!(
            win.clipboard_backend.read_text().unwrap(),
            "main (/src/main.rs:2:5)"
        );
    }

    fn press_tab_at_end(win: &mut WorkbenchWindow, uri: &str, name: &str, text: &str) -> String {
        win.open_file(uri, name, text, false);
        let last = text.lines().count().saturating_sub(1);
        let col = text.lines().last().map_or(0, |l| l.chars().count());
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(last, col));
        win.view.focused_region = FocusedRegion::Editor;
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none())),
            bounds,
        );
        win.view.editor_area.active_editor().unwrap().text()
    }

    #[test]
    fn tab_expands_emmet_abbreviation_in_html() {
        let mut win = make_window();
        let text = press_tab_at_end(&mut win, "file:///index.html", "index.html", "  ul>li*3");
        assert!(text.starts_with("  <ul>\n"), "got {text:?}");
        assert_eq!(text.matches("<li></li>").count(), 3);
        assert!(text.ends_with("\n  </ul>"), "later lines keep the indentation: {text:?}");
    }

    /// Hand-test note E5: with the suggest list open on `ul>li*3`, the Emmet entry comes
    /// first (no `h3` for the `3`) and `Tab` expands the whole abbreviation.
    #[test]
    fn tab_with_suggest_list_open_expands_the_whole_emmet_abbreviation() {
        for (line, wanted) in [
            ("ul>li*3", "<ul>\n  <li></li>\n  <li></li>\n  <li></li>\n</ul>"),
            ("<p>div.box", "<p><div class=\"box\"></div>"),
            ("p#x", "<p id=\"x\"></p>"),
            ("a[href]", "<a href=\"\"></a>"),
            (
                "ul>li.item$*2",
                "<ul>\n  <li class=\"item1\"></li>\n  <li class=\"item2\"></li>\n</ul>",
            ),
        ] {
            let mut win = make_window();
            let uri = "file:///index.html";
            win.open_file(uri, "index.html", line, false);
            let end = Position::new(0, line.chars().count());
            win.view
                .editor_area
                .active_editor_mut()
                .unwrap()
                .set_primary_position(end);
            win.trigger_builtin_completions_fallback(uri, "html", end, None);
            let ed = win.view.editor_area.active_editor().unwrap();
            assert!(ed.autocomplete.is_visible, "{line}: list open");
            let labels: Vec<&str> = ed
                .autocomplete
                .filtered_items
                .iter()
                .map(|(item, _)| item.label.as_str())
                .collect();
            let abbr = &line[rustcode_protocols::lsp::emmet_html_abbreviation_start(line)..];
            assert_eq!(labels, vec![abbr], "{line}: only the Emmet entry");

            win.view.focused_region = FocusedRegion::Editor;
            let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
            win.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none())),
                bounds,
            );
            let ed = win.view.editor_area.active_editor().unwrap();
            assert_eq!(ed.text(), wanted, "{line}");
            assert!(!ed.autocomplete.is_visible);
        }
    }

    /// Enter on the Emmet entry replaces the whole abbreviation too.
    #[test]
    fn accepting_the_emmet_suggestion_replaces_the_whole_abbreviation() {
        let mut win = make_window();
        let uri = "file:///index.html";
        win.open_file(uri, "index.html", "  ul>li*2", false);
        let end = Position::new(0, 9);
        let ed = win.view.editor_area.active_editor_mut().unwrap();
        ed.set_primary_position(end);
        win.trigger_builtin_completions_fallback(uri, "html", end, None);
        let ed = win.view.editor_area.active_editor_mut().unwrap();
        assert!(ed.commit_autocomplete());
        assert_eq!(ed.text(), "  <ul>\n    <li></li>\n    <li></li>\n  </ul>");
    }

    /// Hand-test note L1: choosing `display` writes `display: |;` and lists its values.
    #[test]
    fn choosing_a_css_property_lists_its_values() {
        let mut win = make_window();
        let uri = "file:///style.css";
        win.open_file(uri, "style.css", "a {\n  disp\n}", false);
        let end = Position::new(1, 6);
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(end);
        win.trigger_builtin_completions_fallback(uri, "css", end, None);
        let selected = win.view.editor_area.active_editor().and_then(|ed| {
            ed.autocomplete.selected_item().map(|item| item.label.clone())
        });
        assert_eq!(selected.as_deref(), Some("display"));

        win.view.focused_region = FocusedRegion::Editor;
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        let ed = win.view.editor_area.active_editor().unwrap();
        assert_eq!(ed.text(), "a {\n  display: ;\n}");
        assert_eq!(ed.primary_position(), Position::new(1, 11));
        assert!(ed.autocomplete.is_visible, "the value list opens at once");
        let labels: Vec<&str> = ed
            .autocomplete
            .filtered_items
            .iter()
            .map(|(item, _)| item.label.as_str())
            .collect();
        for value in ["block", "flex", "grid", "none"] {
            assert!(labels.contains(&value), "{value} in {labels:?}");
        }
    }

    #[test]
    fn tab_expands_emmet_abbreviation_in_css() {
        let mut win = make_window();
        let text = press_tab_at_end(&mut win, "file:///style.css", "style.css", "a {\n  df");
        assert_eq!(text, "a {\n  display: flex;");
    }

    #[test]
    fn tab_after_plain_word_or_inside_tag_still_indents() {
        let mut win = make_window();
        let text = press_tab_at_end(&mut win, "file:///a.html", "a.html", "hello");
        assert!(text.starts_with("hello") && !text.contains('<'), "got {text:?}");
        assert!(text.len() > "hello".len(), "Tab must still insert indentation");

        let text = press_tab_at_end(&mut win, "file:///b.html", "b.html", "<div span");
        assert!(text.starts_with("<div span") && !text.contains("</"), "got {text:?}");

        let text = press_tab_at_end(&mut win, "file:///c.rs", "c.rs", "ul>li");
        assert!(!text.contains('<'), "no Emmet outside HTML and CSS: {text:?}");
    }

    #[test]
    fn emmet_expand_and_last_edit_location_and_devtools_toggle() {
        let mut win = make_window();
        win.open_file("file:///index.html", "index.html", "div.box", false);
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 7));
        win.handle_builtin_command_effects("editor.emmet.action.expandAbbreviation");
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "<div class=\"box\"></div>"
        );
        assert!(win.last_edit_location.is_some());

        // Switch away and jump back to last edit location
        win.open_file("file:///other.rs", "other.rs", "fn other() {}", false);
        win.handle_builtin_command_effects("workbench.action.navigateToLastEditLocation");
        assert_eq!(
            win.view.editor_area.model.current_group_ref().active_tab().unwrap().uri,
            "file:///index.html"
        );

        // Toggle Developer Tools opens and closes cleanly
        win.handle_builtin_command_effects("workbench.action.toggleDevTools");
        assert!(win.view.editor_area.editors.contains_key(DEVTOOLS_URI));
        win.handle_builtin_command_effects("workbench.action.toggleDevTools");
        assert!(!win.view.editor_area.editors.contains_key(DEVTOOLS_URI));

        // Process Explorer opens real diagnostic tab
        win.handle_builtin_command_effects("workbench.action.openProcessExplorer");
        assert!(win.view.editor_area.editors.contains_key(PROCESS_EXPLORER_URI));
    }

    #[test]
    fn clear_recent_files_and_close_folder_and_runtime_ctrl_k_o() {
        let dir = tempfile::tempdir().unwrap();
        let mut win = make_window();
        win.storage_backend.add_recent_workspace(dir.path()).unwrap();
        assert_eq!(win.visible_recent_workspaces().len(), 1);

        win.handle_builtin_command_effects("workbench.action.clearRecentFiles");
        assert!(win.visible_recent_workspaces().is_empty());

        // Re-opening the folder un-clears it
        win.open_workspace(dir.path());
        assert_eq!(win.visible_recent_workspaces().len(), 1);
        assert_eq!(win.view.workspace.folders().len(), 1);

        // Close folder empties workspace
        win.confirm_dirty_close = false;
        win.handle_builtin_command_effects("workbench.action.closeFolder");
        assert!(win.view.workspace.folders().is_empty());

        // Runtime default for Ctrl+K O is copyEditorToNewWindow (not moveEditorToNewWindow)
        assert_eq!(
            win.keybindings
                .lookup_keybinding("workbench.action.copyEditorToNewWindow")
                .as_deref(),
            Some("Ctrl+K O")
        );
        assert!(win
            .keybindings
            .lookup_keybinding("workbench.action.moveEditorToNewWindow")
            .is_none());
    }

    #[test]
    fn input_focus_blocks_explorer_delete_and_f2_when_typing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keep.txt");
        std::fs::write(&file, "hello").unwrap();

        let kb = KeybindingService::new();
        kb.load_keybindings_json(
            r#"[
                {"key":"delete","command":"deleteFile","when":"filesExplorerFocus && foldersViewVisible && !explorerResourceIsRoot && !inputFocus"},
                {"key":"f2","command":"renameFile","when":"filesExplorerFocus && foldersViewVisible && !explorerResourceIsRoot && !inputFocus"}
            ]"#,
        )
        .unwrap();
        let mut win = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        win.open_workspace(dir.path());
        win.view.explorer.model.selected_path = Some(file);
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        // In Search sidebar input, Delete must NOT trigger Explorer delete prompt
        win.view.layout.mutate(|l| {
            l.sidebar_visible = true;
            l.active_sidebar_view = "search".to_string();
        });
        win.view.focused_region = FocusedRegion::Sidebar;
        win.view.search_view.focused_input = SearchInputFocus::Query;
        win.sync_when_context_keys();
        assert_eq!(win.context_keys.get("inputFocus"), Some(json!(true)));
        assert_eq!(
            win.context_keys.get("filesExplorerFocus"),
            Some(json!(false))
        );
        let del = InputEvent::KeyDown(KeyEvent::new(KeyCode::Delete, Modifiers::none()));
        let f2 = InputEvent::KeyDown(KeyEvent::new(KeyCode::F2, Modifiers::none()));
        win.dispatch_event(&del, bounds);
        win.dispatch_event(&f2, bounds);
        assert!(!win.view.explorer.is_input_active());

        // In SCM commit input box, Delete & F2 must NOT trigger Explorer actions either
        win.view.layout.mutate(|l| l.active_sidebar_view = "scm".to_string());
        win.view.scm_view.commit_input_focused = true;
        win.sync_when_context_keys();
        assert_eq!(win.context_keys.get("inputFocus"), Some(json!(true)));
        assert_eq!(
            win.context_keys.get("filesExplorerFocus"),
            Some(json!(false))
        );
        win.dispatch_event(&del, bounds);
        win.dispatch_event(&f2, bounds);
        assert!(!win.view.explorer.is_input_active());
        win.view.scm_view.commit_input_focused = false;

        // In Explorer tree (not renaming), filesExplorerFocus is true and inputFocus is false
        win.view.layout.mutate(|l| l.active_sidebar_view = "explorer".to_string());
        win.view.focused_region = FocusedRegion::Sidebar;
        win.sync_when_context_keys();
        assert_eq!(win.context_keys.get("inputFocus"), Some(json!(false)));
        assert_eq!(win.context_keys.get("filesExplorerFocus"), Some(json!(true)));
    }

    #[test]
    fn numpad_scan_codes_resolve_zoom_keybindings() {
        let kb = KeybindingService::new();
        kb.load_keybindings_json(
            r#"[
                {"key":"ctrl+0","command":"workbench.action.focusSideBar"},
                {"key":"ctrl+numpad0","command":"workbench.action.zoomReset"},
                {"key":"ctrl+numpad_add","command":"workbench.action.zoomIn"},
                {"key":"ctrl+numpad_subtract","command":"workbench.action.zoomOut"}
            ]"#,
        )
        .unwrap();
        let mut win = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        };
        let add = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('+'), ctrl));
        let sub = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('-'), ctrl));
        let zero = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('0'), ctrl));

        win.dispatch_event_with_scan_code(&add, Some("NumpadAdd"), bounds);
        assert_eq!(win.view.layout.zoom_level, 1.0);
        win.dispatch_event_with_scan_code(&add, Some("NumpadAdd"), bounds);
        assert_eq!(win.view.layout.zoom_level, 2.0);
        win.dispatch_event_with_scan_code(&sub, Some("NumpadSubtract"), bounds);
        assert_eq!(win.view.layout.zoom_level, 1.0);

        // Plain Ctrl+0 focuses the side bar without resetting zoom.
        win.view.focused_region = FocusedRegion::Editor;
        win.dispatch_event(&zero, bounds);
        assert_eq!(win.view.focused_region, FocusedRegion::Sidebar);
        assert_eq!(win.view.layout.zoom_level, 1.0);

        // Physical Ctrl+Numpad0 resets zoom to 0.0.
        win.dispatch_event_with_scan_code(&zero, Some("Numpad0"), bounds);
        assert_eq!(win.view.layout.zoom_level, 0.0);
    }

    #[test]
    fn organize_imports_auto_applies_matching_code_action() {
        let mut win = make_window();
        win.open_file("file:///lib.rs", "lib.rs", "use b;\nuse a;\n", false);
        let mut changes = HashMap::new();
        changes.insert(
            "file:///lib.rs".to_string(),
            vec![LspTextEdit::new(
                LspRange::new(LspPosition::new(0, 0), LspPosition::new(2, 0)),
                "use a;\nuse b;\n".to_string(),
            )],
        );
        let mut action = CodeAction::new(
            "Organize Imports",
            Some("source.organizeImports".to_string()),
        );
        action.edit = Some(WorkspaceEdit {
            changes: Some(changes),
            document_changes: None,
        });
        win.pending_code_actions = vec![action];
        win.handle_builtin_command_effects("editor.action.organizeImports");
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "use a;\nuse b;\n"
        );
    }

    #[test]
    fn stale_and_untitled_tab_context_targets_fail_closed() {
        let mut win = make_window();
        win.open_file("file:///a.rs", "a.rs", "a", false);
        win.open_file("file:///b.rs", "b.rs", "b", false);
        win.open_file("untitled:Untitled-1", "Untitled-1", "draft", false);
        let gid = win.view.editor_area.model.active_group_id();

        // Make b.rs active, then target inactive untitled tab: copyFilePath must NOT copy b.rs.
        win.handle_builtin_command_effects("workbench.action.openEditorAtIndex2");
        win.clipboard_backend.write_text("sentinel").unwrap();
        win.active_tab_context_target = Some(crate::context_menu::TabContextTarget {
            group_id: gid,
            tab_index: 2,
            uri: "untitled:Untitled-1".to_string(),
            path: None,
            is_pinned: false,
            is_preview: false,
        });
        assert!(win.command_target_path(true).is_none());
        win.handle_builtin_command_effects("copyFilePath");
        assert_eq!(win.clipboard_backend.read_text().unwrap(), "sentinel");

        // Close a.rs so b.rs shifts into index 0; stale target for a.rs at index 0 must NOT hit b.rs.
        win.active_tab_context_target = None;
        win.view.editor_area.close_tab_in_group(gid, 0);
        win.active_tab_context_target = Some(crate::context_menu::TabContextTarget {
            group_id: gid,
            tab_index: 0,
            uri: "file:///a.rs".to_string(),
            path: Some(PathBuf::from("/a.rs")),
            is_pinned: false,
            is_preview: false,
        });
        assert!(win.context_tab_pair().is_none());
        win.handle_builtin_command_effects("workbench.action.pinEditor");
        assert!(!win.view.editor_area.model.current_group_ref().tabs[0].is_pinned);
        win.handle_builtin_command_effects("workbench.action.closeActiveEditor");
        assert_eq!(win.view.editor_area.model.current_group_ref().tabs.len(), 2);
        win.active_tab_context_target = None;
    }

    #[test]
    fn git_clean_all_requires_modal_confirmation_and_close_folder_completes_after_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dirty.txt");
        std::fs::write(&file, "original").unwrap();

        let mut win = make_window();
        win.open_workspace(dir.path());
        win.open_path(&file, false);

        // git.cleanAll opens confirmation modal instead of discarding immediately.
        win.view
            .scm_view
            .set_context_target(Some(crate::scm::ScmContextHit::Group {
                group: "workingTree",
            }));
        win.handle_builtin_command_effects("git.cleanAll");
        assert!(win.pending_git_clean_all_target.is_some());
        assert!(win.view.notifications.has_modal());
        // Cancelling clears pending target without modifying file.
        win.handle_notification_action(NotificationUiAction::SelectAction {
            id: GIT_CLEAN_ALL_CONFIRM_ID.to_string(),
            action_title: "Cancel".to_string(),
        });
        assert!(win.pending_git_clean_all_target.is_none());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");

        // Dirty file blocks immediate closeFolder until Save All / Don't Save modal is answered.
        win.confirm_dirty_close = true;
        win.edit_active(|ed| ed.replace_byte_range(0, 8, "modified"));
        win.handle_builtin_command_effects("workbench.action.closeFolder");
        assert!(win.pending_close_folder);
        assert_eq!(win.view.workspace.folders().len(), 1);

        // Cancel leaves folder open and clears pending_close_folder.
        let save_all_id = format!("{CONFIRM_DIALOG_PREFIX}saveAll");
        win.handle_notification_action(NotificationUiAction::SelectAction {
            id: save_all_id.clone(),
            action_title: "Cancel".to_string(),
        });
        assert!(!win.pending_close_folder);
        assert_eq!(win.view.workspace.folders().len(), 1);

        // Confirming "Don't Save" completes folder close automatically without a second command.
        win.handle_builtin_command_effects("workbench.action.closeFolder");
        assert!(win.pending_close_folder);
        win.handle_notification_action(NotificationUiAction::SelectAction {
            id: save_all_id,
            action_title: "Don't Save".to_string(),
        });
        assert!(!win.pending_close_folder);
        assert!(win.view.workspace.folders().is_empty());
    }

    #[test]
    fn editor_group_maximize_even_widths_toggle_layout_and_move() {
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);
        let mut win = make_window();
        win.open_file("file:///a.rs", "a.rs", "a", false);

        // Single group: maximize & toggle layout are clean no-ops.
        win.handle_builtin_command_effects("workbench.action.toggleMaximizeEditorGroup");
        assert!(!win.view.editor_area.is_group_maximized());
        win.handle_builtin_command_effects("workbench.action.toggleEditorGroupLayout");
        assert_eq!(win.view.editor_area.model.groups.len(), 1);

        // Split into 2 columns with custom sash ratio (0.25), maximize & restore exact ratio.
        let g1 = win.view.editor_area.model.active_group_id();
        win.handle_builtin_command_effects("workbench.action.splitEditorRight");
        let g2 = win.view.editor_area.model.active_group_id();
        assert_ne!(g1, g2);
        assert!(win
            .view
            .editor_area
            .model
            .update_sash_ratio(&[], Point::new(250.0, 300.0), bounds));
        let before_rects = win.view.editor_area.model.compute_group_rects(bounds);

        win.handle_builtin_command_effects("workbench.action.toggleMaximizeEditorGroup");
        assert_eq!(win.view.editor_area.maximized_group_id(), Some(g2));
        assert_eq!(
            win.view.editor_area.model.compute_group_rects(bounds),
            vec![(g2, bounds)]
        );
        assert!(win.view.editor_area.model.compute_sashes(bounds).is_empty());

        win.handle_builtin_command_effects("workbench.action.toggleMaximizeEditorGroup");
        assert!(!win.view.editor_area.is_group_maximized());
        assert_eq!(
            win.view.editor_area.model.compute_group_rects(bounds),
            before_rects
        );

        // Focusing another group automatically unmaximizes.
        win.handle_builtin_command_effects("workbench.action.toggleMaximizeEditorGroup");
        assert!(win.view.editor_area.is_group_maximized());
        win.handle_builtin_command_effects("workbench.action.focusLeftGroup");
        assert!(!win.view.editor_area.is_group_maximized());
        assert_eq!(win.view.editor_area.model.active_group_id(), g1);

        // Split a 3rd column asymmetrically and verify evenEditorWidths balances 1/3, 1/3, 1/3.
        win.handle_builtin_command_effects("workbench.action.focusRightGroup");
        win.handle_builtin_command_effects("workbench.action.splitEditorRight");
        let g3 = win.view.editor_area.model.active_group_id();
        assert!(win
            .view
            .editor_area
            .model
            .update_sash_ratio(&[], Point::new(700.0, 300.0), bounds));
        win.handle_builtin_command_effects("workbench.action.evenEditorWidths");
        let equal_rects = win.view.editor_area.model.compute_group_rects(bounds);
        assert_eq!(equal_rects.len(), 3);
        let widths: Vec<f32> = equal_rects.iter().map(|(_, r)| r.width()).collect();
        assert!((widths[0] - widths[1]).abs() < 3.0, "widths={widths:?}");
        assert!((widths[1] - widths[2]).abs() < 3.0, "widths={widths:?}");

        // Move active group (g3) left across [g1, g2, g3] -> [g1, g3, g2] -> [g3, g1, g2]
        assert_eq!(
            win.view.editor_area.model.group_ids_in_grid_order(),
            vec![g1, g2, g3]
        );
        win.handle_builtin_command_effects("workbench.action.moveActiveEditorGroupLeft");
        assert_eq!(
            win.view.editor_area.model.group_ids_in_grid_order(),
            vec![g1, g3, g2]
        );
        assert_eq!(win.view.editor_area.model.active_group_id(), g3);
        win.handle_builtin_command_effects("workbench.action.moveActiveEditorGroupLeft");
        assert_eq!(
            win.view.editor_area.model.group_ids_in_grid_order(),
            vec![g3, g1, g2]
        );
        // At left edge -> no-op
        win.handle_builtin_command_effects("workbench.action.moveActiveEditorGroupLeft");
        assert_eq!(
            win.view.editor_area.model.group_ids_in_grid_order(),
            vec![g3, g1, g2]
        );
        // Move right -> [g1, g3, g2]
        win.handle_builtin_command_effects("workbench.action.moveActiveEditorGroupRight");
        assert_eq!(
            win.view.editor_area.model.group_ids_in_grid_order(),
            vec![g1, g3, g2]
        );

        // toggleEditorGroupLayout flips horizontal <-> vertical and is an involution.
        let orig_grid = win.view.editor_area.model.grid.clone();
        win.handle_builtin_command_effects("workbench.action.toggleEditorGroupLayout");
        assert!(matches!(
            win.view.editor_area.model.grid,
            crate::editor_area::EditorGridNode::Split {
                direction: crate::editor_area::SplitDirection::Vertical,
                ..
            }
        ));
        // Move up/down now swaps vertically!
        win.handle_builtin_command_effects("workbench.action.moveActiveEditorGroupUp");
        assert_eq!(
            win.view.editor_area.model.group_ids_in_grid_order(),
            vec![g3, g1, g2]
        );
        win.handle_builtin_command_effects("workbench.action.moveActiveEditorGroupDown");
        assert_eq!(
            win.view.editor_area.model.group_ids_in_grid_order(),
            vec![g1, g3, g2]
        );
        win.handle_builtin_command_effects("workbench.action.toggleEditorGroupLayout");
        assert_eq!(win.view.editor_area.model.grid, orig_grid);
    }

    #[test]
    fn close_all_groups_collapses_empty_splits_and_prompts_on_dirty_tabs() {
        let mut win = make_window();
        // 3 completely empty groups collapse down to 1.
        win.handle_builtin_command_effects("workbench.action.editorLayoutThreeColumns");
        assert_eq!(win.view.editor_area.model.groups.len(), 3);
        win.handle_builtin_command_effects("workbench.action.closeAllGroups");
        assert_eq!(win.view.editor_area.model.groups.len(), 1);

        // Dirty tab across multi-group layout triggers save-all prompt; Cancel keeps groups.
        win.confirm_dirty_close = true;
        win.open_file("file:///dirty.rs", "dirty.rs", "old", false);
        win.edit_active(|ed| ed.replace_byte_range(0, 3, "new"));
        win.handle_builtin_command_effects("workbench.action.focusSecondEditorGroup");
        win.open_file("file:///clean.rs", "clean.rs", "ok", false);
        win.handle_builtin_command_effects("workbench.action.focusThirdEditorGroup");
        assert_eq!(win.view.editor_area.model.groups.len(), 3);

        win.handle_builtin_command_effects("workbench.action.closeAllGroups");
        assert!(win.view.notifications.has_modal());
        let save_all_id = format!("{CONFIRM_DIALOG_PREFIX}saveAll");
        win.handle_notification_action(NotificationUiAction::SelectAction {
            id: save_all_id.clone(),
            action_title: "Cancel".to_string(),
        });
        assert_eq!(win.view.editor_area.model.groups.len(), 3);

        // Don't Save closes all tabs AND collapses all extra groups (including the empty 3rd group).
        win.handle_builtin_command_effects("workbench.action.closeAllGroups");
        win.handle_notification_action(NotificationUiAction::SelectAction {
            id: save_all_id,
            action_title: "Don't Save".to_string(),
        });
        assert_eq!(win.view.editor_area.model.groups.len(), 1);
        assert!(win.view.editor_area.model.groups[0].tabs.is_empty());
    }

    #[test]
    fn split_editor_orthogonal_keybindings_reference_and_reveal_definition_aside() {
        let mut win = make_window();
        win.open_file("file:///main.rs", "main.rs", "fn main() {}\nfn target() {}\n", false);

        // Default openSideBySideDirection = "right" -> orthogonal splits Down (Vertical).
        win.handle_builtin_command_effects("workbench.action.splitEditorOrthogonal");
        assert_eq!(win.view.editor_area.model.groups.len(), 2);
        assert!(matches!(
            win.view.editor_area.model.grid,
            crate::editor_area::EditorGridNode::Split {
                direction: crate::editor_area::SplitDirection::Vertical,
                ..
            }
        ));

        // Setting openSideBySideDirection = "down" -> orthogonal splits Right (Horizontal).
        win.confirm_dirty_close = false;
        win.handle_builtin_command_effects("workbench.action.closeAllGroups");
        win.open_file("file:///main.rs", "main.rs", "fn main() {}\nfn target() {}\n", false);
        win.config
            .update(
                "workbench.editor.openSideBySideDirection",
                json!("down"),
                rustcode_platform::configuration::ConfigurationTarget::User,
            )
            .unwrap();
        win.handle_builtin_command_effects("workbench.action.splitEditorOrthogonal");
        assert!(matches!(
            win.view.editor_area.model.grid,
            crate::editor_area::EditorGridNode::Split {
                direction: crate::editor_area::SplitDirection::Horizontal,
                ..
            }
        ));

        // Reset direction to right, collapse, and verify revealDefinitionAside splits right.
        win.config
            .update(
                "workbench.editor.openSideBySideDirection",
                json!("right"),
                rustcode_platform::configuration::ConfigurationTarget::User,
            )
            .unwrap();
        win.handle_builtin_command_effects("workbench.action.closeAllGroups");
        win.open_file("file:///main.rs", "main.rs", "fn main() {}\nfn target() {}\n", false);
        let origin_gid = win.view.editor_area.model.active_group_id();
        let loc = LspLocation {
            uri: "file:///main.rs".to_string(),
            range: LspRange::new(LspPosition::new(1, 3), LspPosition::new(1, 9)),
        };
        assert!(win.navigate_to_definition_aside(std::slice::from_ref(&loc)));
        assert_eq!(win.view.editor_area.model.groups.len(), 2);
        let side_gid = win.view.editor_area.model.active_group_id();
        assert_ne!(side_gid, origin_gid);
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().primary_position(),
            Position::new(1, 3)
        );

        // Locking side_gid forces revealDefinitionAside from origin_gid to split a fresh group.
        win.view.editor_area.lock_group(side_gid);
        win.view.editor_area.focus_group(origin_gid);
        assert!(win.navigate_to_definition_aside(&[loc]));
        assert_eq!(win.view.editor_area.model.groups.len(), 3);
        assert_ne!(win.view.editor_area.model.active_group_id(), side_gid);

        // keybindingsReference opens safely via external-URL notification in headless mode.
        win.handle_builtin_command_effects("workbench.action.keybindingsReference");
        assert!(win
            .view
            .notifications
            .history()
            .iter()
            .any(|e| e.notification.message.contains(KEYBINDINGS_REFERENCE_URL)));
    }

    #[test]
    fn search_toggle_query_details_and_focus_open_editors_view() {
        let mut win = make_window();
        win.open_file("file:///one.rs", "one.rs", "1", false);
        win.open_file("file:///two.rs", "two.rs", "2", false);
        win.view.layout.mutate(|l| l.sidebar_visible = false);

        // Toggle query details expands Include/Exclude & focuses Include input.
        assert!(!win.view.search_view.is_details_expanded);
        win.handle_builtin_command_effects("workbench.action.search.toggleQueryDetails");
        assert!(win.view.layout.sidebar_visible);
        assert_eq!(win.view.layout.active_sidebar_view, "search");
        assert!(win.view.search_view.is_details_expanded);
        assert_eq!(win.view.search_view.focused_input, SearchInputFocus::Include);

        // Toggling again collapses details and restores focus to Query input.
        win.handle_builtin_command_effects("workbench.action.search.toggleQueryDetails");
        assert!(!win.view.search_view.is_details_expanded);
        assert_eq!(win.view.search_view.focused_input, SearchInputFocus::Query);

        // focusOpenEditorsView shows Explorer, expands Open Editors, populates & focuses rows.
        win.view.layout.mutate(|l| l.sidebar_visible = false);
        win.view.explorer.show_open_editors = false;
        win.view.explorer.open_editors_collapsed = true;
        win.handle_builtin_command_effects("workbench.files.action.focusOpenEditorsView");
        assert!(win.view.layout.sidebar_visible);
        assert_eq!(win.view.focused_region, FocusedRegion::Sidebar);
        assert!(win.view.explorer.show_open_editors);
        assert!(!win.view.explorer.open_editors_collapsed);
        assert!(win.view.explorer.open_editors_focused);
        assert_eq!(win.view.explorer.open_editors.read().len(), 2);

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 500.0);
        let home = InputEvent::KeyDown(KeyEvent::new(KeyCode::Home, Modifiers::none()));
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));
        let _ = win.view.explorer.handle_event(&home, bounds);
        assert_eq!(win.view.explorer.selected_open_editor_index, Some(0));
        let _ = win.view.explorer.handle_event(&enter, bounds);
        assert_eq!(
            win.view.explorer.last_action,
            Some(crate::explorer::ExplorerAction::ActivateEditor(
                "file:///one.rs".to_string()
            ))
        );
    }

    #[test]
    fn pin_and_unpin_toggle_via_active_editor_is_pinned_context_key() {
        let kb = KeybindingService::new();
        kb.load_keybindings_json(
            r#"[
                {"key":"ctrl+k shift+enter","command":"workbench.action.pinEditor","when":"!activeEditorIsPinned"},
                {"key":"ctrl+k shift+enter","command":"workbench.action.unpinEditor","when":"activeEditorIsPinned"}
            ]"#,
        )
        .unwrap();
        let mut win = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        win.open_file("file:///pinned.rs", "pinned.rs", "fn p() {}", false);
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let ctrl_k = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('k'),
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        ));
        let shift_enter = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Enter,
            Modifiers {
                shift: true,
                ..Modifiers::none()
            },
        ));

        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(false))
        );

        // First chord pins the tab and updates live activeEditorIsPinned immediately.
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&shift_enter, bounds);
        assert!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .is_pinned
        );
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(true))
        );

        // Second chord toggles it back to unpinned via live activeEditorIsPinned.
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&shift_enter, bounds);
        assert!(
            !win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .is_pinned
        );
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(false))
        );
    }

    #[test]
    fn status_bar_visible_setting_applies_at_startup_reload_toggle_and_zen_mode() {
        let cfg = rustcode_platform::configuration::ConfigurationService::new();
        cfg.update(
            "workbench.statusBar.visible",
            json!(false),
            rustcode_platform::configuration::ConfigurationTarget::User,
        )
        .unwrap();
        let mut win = WorkbenchWindow::default().with_config(cfg);
        assert!(!win.view.layout.status_bar_visible);

        // Live setting update shows the status bar.
        win.config
            .update(
                "workbench.statusBar.visible",
                json!(true),
                rustcode_platform::configuration::ConfigurationTarget::User,
            )
            .unwrap();
        win.sync_configuration();
        assert!(win.view.layout.status_bar_visible);

        // Hiding status bar while it holds F6 focus moves focus back to Editor.
        win.view.focused_region = FocusedRegion::StatusBar;
        win.view.sync_chrome_focus();
        win.config
            .update(
                "workbench.statusBar.visible",
                json!(false),
                rustcode_platform::configuration::ConfigurationTarget::User,
            )
            .unwrap();
        win.sync_configuration();
        assert!(!win.view.layout.status_bar_visible);
        assert_eq!(win.view.focused_region, FocusedRegion::Editor);
        assert!(!win.view.status_bar.is_focused);

        // Toggle command flips visibility & persists setting.
        win.handle_builtin_command_effects("workbench.action.toggleStatusbarVisibility");
        assert!(win.view.layout.status_bar_visible);
        assert_eq!(win.config.get::<bool>("workbench.statusBar.visible"), Some(true));

        // Changing setting during Zen Mode does not prematurely un-hide; updates restored snapshot.
        win.view.layout.mutate(|l| l.toggle_zen_mode());
        assert!(!win.view.layout.status_bar_visible);
        win.config
            .update(
                "workbench.statusBar.visible",
                json!(false),
                rustcode_platform::configuration::ConfigurationTarget::User,
            )
            .unwrap();
        win.sync_configuration();
        assert!(!win.view.layout.status_bar_visible);
        win.view.layout.mutate(|l| l.toggle_zen_mode());
        assert!(!win.view.layout.status_bar_visible);
    }

    #[test]
    fn editor_selection_match_in_place_replace_folding_anchor_and_context_menu() {
        let mut win = make_window();
        win.open_file(
            "file:///ops.rs",
            "ops.rs",
            "let flag = true;\nlet other = flag;\nfn outer() {\n    fn inner() {\n        let x = 1;\n    }\n}\nfn sibling() {\n    let y = 2;\n}\n",
            false,
        );

        // nextSelectionMatchFindAction & previousSelectionMatchFindAction
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 5));
        win.handle_builtin_command_effects("editor.action.nextSelectionMatchFindAction");
        let after_next = win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .cursor_state
            .primary()
            .start();
        assert_eq!(after_next.line, 1);
        win.handle_builtin_command_effects("editor.action.previousSelectionMatchFindAction");
        let after_prev = win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .cursor_state
            .primary()
            .start();
        assert_eq!(after_prev.line, 0);

        // inPlaceReplace.up / down edit buffer and record last_edit_location
        win.last_edit_location = None;
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 12));
        win.handle_builtin_command_effects("editor.action.inPlaceReplace.up");
        assert!(win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .text()
            .starts_with("let flag = false;"));
        assert!(win.last_edit_location.is_some());
        win.handle_builtin_command_effects("editor.action.inPlaceReplace.down");
        assert!(win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .text()
            .starts_with("let flag = true;"));

        // setSelectionAnchor
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(1, 4));
        win.handle_builtin_command_effects("editor.action.setSelectionAnchor");
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().selection_anchor(),
            Some(Position::new(1, 4))
        );

        // toggleFoldRecursively, foldAllExcept, unfoldAllExcept
        {
            let ed = win.view.editor_area.active_editor_mut().unwrap();
            ed.recompute_folding();
            ed.set_primary_position(Position::new(2, 0));
        }
        win.handle_builtin_command_effects("editor.toggleFoldRecursively");
        assert!(win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .folding_model
            .is_collapsed(2));
        assert!(win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .folding_model
            .is_collapsed(3));
        win.handle_builtin_command_effects("editor.toggleFoldRecursively");
        assert!(!win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .folding_model
            .is_collapsed(2));
        assert!(!win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .folding_model
            .is_collapsed(3));

        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(4, 8));
        win.handle_builtin_command_effects("editor.foldAllExcept");
        assert!(!win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .folding_model
            .is_collapsed(2));
        assert!(win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .folding_model
            .is_collapsed(7));
        win.handle_builtin_command_effects("editor.unfoldAllExcept");
        assert!(!win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .folding_model
            .is_collapsed(7));

        // showContextMenu opens editor/context right at the primary cursor caret (not (0, 0))
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let theme = rustcode_platform::render::WorkbenchThemeStyles::dark_default();
        let font = win.font_metrics.clone();
        let mut scene = rustcode_platform::render::Scene::new();
        win.view.render(bounds, &theme, &font, &mut scene);

        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 4));
        win.handle_builtin_command_effects("editor.action.showContextMenu");
        assert!(win.view.context_menu.is_open);
        assert_eq!(win.view.context_menu.location, "editor/context");
        assert!(!win.view.context_menu.entries.is_empty());
        let first_anchor = win.view.context_menu.anchor;
        assert!(first_anchor.x > 0.0 && first_anchor.y > 0.0);

        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(5, 4));
        win.handle_builtin_command_effects("editor.action.showContextMenu");
        assert!(win.view.context_menu.anchor.y > first_anchor.y);
    }

    #[test]
    fn command_palette_sidebar_query_ranks_sidebar_command_first() {
        let mut win = make_window();
        let _d1 = win
            .commands
            .register("workbench.action.toggleSidebar", |_| Ok(json!(null)));
        let _d2 = win
            .commands
            .register("workbench.action.toggleSidebarVisibility", |_| Ok(json!(null)));
        let _d3 = win
            .commands
            .register("workbench.action.focusSideBar", |_| Ok(json!(null)));
        assert_eq!(
            parity_command_title("editor.action.revealDefinitionAside"),
            Some("Open Definition to the Side")
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        win.handle_builtin_command_effects("workbench.action.showCommands");
        assert!(win.view.is_command_palette_open);
        for c in "sidebar".chars() {
            win.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(c), Modifiers::none())),
                bounds,
            );
        }
        let palette = win.view.command_palette.as_ref().unwrap();
        assert!(palette
            .model
            .results()
            .iter()
            .any(|r| r.command_id == "workbench.action.toggleSidebar"));
        assert!(palette
            .model
            .results()
            .iter()
            .any(|r| r.command_id == "workbench.action.toggleSidebarVisibility"));
        assert!(!palette
            .model
            .results()
            .iter()
            .any(|r| r.command_id == "editor.action.revealDefinitionAside"));
        let top_cmd = palette.model.selected_item().unwrap().command_id.as_str();
        assert!(
            matches!(
                top_cmd,
                "workbench.action.toggleSidebar"
                    | "workbench.action.toggleSidebarVisibility"
                    | "workbench.action.focusSideBar"
            ),
            "expected sidebar command at top of 'sidebar' results, got '{top_cmd}'"
        );
    }

    #[test]
    fn active_editor_is_pinned_tracks_standalone_toggle_tab_switch_and_close() {
        let mut win = make_window();
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(false))
        );

        win.open_file("file:///first.rs", "first.rs", "fn a() {}", false);
        win.open_file("file:///second.rs", "second.rs", "fn b() {}", false);
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(false))
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let ctrl_k = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('k'),
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        ));
        let shift_enter = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Enter,
            Modifiers {
                shift: true,
                ..Modifiers::none()
            },
        ));

        // Standalone default keybindings pin second.rs and publish activeEditorIsPinned = true.
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&shift_enter, bounds);
        assert!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .is_pinned
        );
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(true))
        );

        // Switching to the unpinned tab updates activeEditorIsPinned immediately to false.
        win.handle_builtin_command_effects("workbench.action.nextEditorInGroup");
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
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(false))
        );

        // Switching back to the pinned tab restores true; second chord unpins without manual seeding.
        win.handle_builtin_command_effects("workbench.action.previousEditorInGroup");
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(true))
        );
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&shift_enter, bounds);
        assert!(
            !win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .is_pinned
        );
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(false))
        );

        // Direct command pin + close resets activeEditorIsPinned immediately.
        win.handle_builtin_command_effects("workbench.action.pinEditor");
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(true))
        );
        win.handle_builtin_command_effects("workbench.action.closeActiveEditor");
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(false))
        );
        win.handle_builtin_command_effects("workbench.action.closeActiveEditor");
        assert_eq!(
            win.context_keys.get("activeEditorIsPinned"),
            Some(json!(false))
        );
    }

    #[test]
    fn resource_scheme_diff_pane_and_operation_in_progress_live_context_keys() {
        let mut win = make_window();
        assert_eq!(win.context_keys.get("resourceScheme"), None);
        assert_eq!(
            win.context_keys.get("operationInProgress"),
            Some(json!(false))
        );
        assert_eq!(win.context_keys.get("isInDiffEditor"), Some(json!(false)));
        assert_eq!(
            win.context_keys.get("isInDiffRightEditor"),
            Some(json!(false))
        );
        assert_eq!(
            win.context_keys.get("textCompareEditorVisible"),
            Some(json!(false))
        );

        win.open_file("file:///repo/main.rs", "main.rs", "fn main() {}\n", false);
        assert_eq!(win.context_keys.get("resourceScheme"), Some(json!("file")));
        assert_eq!(win.context_keys.get("isInDiffEditor"), Some(json!(false)));

        win.open_file("untitled:Untitled-1", "Untitled-1", "scratch", false);
        assert_eq!(
            win.context_keys.get("resourceScheme"),
            Some(json!("untitled"))
        );

        win.open_file("terminal-editor://1", "Terminal", "", false);
        assert_eq!(
            win.context_keys.get("resourceScheme"),
            Some(json!("terminal-editor"))
        );
        assert_eq!(win.context_keys.get("terminalFocus"), Some(json!(true)));
        assert_eq!(win.context_keys.get("editorTextFocus"), Some(json!(false)));

        win.open_file("rustcode://settings", "Settings", "", false);
        assert_eq!(
            win.context_keys.get("resourceScheme"),
            Some(json!("rustcode"))
        );

        // Unstaged working-tree diff: right (Modified) side is "file", left (Original) is "git".
        win.view
            .editor_area
            .open_diff("diff://src/main.rs", "main.rs (Working Tree)", "a\n", "b\n");
        win.view.focused_region = FocusedRegion::Editor;
        win.sync_live_context_keys();
        assert_eq!(win.context_keys.get("isInDiffEditor"), Some(json!(true)));
        assert_eq!(
            win.context_keys.get("isInDiffRightEditor"),
            Some(json!(true))
        );
        assert_eq!(
            win.context_keys.get("textCompareEditorVisible"),
            Some(json!(true))
        );
        assert_eq!(win.context_keys.get("resourceScheme"), Some(json!("file")));

        win.view
            .editor_area
            .diff_editors
            .get_mut("diff://src/main.rs")
            .unwrap()
            .active_pane = rustcode_editor::diff::DiffPane::Original;
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("isInDiffRightEditor"),
            Some(json!(false))
        );
        assert_eq!(win.context_keys.get("resourceScheme"), Some(json!("git")));

        // Staged index diff: right (Modified) side is "git" with isInDiffRightEditor = true.
        win.view.editor_area.open_diff(
            "diff://staged/src/main.rs",
            "main.rs (Index)",
            "a\n",
            "b\n",
        );
        win.sync_live_context_keys();
        assert_eq!(win.context_keys.get("isInDiffEditor"), Some(json!(true)));
        assert_eq!(
            win.context_keys.get("isInDiffRightEditor"),
            Some(json!(true))
        );
        assert_eq!(win.context_keys.get("resourceScheme"), Some(json!("git")));

        // operationInProgress reflects pending git operations.
        win.pending_git_clean_all_target = Some(None);
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("operationInProgress"),
            Some(json!(true))
        );
        win.pending_git_clean_all_target = None;
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("operationInProgress"),
            Some(json!(false))
        );
    }

    #[test]
    fn git_revert_selected_ranges_filters_hunks_and_preserves_crlf() {
        let base = "one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n";
        let working = "ONE\r\ntwo\r\nthree\r\nFOUR\r\nfive\r\n";
        let changes = gutter_changes_from_texts(base, working);
        assert_eq!(changes.len(), 2);

        // Unchanged middle line leaves both hunks intact.
        assert_eq!(
            revert_selected_gutter_changes_in_text(working, &changes, &[(3, 3)], Some(base)),
            None
        );

        // Selecting only hunk 2 reverts line 4 while keeping line 1 modified.
        assert_eq!(
            revert_selected_gutter_changes_in_text(working, &changes, &[(4, 4)], Some(base))
                .as_deref(),
            Some("ONE\r\ntwo\r\nthree\r\nfour\r\nfive\r\n")
        );

        // Selecting a range spanning both hunks reverts both cleanly.
        assert_eq!(
            revert_selected_gutter_changes_in_text(working, &changes, &[(1, 5)], Some(base))
                .as_deref(),
            Some(base)
        );

        // Top-of-file deletion (start_line == 0) reverts when line 1 is selected.
        let del_top = gutter_changes_from_texts("header\nbody\n", "body\n");
        assert_eq!(
            revert_selected_gutter_changes_in_text(
                "body\n",
                &del_top,
                &[(1, 1)],
                Some("header\nbody\n")
            )
            .as_deref(),
            Some("header\nbody\n")
        );

        // Full-file deletion preserves base CRLF line endings and trailing newline.
        let del_all_base = "first\r\nsecond\r\n";
        let del_all = gutter_changes_from_texts(del_all_base, "");
        assert_eq!(
            revert_selected_gutter_changes_in_text("", &del_all, &[(1, 1)], Some(del_all_base))
                .as_deref(),
            Some(del_all_base)
        );

        // Linewise selection ending at column 0 excludes the trailing untouched line.
        let mut ed = EditorView::from_str("a\nb\nc\n");
        *ed.cursor_state.primary_mut() =
            rustcode_editor::Selection::new(Position::new(0, 0), Position::new(1, 0));
        assert_eq!(selected_line_ranges(&ed), vec![(1, 1)]);
    }

    #[test]
    fn git_selected_range_commands_work_in_normal_file_and_staged_diff_editors() {
        let dir = tempfile::tempdir().unwrap();
        let run_git = |args: &[&str]| -> bool {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.com")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.com")
                .status()
                .is_ok_and(|s| s.success())
        };
        if !run_git(&["init"]) {
            return;
        }
        let tracked = dir.path().join("code.rs");
        std::fs::write(&tracked, "line1\nline2\nline3\nline4\n").unwrap();
        assert!(run_git(&["add", "."]));
        if !run_git(&["-c", "commit.gpgsign=false", "commit", "-m", "init"]) {
            return;
        }

        std::fs::write(&tracked, "line1_mod\nline2\nline3\nline4_mod\n").unwrap();

        let kb = KeybindingService::new();
        kb.load_keybindings_json(
            r#"[
                {"key":"ctrl+k ctrl+r","command":"workbench.action.keybindingsReference"},
                {"key":"ctrl+k ctrl+r","command":"git.revertSelectedRanges","when":"editorTextFocus && !operationInProgress && resourceScheme == 'file'"},
                {"key":"ctrl+k ctrl+alt+s","command":"git.stageSelectedRanges","when":"editorTextFocus && !operationInProgress && resourceScheme == 'file'"},
                {"key":"ctrl+k ctrl+n","command":"git.unstageSelectedRanges","when":"editorTextFocus && isInDiffEditor && isInDiffRightEditor && !operationInProgress && resourceScheme == 'git'"}
            ]"#,
        )
        .unwrap();
        let mut win = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        win.set_local_history_root(dir.path().join(".local-history"));
        win.open_workspace(dir.path());
        assert!(win.open_path(&tracked, false));
        assert_eq!(win.context_keys.get("resourceScheme"), Some(json!("file")));

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let ctrl_k = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('k'),
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        ));
        let ctrl_r = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('r'),
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        ));
        let ctrl_alt_s = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('s'),
            Modifiers {
                ctrl: true,
                alt: true,
                ..Modifiers::none()
            },
        ));
        let ctrl_n = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('n'),
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        ));

        let cached_diff = || -> String {
            let out = std::process::Command::new("git")
                .args(["diff", "--cached", "--", "code.rs"])
                .current_dir(dir.path())
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        // Stage only line 1 from the normal file editor via Ctrl+K Ctrl+Alt+S.
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 0));
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_alt_s, bounds);
        let staged = cached_diff();
        assert!(staged.contains("+line1_mod"), "expected line 1 staged: {staged}");
        assert!(!staged.contains("+line4_mod"), "line 4 must stay unstaged: {staged}");

        // Already-staged line 1 matches the index baseline, so Ctrl+K Ctrl+R is a no-op
        // and reports "The selection range does not contain any changes." toast.
        win.view.notifications.clear_all();
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_r, bounds);
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "line1_mod\nline2\nline3\nline4_mod\n"
        );
        assert!(
            win.view
                .notifications
                .notifications()
                .iter()
                .any(|n| n.message == "The selection range does not contain any changes."),
            "expected no-changes toast notification when reverting an unchanged line"
        );

        // Unstage line 1 directly from the normal file editor command.
        win.handle_builtin_command_effects("git.unstageSelectedRanges");
        assert!(cached_diff().trim().is_empty());

        // Re-stage line 1, open staged diff tab, and unstage via Ctrl+K Ctrl+N.
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_alt_s, bounds);
        assert!(cached_diff().contains("+line1_mod"));
        win.open_scm_diff(Path::new("code.rs"), true).unwrap();
        assert_eq!(win.context_keys.get("resourceScheme"), Some(json!("git")));
        assert_eq!(
            win.context_keys.get("isInDiffRightEditor"),
            Some(json!(true))
        );
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_n, bounds);
        assert!(cached_diff().trim().is_empty());

        // Back in the normal file editor: Ctrl+K Ctrl+R reverts only selected saved hunk (line 4),
        // saves the file to disk (clearing dirty state), and restores selection + scroll offset.
        assert!(win.open_path(&tracked, false));
        {
            let ed = win.view.editor_area.active_editor_mut().unwrap();
            ed.set_selections_ranges(vec![(Position::new(3, 1), Position::new(3, 5))]);
            ed.scroll_top = 2.0;
            ed.scroll_left = 3.0;
        }
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_r, bounds);
        {
            let ed = win.view.editor_area.active_editor().unwrap();
            assert_eq!(ed.text(), "line1_mod\nline2\nline3\nline4\n");
            assert!(
                !ed.is_dirty(),
                "git.revertSelectedRanges must save the file and clear dirty state"
            );
            assert_eq!(ed.cursor_state.primary().anchor, Position::new(3, 1));
            assert_eq!(ed.cursor_state.primary().active, Position::new(3, 5));
            assert_eq!(ed.scroll_top, 2.0);
            assert_eq!(ed.scroll_left, 3.0);
        }
        assert!(
            !win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .is_dirty
        );
        assert_eq!(
            std::fs::read_to_string(&tracked).unwrap(),
            "line1_mod\nline2\nline3\nline4\n"
        );

        // Dirty unsaved edit on line 3 reverts only line 3 against index/HEAD and saves.
        {
            let ed = win.view.editor_area.active_editor_mut().unwrap();
            replace_editor_buffer_text(ed, "line1_mod\nline2\nline3_unsaved\nline4\n");
            ed.set_primary_position(Position::new(2, 0));
        }
        win.view.editor_area.sync_dirty_states();
        assert!(win.view.editor_area.active_editor().unwrap().is_dirty());
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_r, bounds);
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "line1_mod\nline2\nline3\nline4\n"
        );
        assert!(!win.view.editor_area.active_editor().unwrap().is_dirty());
        assert_eq!(
            std::fs::read_to_string(&tracked).unwrap(),
            "line1_mod\nline2\nline3\nline4\n"
        );

        // Unsaved in-memory edits: Ctrl+K Ctrl+Alt+S stages selected lines from the editor buffer
        // (even when disk doesn't contain them) without losing unsaved edits in the editor.
        {
            let ed = win.view.editor_area.active_editor_mut().unwrap();
            replace_editor_buffer_text(ed, "line1_mod\nline2\nunsaved_new_line\nline3\nline4\n");
            ed.set_primary_position(Position::new(2, 0)); // line 3 ("unsaved_new_line")
        }
        win.view.editor_area.sync_dirty_states();
        assert!(win.view.editor_area.active_editor().unwrap().is_dirty());
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_alt_s, bounds);
        let staged_unsaved = cached_diff();
        assert!(
            staged_unsaved.contains("+unsaved_new_line"),
            "expected unsaved editor line staged: {staged_unsaved}"
        );
        assert!(
            !staged_unsaved.contains("+line1_mod"),
            "unselected line 1 must remain unstaged: {staged_unsaved}"
        );
        // Editor buffer and dirty flag must stay intact (not reverted from disk).
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "line1_mod\nline2\nunsaved_new_line\nline3\nline4\n"
        );
        assert!(win.view.editor_area.active_editor().unwrap().is_dirty());

        // Staging an unchanged line shows the "The selection range does not contain any changes." toast.
        win.view.notifications.clear_all();
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(3, 0)); // line 4 ("line3", unchanged)
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_alt_s, bounds);
        assert!(
            win.view
                .notifications
                .notifications()
                .iter()
                .any(|n| n.message == "The selection range does not contain any changes."),
            "expected no-changes toast when staging an unchanged line"
        );

        // On an untitled editor, Ctrl+K Ctrl+R leaves text untouched (resolves keybindingsReference).
        win.open_file("untitled:Untitled-1", "Untitled-1", "keep me\n", false);
        assert_eq!(
            win.context_keys.get("resourceScheme"),
            Some(json!("untitled"))
        );
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_r, bounds);
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "keep me\n"
        );
    }

    #[test]
    fn selection_anchor_commands_context_key_and_escape_widget_priority() {
        assert_eq!(
            parity_command_title("editor.action.setSelectionAnchor"),
            Some("Set Selection Anchor")
        );
        assert_eq!(
            parity_command_title("editor.action.selectFromAnchorToCursor"),
            Some("Select from Anchor to Cursor")
        );
        assert_eq!(
            parity_command_title("editor.action.cancelSelectionAnchor"),
            Some("Cancel Selection Anchor")
        );
        assert_eq!(
            parity_command_title("editor.action.goToSelectionAnchor"),
            Some("Go to Selection Anchor")
        );

        let kb = KeybindingService::new();
        kb.load_keybindings_json(
            r#"[
                {"key":"ctrl+k ctrl+b","command":"editor.action.setSelectionAnchor","when":"editorTextFocus"},
                {"key":"ctrl+k ctrl+k","command":"editor.action.selectFromAnchorToCursor","when":"editorTextFocus && selectionAnchorSet"},
                {"key":"escape","command":"editor.action.cancelSelectionAnchor","when":"editorTextFocus && selectionAnchorSet"}
            ]"#,
        )
        .unwrap();
        let mut win = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        win.open_file("file:///anchor_a.rs", "anchor_a.rs", "alpha beta gamma\n", false);
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(false))
        );

        // No-ops safely when unset.
        win.handle_builtin_command_effects("editor.action.selectFromAnchorToCursor");
        win.handle_builtin_command_effects("editor.action.goToSelectionAnchor");
        win.handle_builtin_command_effects("editor.action.cancelSelectionAnchor");
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(false))
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        let ctrl_k = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('k'), ctrl));
        let ctrl_b = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('b'), ctrl));
        let esc = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));

        // Set anchor at col 6 via Ctrl+K Ctrl+B.
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 6));
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_b, bounds);
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(true))
        );

        // Select forward via Ctrl+K Ctrl+K: selects range AND immediately clears the anchor
        // (`selectionAnchorSet == false`), so the FIRST Escape collapses the selection.
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 10));
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_k, bounds);
        let sel = win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .cursor_state
            .primary();
        assert_eq!(sel.anchor, Position::new(0, 6));
        assert_eq!(sel.active, Position::new(0, 10));
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(false))
        );
        assert!(
            !win.view
                .editor_area
                .active_editor()
                .unwrap()
                .has_selection_anchor()
        );
        // First Escape immediately collapses the selection to active position (0, 10).
        win.dispatch_event(&esc, bounds);
        let collapsed = win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .cursor_state
            .primary();
        assert!(collapsed.is_empty());
        assert_eq!(collapsed.active, Position::new(0, 10));

        // Re-set anchor at col 6 to test Go to Anchor, tab switching, and Escape priority.
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 6));
        win.dispatch_event(&ctrl_k, bounds);
        win.dispatch_event(&ctrl_b, bounds);
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(true))
        );

        // Go to anchor via command palette ID (keeps anchor active).
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 15));
        win.handle_builtin_command_effects("editor.action.goToSelectionAnchor");
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().primary_position(),
            Position::new(0, 6)
        );
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(true))
        );

        // Switching to a tab without an anchor sets selectionAnchorSet = false; switching back restores true.
        win.open_file("file:///anchor_b.rs", "anchor_b.rs", "other\n", false);
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(false))
        );
        win.handle_builtin_command_effects("workbench.action.previousEditorInGroup");
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(true))
        );

        // Escape priority: widget popups (autocomplete) dismiss first; then cancelSelectionAnchor
        // outranks removeSecondaryCursors (cancels anchor while keeping multiple cursors);
        // then the next Escape removes secondary cursors.
        {
            let ed = win.view.editor_area.active_editor_mut().unwrap();
            ed.autocomplete.is_visible = true;
            ed.cursor_state
                .add_selection(rustcode_editor::Selection::cursor(Position::new(0, 12)));
        }
        // 1st Escape dismisses autocomplete while preserving anchor and secondary cursors.
        win.dispatch_event(&esc, bounds);
        assert!(
            !win.view
                .editor_area
                .active_editor()
                .unwrap()
                .autocomplete
                .is_visible
        );
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(true))
        );
        assert!(
            win.view
                .editor_area
                .active_editor()
                .unwrap()
                .cursor_state
                .has_multiple_cursors()
        );
        // 2nd Escape fires editor.action.cancelSelectionAnchor, clearing anchor while keeping cursors.
        win.dispatch_event(&esc, bounds);
        assert_eq!(
            win.context_keys.get("selectionAnchorSet"),
            Some(json!(false))
        );
        assert!(
            !win.view
                .editor_area
                .active_editor()
                .unwrap()
                .has_selection_anchor()
        );
        assert!(
            win.view
                .editor_area
                .active_editor()
                .unwrap()
                .cursor_state
                .has_multiple_cursors(),
            "cancelSelectionAnchor must keep multiple cursors intact"
        );
        // 3rd Escape collapses secondary cursors.
        win.dispatch_event(&esc, bounds);
        assert!(
            !win.view
                .editor_area
                .active_editor()
                .unwrap()
                .cursor_state
                .has_multiple_cursors()
        );
    }

    #[test]
    fn compare_editor_change_navigation_uses_alt_f5_without_f7_bindings() {
        use rustcode_platform::keybindings::{KeyChord, KeyCombo, KeyDispatchResult};

        let mut win = make_window();
        win.view.editor_area.open_diff(
            "diff://src/demo.rs",
            "demo.rs (Working Tree)",
            "a\nb\nc\nd\ne\n",
            "a\nB\nc\nd\nE\n",
        );
        win.view.focused_region = FocusedRegion::Editor;
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("textCompareEditorVisible"),
            Some(json!(true))
        );
        assert_eq!(
            win.context_keys.get("textCompareEditorActive"),
            Some(json!(true))
        );
        assert_eq!(win.context_keys.get("isInDiffEditor"), Some(json!(true)));
        assert_eq!(
            win.context_keys.get("quickDiffDecorationCount"),
            Some(json!(0))
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };
        let shift_alt = Modifiers {
            shift: true,
            alt: true,
            ..Modifiers::none()
        };
        let active_hunk = |w: &WorkbenchWindow| {
            w.view
                .editor_area
                .diff_editors
                .get("diff://src/demo.rs")
                .unwrap()
                .active_hunk
        };

        assert_eq!(active_hunk(&win), Some(0));
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::F5, alt)), bounds);
        assert_eq!(active_hunk(&win), Some(1));
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::F5, alt)), bounds);
        assert_eq!(active_hunk(&win), Some(0));
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::F5, shift_alt)),
            bounds,
        );
        assert_eq!(active_hunk(&win), Some(1));

        // F7 / Shift+F7 resolve to Accessible Diff Viewer (NOT compareEditor change navigation).
        assert_eq!(
            win.resolve_keybinding_with_scan_code(&KeyCombo::parse("f7").unwrap()),
            KeyDispatchResult::Command {
                command: "editor.action.accessibleDiffViewer.next".to_string(),
                args: None,
            }
        );
        assert_eq!(
            win.resolve_keybinding_with_scan_code(&KeyCombo::parse("shift+f7").unwrap()),
            KeyDispatchResult::Command {
                command: "editor.action.accessibleDiffViewer.prev".to_string(),
                args: None,
            }
        );

        // Preloaded default bindings suppress duplicate runtime fallback registration and keep no F7 diff bindings.
        let kb = KeybindingService::new();
        kb.load_keybindings_json(
            r#"[
                {"key":"alt+f5","command":"workbench.action.compareEditor.nextChange","when":"textCompareEditorVisible"},
                {"key":"shift+alt+f5","command":"workbench.action.compareEditor.previousChange","when":"textCompareEditorVisible"}
            ]"#,
        )
        .unwrap();
        let preloaded = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        let active = preloaded.keybindings.active_keybindings();
        let f7 = KeyChord::parse("f7").unwrap();
        let shift_f7 = KeyChord::parse("shift+f7").unwrap();
        assert_eq!(
            active
                .iter()
                .filter(|(b, _)| b.command == "workbench.action.compareEditor.nextChange")
                .count(),
            1
        );
        assert_eq!(
            active
                .iter()
                .filter(|(b, _)| b.command == "workbench.action.compareEditor.previousChange")
                .count(),
            1
        );
        assert!(
            !active.iter().any(|(b, _)| {
                (b.chord == f7 || b.chord == shift_f7)
                    && matches!(
                        b.command.as_str(),
                        "workbench.action.compareEditor.nextChange"
                            | "workbench.action.compareEditor.previousChange"
                    )
            })
        );
    }

    #[test]
    fn normal_editor_alt_f5_navigates_git_changes_and_publishes_quick_diff_context() {
        use rustcode_editor::view::GitGutterChangeKind as EditorGitChangeKind;
        use rustcode_platform::keybindings::{KeyCombo, KeyDispatchResult, KeybindingPlatform};
        use std::collections::BTreeMap;

        let kb = KeybindingService::new_for_platform(KeybindingPlatform::Windows);
        kb.load_keybindings_json(include_str!(
            "../../../../resources/default-keymaps/windows.json"
        ))
        .unwrap();
        let mut win = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };
        let shift_alt = Modifiers {
            shift: true,
            alt: true,
            ..Modifiers::none()
        };

        win.open_file(
            "file:///repo/app.rs",
            "app.rs",
            "line0\nline1\nline2\nline3\nline4\nline5\n",
            false,
        );
        win.view.focused_region = FocusedRegion::Editor;
        win.sync_live_context_keys();

        // Clean file (no git gutter changes): quickDiffDecorationCount == 0, Alt+F5 does not match.
        assert_eq!(
            win.context_keys.get("textCompareEditorActive"),
            Some(json!(false))
        );
        assert_eq!(
            win.context_keys.get("textCompareEditorVisible"),
            Some(json!(false))
        );
        assert_eq!(
            win.context_keys.get("quickDiffDecorationCount"),
            Some(json!(0))
        );
        assert_eq!(
            win.resolve_keybinding_with_scan_code(&KeyCombo::parse("alt+f5").unwrap()),
            KeyDispatchResult::NoMatch
        );

        // Add two contiguous git gutter hunks: lines 1..=2 and line 4.
        let mut diff_lines = BTreeMap::new();
        diff_lines.insert(1, EditorGitChangeKind::Modified);
        diff_lines.insert(2, EditorGitChangeKind::Modified);
        diff_lines.insert(4, EditorGitChangeKind::Added);
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_git_diff_lines(diff_lines);
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("quickDiffDecorationCount"),
            Some(json!(2))
        );

        // Alt+F5 / Shift+Alt+F5 navigate across hunks in the normal editor and wrap cleanly.
        assert_eq!(
            win.view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position()
                .line,
            0
        );
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::F5, alt)), bounds);
        assert_eq!(
            win.view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position()
                .line,
            1
        );
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::F5, alt)), bounds);
        assert_eq!(
            win.view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position()
                .line,
            4
        );
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::F5, alt)), bounds);
        assert_eq!(
            win.view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position()
                .line,
            1
        );
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::F5, shift_alt)),
            bounds,
        );
        assert_eq!(
            win.view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position()
                .line,
            4
        );

        // Split with a visible diff editor in the right group while focusing the modified normal editor on the left:
        // textCompareEditorVisible == true, textCompareEditorActive == false -> Alt+F5 still navigates the normal editor.
        win.view.editor_area.split_right();
        win.view.editor_area.open_diff(
            "diff://repo/other.rs",
            "other.rs (Working Tree)",
            "x\ny\nz\nw\n",
            "x\nY\nz\nW\n",
        );
        assert!(win.view.editor_area.focus_left_group());
        win.view.focused_region = FocusedRegion::Editor;
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("textCompareEditorVisible"),
            Some(json!(true))
        );
        assert_eq!(
            win.context_keys.get("textCompareEditorActive"),
            Some(json!(false))
        );
        assert_eq!(
            win.context_keys.get("quickDiffDecorationCount"),
            Some(json!(2))
        );
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::F5, alt)), bounds);
        assert_eq!(
            win.view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position()
                .line,
            1
        );
        assert_eq!(
            win.view
                .editor_area
                .diff_editors
                .get("diff://repo/other.rs")
                .unwrap()
                .active_hunk,
            Some(0)
        );

        // Moving focus outside the editor (e.g. Sidebar) while a diff editor remains visible lets
        // Alt+F5 fall back to compareEditor.nextChange on the visible diff editor.
        win.view.focused_region = FocusedRegion::Sidebar;
        win.sync_live_context_keys();
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::F5, alt)), bounds);
        assert_eq!(
            win.view
                .editor_area
                .diff_editors
                .get("diff://repo/other.rs")
                .unwrap()
                .active_hunk,
            Some(1)
        );
    }

    #[test]
    fn breadcrumbs_ctrl_shift_dot_toggles_on_when_disabled_and_gates_on_visibility() {
        use rustcode_platform::keybindings::{KeyCombo, KeyDispatchResult, KeybindingPlatform};

        let kb = KeybindingService::new_for_platform(KeybindingPlatform::Windows);
        kb.load_keybindings_json(include_str!(
            "../../../../resources/default-keymaps/windows.json"
        ))
        .unwrap();
        let mut win = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::none()
        };
        let ctrl_shift_dot = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('.'), ctrl_shift));

        // 1. With no editor open and breadcrumbs enabled, breadcrumbsPossible/breadcrumbsVisible are false
        //    and Ctrl+Shift+. does not silently open a hidden picker.
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("config.breadcrumbs.enabled"),
            Some(json!(true))
        );
        assert_eq!(
            win.context_keys.get("breadcrumbsPossible"),
            Some(json!(false))
        );
        assert_eq!(
            win.context_keys.get("breadcrumbsVisible"),
            Some(json!(false))
        );
        assert_eq!(
            win.resolve_keybinding_with_scan_code(&KeyCombo::parse("ctrl+shift+.").unwrap()),
            KeyDispatchResult::NoMatch
        );
        win.handle_builtin_command_effects("breadcrumbs.focusAndSelect");
        assert!(!win.view.editor_area.is_breadcrumb_picker_open());

        // 2. Open a file with breadcrumbs enabled -> Ctrl+Shift+. opens breadcrumbs picker via focusAndSelect.
        win.open_file(
            "file:///demo/src/lib.rs",
            "lib.rs",
            "pub fn alpha() {}\npub fn beta() {}\n",
            false,
        );
        win.view.focused_region = FocusedRegion::Editor;
        win.sync_live_context_keys();
        assert_eq!(
            win.context_keys.get("config.breadcrumbs.enabled"),
            Some(json!(true))
        );
        assert_eq!(
            win.context_keys.get("breadcrumbsPossible"),
            Some(json!(true))
        );
        assert_eq!(
            win.context_keys.get("breadcrumbsVisible"),
            Some(json!(true))
        );
        win.dispatch_event(&ctrl_shift_dot, bounds);
        assert!(win.view.editor_area.is_breadcrumb_picker_open());
        assert!(win.view.editor_area.breadcrumbs.is_picker_open());

        // 3. Turn breadcrumbs off -> config.breadcrumbs.enabled and breadcrumbsVisible become false,
        //    focusAndSelect refuses to open hidden state, and Ctrl+Shift+. invokes breadcrumbs.toggleToOn
        //    to re-enable breadcrumbs and immediately open the picker.
        win.handle_builtin_command_effects("breadcrumbs.toggle");
        assert_eq!(win.config.get::<bool>("breadcrumbs.enabled"), Some(false));
        assert!(!win.view.editor_area.breadcrumbs_enabled);
        assert!(!win.view.editor_area.is_breadcrumb_picker_open());
        assert_eq!(
            win.context_keys.get("config.breadcrumbs.enabled"),
            Some(json!(false))
        );
        assert_eq!(
            win.context_keys.get("breadcrumbsPossible"),
            Some(json!(true))
        );
        assert_eq!(
            win.context_keys.get("breadcrumbsVisible"),
            Some(json!(false))
        );

        win.handle_builtin_command_effects("breadcrumbs.focusAndSelect");
        assert!(!win.view.editor_area.is_breadcrumb_picker_open());

        assert_eq!(
            win.resolve_keybinding_with_scan_code(&KeyCombo::parse("ctrl+shift+.").unwrap()),
            KeyDispatchResult::Command {
                command: "breadcrumbs.toggleToOn".to_string(),
                args: None,
            }
        );
        win.dispatch_event(&ctrl_shift_dot, bounds);
        assert_eq!(win.config.get::<bool>("breadcrumbs.enabled"), Some(true));
        assert!(win.view.editor_area.breadcrumbs_enabled);
        assert!(win.view.editor_area.is_breadcrumb_picker_open());
        assert!(win.view.editor_area.breadcrumbs.is_picker_open());
        assert_eq!(
            win.context_keys.get("config.breadcrumbs.enabled"),
            Some(json!(true))
        );
        assert_eq!(
            win.context_keys.get("breadcrumbsPossible"),
            Some(json!(true))
        );
        assert_eq!(
            win.context_keys.get("breadcrumbsVisible"),
            Some(json!(true))
        );
        assert_eq!(
            win.view.title_bar.checked_commands.get("breadcrumbs.toggle"),
            Some(&true)
        );

        // 4. With no editor open and breadcrumbs disabled, Ctrl+Shift+. still toggles breadcrumbs back on
        //    without opening an empty picker.
        win.handle_builtin_command_effects("workbench.action.closeActiveEditor");
        win.handle_builtin_command_effects("breadcrumbs.toggle");
        assert_eq!(win.config.get::<bool>("breadcrumbs.enabled"), Some(false));
        win.dispatch_event(&ctrl_shift_dot, bounds);
        assert_eq!(win.config.get::<bool>("breadcrumbs.enabled"), Some(true));
        assert!(win.view.editor_area.breadcrumbs_enabled);
        assert!(!win.view.editor_area.is_breadcrumb_picker_open());

        // 5. When breadcrumbs are enabled but not possible while editing, Ctrl+Shift+. falls back to
        //    editor.action.inPlaceReplace.down cleanly.
        let fallback_ctx = ContextKeyService::new();
        fallback_ctx.set_bool("config.breadcrumbs.enabled", true);
        fallback_ctx.set_bool("breadcrumbsPossible", false);
        fallback_ctx.set_bool("breadcrumbsVisible", false);
        fallback_ctx.set_bool("editorTextFocus", true);
        fallback_ctx.set_bool("editorReadonly", false);
        assert_eq!(
            win.keybindings
                .handle_key(&KeyCombo::parse("ctrl+shift+.").unwrap(), &fallback_ctx)
                .as_deref(),
            Some("editor.action.inPlaceReplace.down")
        );
    }

    #[test]
    fn mru_editor_picker_lists_active_first_for_one_two_and_three_editors() {
        let picker_state = |w: &WorkbenchWindow| -> (Vec<String>, usize) {
            let prompt = w
                .view
                .prompt_overlay
                .active_prompt()
                .expect("MRU editor picker should be open");
            match prompt.kind {
                crate::notifications::ActivePromptKind::QuickPick {
                    items,
                    selected_index,
                    ..
                } => {
                    let uris = items
                        .iter()
                        .filter_map(|it| it.get("uri").and_then(Value::as_str).map(String::from))
                        .collect();
                    (uris, selected_index)
                }
                _ => panic!("expected QuickPick prompt"),
            }
        };
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));

        // 1 editor: active is at index 0 and stays selected on forward, backward, and wrap.
        let mut win = make_window();
        win.open_file("file:///one.rs", "one.rs", "1", false);
        win.open_mru_editor_picker_in_group(false);
        assert_eq!(picker_state(&win), (vec!["file:///one.rs".to_string()], 0));
        win.navigate_editor_picker(true);
        assert_eq!(picker_state(&win).1, 0);
        win.dispatch_event(&enter, bounds);
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///one.rs"
        );
        let esc = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
        win.open_mru_editor_picker_in_group(true);
        assert_eq!(picker_state(&win), (vec!["file:///one.rs".to_string()], 0));
        win.dispatch_event(&esc, bounds);
        assert!(!win.is_recent_editors_picker_open());

        // 2 editors: [two.rs (active), one.rs]; both forward and backward preselect index 1.
        win.open_file("file:///two.rs", "two.rs", "2", false);
        win.open_mru_editor_picker_in_group(false);
        assert_eq!(
            picker_state(&win),
            (
                vec!["file:///two.rs".to_string(), "file:///one.rs".to_string()],
                1
            )
        );
        // Stepping forward once wraps to index 0 (active editor); accepting keeps it focused.
        win.navigate_editor_picker(true);
        assert_eq!(picker_state(&win).1, 0);
        win.dispatch_event(&enter, bounds);
        assert!(!win.is_recent_editors_picker_open());
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///two.rs"
        );
        assert_eq!(win.view.focused_region, FocusedRegion::Editor);

        win.open_mru_editor_picker_in_group(true);
        assert_eq!(
            picker_state(&win),
            (
                vec!["file:///two.rs".to_string(), "file:///one.rs".to_string()],
                1
            )
        );
        win.dispatch_event(&esc, bounds);
        assert!(!win.is_recent_editors_picker_open());

        // 3 editors: [three.rs (active), two.rs, one.rs].
        win.open_file("file:///three.rs", "three.rs", "3", false);
        let expected_three = vec![
            "file:///three.rs".to_string(),
            "file:///two.rs".to_string(),
            "file:///one.rs".to_string(),
        ];
        // Forward preselects index 1 (previous MRU) and wraps 1 -> 2 -> 0 -> 1.
        win.open_mru_editor_picker_in_group(false);
        assert_eq!(picker_state(&win), (expected_three.clone(), 1));
        win.navigate_editor_picker(true);
        assert_eq!(picker_state(&win).1, 2);
        win.navigate_editor_picker(true);
        assert_eq!(picker_state(&win).1, 0);
        win.navigate_editor_picker(true);
        assert_eq!(picker_state(&win).1, 1);

        // Backward preselects last item (index 2, least recent) and wraps 2 -> 1 -> 0 -> 2.
        win.open_mru_editor_picker_in_group(true);
        assert_eq!(picker_state(&win), (expected_three, 2));
        win.navigate_editor_picker(false);
        assert_eq!(picker_state(&win).1, 1);
        win.navigate_editor_picker(false);
        assert_eq!(picker_state(&win).1, 0);
        win.dispatch_event(&enter, bounds);
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///three.rs"
        );
        assert_eq!(win.view.focused_region, FocusedRegion::Editor);
    }

    #[test]
    fn accessible_diff_viewer_f7_escape_announcements_and_word_highlight_parity() {
        use rustcode_platform::keybindings::{KeyCombo, KeyDispatchResult, KeybindingPlatform};
        use rustcode_platform::render::{EventResult, MockRenderSurface};

        assert_eq!(
            parity_command_title("editor.action.accessibleDiffViewer.next"),
            Some("Accessible Diff Viewer: Go to Next Difference")
        );
        assert_eq!(
            parity_command_title("editor.action.accessibleDiffViewer.prev"),
            Some("Accessible Diff Viewer: Go to Previous Difference")
        );
        assert_eq!(parity_command_title("closeAccessibleDiffViewer"), None);
        assert!(!PARITY_COMMAND_IDS.contains(&"closeAccessibleDiffViewer"));

        let kb = KeybindingService::new_for_platform(KeybindingPlatform::Windows);
        kb.load_keybindings_json(include_str!(
            "../../../../resources/default-keymaps/windows.json"
        ))
        .unwrap();
        let mut win = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 720.0);
        let f7 = InputEvent::KeyDown(KeyEvent::new(KeyCode::F7, Modifiers::none()));
        let shift_f7 = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::F7,
            Modifiers {
                shift: true,
                ..Modifiers::none()
            },
        ));
        let esc = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
        let down = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none()));
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));

        // 1. Outside a diff editor, F7 / Shift+F7 still navigate word highlights.
        win.open_file(
            "file:///words.rs",
            "words.rs",
            "val x = val + value + val\n",
            false,
        );
        win.view.focused_region = FocusedRegion::Editor;
        win.view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 0));
        win.sync_live_context_keys();
        assert_eq!(win.context_keys.get("isInDiffEditor"), Some(json!(false)));
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(json!(false))
        );
        assert_eq!(
            win.context_keys.get("hasWordHighlights"),
            Some(json!(true))
        );
        assert_eq!(
            win.resolve_keybinding_with_scan_code(&KeyCombo::parse("f7").unwrap()),
            KeyDispatchResult::Command {
                command: "editor.action.wordHighlight.next".to_string(),
                args: None,
            }
        );
        win.dispatch_event(&f7, bounds);
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().primary_position(),
            Position::new(0, 8)
        );
        win.dispatch_event(&shift_f7, bounds);
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().primary_position(),
            Position::new(0, 0)
        );

        // 2. Inside a diff editor, F7 opens the Accessible Diff Viewer, publishes
        //    `accessibleDiffViewerVisible`, announces the difference, and renders the overlay.
        win.view.editor_area.open_diff(
            "diff://src/app.rs",
            "app.rs (Working Tree)",
            "ctx\nold_one\nmid1\nmid2\nmid3\nold_two\nend\n",
            "ctx\nnew_one\nmid1\nmid2\nmid3\nnew_two\nend\n",
        );
        win.view.focused_region = FocusedRegion::Editor;
        win.sync_live_context_keys();
        assert_eq!(win.context_keys.get("isInDiffEditor"), Some(json!(true)));
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(json!(false))
        );
        assert_eq!(
            win.resolve_keybinding_with_scan_code(&KeyCombo::parse("f7").unwrap()),
            KeyDispatchResult::Command {
                command: "editor.action.accessibleDiffViewer.next".to_string(),
                args: None,
            }
        );

        win.dispatch_event(&f7, bounds);
        assert!(win.view.editor_area.is_accessible_diff_viewer_visible());
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(json!(true))
        );
        assert!(win
            .view
            .live_announcement
            .as_deref()
            .unwrap_or("")
            .contains("Difference 1 of 2"));

        let mut surface = MockRenderSurface::new(1024.0, 720.0);
        let scene = win.render(&mut surface);
        assert!(scene.contains_text("Difference 1 of 2"));
        assert!(scene.contains_text("F7 / Shift+F7 / Esc"));

        // Pressing F7 again advances to hunk 2; Shift+F7 returns to hunk 1.
        win.dispatch_event(&f7, bounds);
        assert_eq!(
            win.view
                .editor_area
                .active_diff_editor()
                .unwrap()
                .accessible_viewer
                .current_diff_index,
            1
        );
        assert!(win
            .view
            .live_announcement
            .as_deref()
            .unwrap_or("")
            .contains("Difference 2 of 2"));

        win.dispatch_event(&shift_f7, bounds);
        assert_eq!(
            win.view
                .editor_area
                .active_diff_editor()
                .unwrap()
                .accessible_viewer
                .current_diff_index,
            0
        );

        // VS Code has no `closeAccessibleDiffViewer` command or keybinding; Escape closes
        // the viewer directly inside the diff widget, updates `accessibleDiffViewerVisible`,
        // and emits the close announcement.
        assert!(!win.handle_parity_command("closeAccessibleDiffViewer"));
        assert_eq!(
            win.resolve_keybinding_with_scan_code(&KeyCombo::parse("escape").unwrap()),
            KeyDispatchResult::NoMatch
        );
        assert_eq!(win.dispatch_event(&esc, bounds), EventResult::Consumed);
        assert!(!win.view.editor_area.is_accessible_diff_viewer_visible());
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(json!(false))
        );
        assert_eq!(
            win.view.live_announcement.as_deref(),
            Some("Accessible Diff Viewer closed")
        );

        // Even when an `escape` keybinding would otherwise match (e.g. a conflicting Escape
        // binding or Zen Mode double-Esc), plain Escape still closes the visible viewer inside
        // the diff widget rather than being intercepted.
        win.keybindings
            .load_user_keybindings_json(
                r#"[{"key":"escape","command":"editor.action.cancelSelectionAnchor","when":"isInDiffEditor"}]"#,
            )
            .unwrap();
        win.view.focused_region = FocusedRegion::Sidebar;
        assert!(win.handle_parity_command("editor.action.accessibleDiffViewer.next"));
        win.sync_live_context_keys();
        assert_eq!(win.view.focused_region, FocusedRegion::Editor);
        assert!(win.view.editor_area.is_accessible_diff_viewer_visible());
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(json!(true))
        );
        assert_eq!(win.dispatch_event(&esc, bounds), EventResult::Consumed);
        assert!(!win.view.editor_area.is_accessible_diff_viewer_visible());
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(json!(false))
        );
        assert_eq!(
            win.view.live_announcement.as_deref(),
            Some("Accessible Diff Viewer closed")
        );
        win.keybindings.load_user_keybindings_json("[]").unwrap();

        // Zen Mode double-Esc does not exit Zen Mode when closing the Accessible Diff Viewer.
        win.toggle_zen_mode();
        assert!(win.view.layout.zen_mode);
        win.dispatch_event(&esc, bounds);
        win.dispatch_event(&f7, bounds);
        assert!(win.view.editor_area.is_accessible_diff_viewer_visible());
        assert_eq!(win.dispatch_event(&esc, bounds), EventResult::Consumed);
        assert!(!win.view.editor_area.is_accessible_diff_viewer_visible());
        assert!(win.view.layout.zen_mode);
        win.toggle_zen_mode();

        // 3. Re-open with F7, press Down to focus `+ new_one`, check live announcement,
        //    then Enter jumps cursor and closes viewer while syncing `accessibleDiffViewerVisible`.
        win.dispatch_event(&f7, bounds);
        assert!(win.view.editor_area.is_accessible_diff_viewer_visible());
        win.dispatch_event(&down, bounds);
        assert!(win
            .view
            .live_announcement
            .as_deref()
            .unwrap_or("")
            .contains("+ new_one"));
        win.dispatch_event(&enter, bounds);
        assert!(!win.view.editor_area.is_accessible_diff_viewer_visible());
        assert_eq!(
            win.context_keys.get("accessibleDiffViewerVisible"),
            Some(json!(false))
        );
        assert_eq!(
            win.view
                .editor_area
                .active_diff_editor()
                .unwrap()
                .modified_cursor_position(),
            Position::new(1, 0)
        );

        // 4. Developer Tools snapshot includes `accessibleDiffViewerVisible`.
        win.handle_builtin_command_effects("workbench.action.toggleDevTools");
        let devtools_text = win.view.editor_area.editors[DEVTOOLS_URI].text();
        assert!(
            devtools_text.contains("accessibleDiffViewerVisible = "),
            "DevTools snapshot missing accessibleDiffViewerVisible: {devtools_text}"
        );

        // 5. Diff editor with zero differences handles F7 gracefully without panicking.
        win.view.editor_area.open_diff(
            "diff://src/clean.rs",
            "clean.rs (Working Tree)",
            "same\nlines\n",
            "same\nlines\n",
        );
        win.view.focused_region = FocusedRegion::Editor;
        win.sync_live_context_keys();
        win.dispatch_event(&f7, bounds);
        assert!(win.view.editor_area.is_accessible_diff_viewer_visible());
        assert_eq!(
            win.view.live_announcement.as_deref(),
            Some("No differences")
        );
        win.dispatch_event(&esc, bounds);
        assert!(!win.view.editor_area.is_accessible_diff_viewer_visible());
    }

    #[test]
    fn run_view_add_configuration_writes_a_starter_launch_json() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
        let mut win = WorkbenchWindow::default();
        win.view.workspace.add_folder(dir.path().to_path_buf(), None);
        win.view
            .debug_sidebar
            .register_contributed_debuggers(&[rustcode_ext_host::manifest::DebuggerContribution {
                debugger_type: "lldb".to_string(),
                label: Some("CodeLLDB".to_string()),
                languages: vec!["rust".to_string()],
                ..Default::default()
            }]);
        win.handle_debug_extended_action(DebugExtendedAction::AddLaunchConfiguration);
        // It asks for the debugger first (hand-test notes T2).
        assert!(!dir.path().join(".vscode/launch.json").exists());
        let value = match win.view.prompt_overlay.active_prompt().map(|p| p.kind) {
            Some(crate::notifications::ActivePromptKind::QuickPick { items, .. }) => items
                .into_iter()
                .find(|i| i["label"] == "CodeLLDB")
                .expect("CodeLLDB row"),
            _ => panic!("Select debugger is not open"),
        };
        win.handle_local_prompt_action(PromptUiAction::SubmitQuickPick {
            id: String::new(),
            value,
        });
        let written = std::fs::read_to_string(dir.path().join(".vscode/launch.json")).unwrap();
        assert!(written.contains("\"lldb\""));
        assert!(!written.contains("\"configurations\": []"));
    }

    /// Hand-test note T2: Add Configuration offers a starter entry, not an empty list.
    #[test]
    fn test_launch_json_template_matches_project_kind() {
        let dir = tempfile::tempdir().unwrap();
        assert!(launch_json_template(None, dir.path()).contains("\"configurations\": []"));
        assert!(launch_json_template(Some("python"), dir.path()).contains("\"debugpy\""));
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
        let rust = launch_json_template(None, dir.path());
        assert!(rust.contains("\"lldb\""));
        let stripped = crate::workspace::strip_jsonc_comments_and_trailing_commas(&rust);
        let parsed: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(parsed["configurations"][0]["request"], "launch");
    }
}
