//! Built-in chrome localization string catalog bridging RustCode keys to canonical
//! VS Code `ms-ceintl.vscode-language-pack-*` section-scoped keys (`contents["vs/..."][key]`).

/// A single localizable workbench chrome string with its canonical VS Code language-pack mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromeStringEntry {
    /// RustCode key (e.g. `"menuBar.file"`, `"trust.bannerTitle"`).
    pub key: &'static str,
    /// UI domain category (`menus`, `activityBar`, `statusBar`, `explorer`, ...).
    pub domain: &'static str,
    /// VS Code `main.i18n.json` section path under `"contents"` (e.g. `"vs/workbench/browser/parts/titlebar/titlebarPart"`).
    pub vscode_section: &'static str,
    /// Key inside `vscode_section`.
    pub vscode_key: &'static str,
    /// Default built-in English message (may include `{0}`, `{name}`, or ICU `{count, plural, ...}`).
    pub default_en: &'static str,
}

/// Comprehensive built-in English chrome string catalog across every workbench domain.
pub const BUILTIN_CHROME_STRINGS: &[ChromeStringEntry] = &[
    // --- Menus ---
    ChromeStringEntry { key: "menuBar.file", domain: "menus", vscode_section: "vs/platform/menubar/common/menubar", vscode_key: "mFile", default_en: "File" },
    ChromeStringEntry { key: "menuBar.edit", domain: "menus", vscode_section: "vs/platform/menubar/common/menubar", vscode_key: "mEdit", default_en: "Edit" },
    ChromeStringEntry { key: "menuBar.selection", domain: "menus", vscode_section: "vs/platform/menubar/common/menubar", vscode_key: "mSelection", default_en: "Selection" },
    ChromeStringEntry { key: "menuBar.view", domain: "menus", vscode_section: "vs/platform/menubar/common/menubar", vscode_key: "mView", default_en: "View" },
    ChromeStringEntry { key: "menuBar.go", domain: "menus", vscode_section: "vs/platform/menubar/common/menubar", vscode_key: "mGoto", default_en: "Go" },
    ChromeStringEntry { key: "menuBar.run", domain: "menus", vscode_section: "vs/platform/menubar/common/menubar", vscode_key: "mRun", default_en: "Run" },
    ChromeStringEntry { key: "menuBar.terminal", domain: "menus", vscode_section: "vs/platform/menubar/common/menubar", vscode_key: "mTerminal", default_en: "Terminal" },
    ChromeStringEntry { key: "menuBar.help", domain: "menus", vscode_section: "vs/platform/menubar/common/menubar", vscode_key: "mHelp", default_en: "Help" },
    ChromeStringEntry { key: "menu.file.newFile", domain: "menus", vscode_section: "vs/workbench/contrib/files/browser/fileActions", vscode_key: "newUntitledFile", default_en: "New Text File" },
    ChromeStringEntry { key: "menu.file.newWindow", domain: "menus", vscode_section: "vs/workbench/browser/actions/windowActions", vscode_key: "newWindow", default_en: "New Window" },
    ChromeStringEntry { key: "menu.file.openFile", domain: "menus", vscode_section: "vs/workbench/browser/actions/workspaceActions", vscode_key: "openFile", default_en: "Open File..." },
    ChromeStringEntry { key: "menu.file.openFolder", domain: "menus", vscode_section: "vs/workbench/browser/actions/workspaceActions", vscode_key: "openFolder", default_en: "Open Folder..." },
    ChromeStringEntry { key: "menu.file.save", domain: "menus", vscode_section: "vs/workbench/contrib/files/browser/fileActions", vscode_key: "save", default_en: "Save" },
    ChromeStringEntry { key: "menu.file.saveAs", domain: "menus", vscode_section: "vs/workbench/contrib/files/browser/fileActions", vscode_key: "saveAs", default_en: "Save As..." },
    ChromeStringEntry { key: "menu.file.saveAll", domain: "menus", vscode_section: "vs/workbench/contrib/files/browser/fileActions", vscode_key: "saveAll", default_en: "Save All" },
    ChromeStringEntry { key: "menu.file.autoSave", domain: "menus", vscode_section: "vs/workbench/contrib/files/browser/files.contribution", vscode_key: "autoSave", default_en: "Auto Save" },
    ChromeStringEntry { key: "menu.file.closeEditor", domain: "menus", vscode_section: "vs/workbench/browser/parts/editor/editorActions", vscode_key: "closeEditor", default_en: "Close Editor" },
    ChromeStringEntry { key: "menu.file.closeFolder", domain: "menus", vscode_section: "vs/workbench/browser/actions/workspaceActions", vscode_key: "closeWorkspace", default_en: "Close Folder" },
    ChromeStringEntry { key: "menu.file.exit", domain: "menus", vscode_section: "vs/workbench/browser/actions/windowActions", vscode_key: "quit", default_en: "Exit" },
    ChromeStringEntry { key: "menu.edit.undo", domain: "menus", vscode_section: "vs/editor/browser/coreCommands", vscode_key: "undo", default_en: "Undo" },
    ChromeStringEntry { key: "menu.edit.redo", domain: "menus", vscode_section: "vs/editor/browser/coreCommands", vscode_key: "redo", default_en: "Redo" },
    ChromeStringEntry { key: "menu.edit.cut", domain: "menus", vscode_section: "vs/editor/contrib/clipboard/browser/clipboard", vscode_key: "actions.clipboard.cutLabel", default_en: "Cut" },
    ChromeStringEntry { key: "menu.edit.copy", domain: "menus", vscode_section: "vs/editor/contrib/clipboard/browser/clipboard", vscode_key: "actions.clipboard.copyLabel", default_en: "Copy" },
    ChromeStringEntry { key: "menu.edit.paste", domain: "menus", vscode_section: "vs/editor/contrib/clipboard/browser/clipboard", vscode_key: "actions.clipboard.pasteLabel", default_en: "Paste" },
    ChromeStringEntry { key: "menu.edit.find", domain: "menus", vscode_section: "vs/editor/contrib/find/browser/findController", vscode_key: "startFindAction", default_en: "Find" },
    ChromeStringEntry { key: "menu.edit.replace", domain: "menus", vscode_section: "vs/editor/contrib/find/browser/findController", vscode_key: "startReplace", default_en: "Replace" },
    ChromeStringEntry { key: "menu.view.commandPalette", domain: "menus", vscode_section: "vs/workbench/browser/parts/quickinput/quickInput", vscode_key: "showCommands", default_en: "Command Palette..." },
    ChromeStringEntry { key: "menu.view.toggleSidebar", domain: "menus", vscode_section: "vs/workbench/browser/actions/layoutActions", vscode_key: "toggleSidebar", default_en: "Primary Side Bar" },
    ChromeStringEntry { key: "menu.view.togglePanel", domain: "menus", vscode_section: "vs/workbench/browser/actions/layoutActions", vscode_key: "togglePanel", default_en: "Panel" },
    ChromeStringEntry { key: "menu.help.checkForUpdates", domain: "menus", vscode_section: "vs/workbench/contrib/update/browser/update", vscode_key: "checkForUpdates", default_en: "Check for Updates..." },
    ChromeStringEntry { key: "menu.help.about", domain: "menus", vscode_section: "vs/workbench/browser/actions/helpActions", vscode_key: "about", default_en: "About" },

    // --- Activity Bar ---
    ChromeStringEntry { key: "activityBar.explorer", domain: "activityBar", vscode_section: "vs/workbench/contrib/files/browser/files.contribution", vscode_key: "explore", default_en: "Explorer" },
    ChromeStringEntry { key: "activityBar.search", domain: "activityBar", vscode_section: "vs/workbench/contrib/search/browser/search.contribution", vscode_key: "search", default_en: "Search" },
    ChromeStringEntry { key: "activityBar.scm", domain: "activityBar", vscode_section: "vs/workbench/contrib/scm/browser/scm.contribution", vscode_key: "source control", default_en: "Source Control" },
    ChromeStringEntry { key: "activityBar.debug", domain: "activityBar", vscode_section: "vs/workbench/contrib/debug/browser/debug.contribution", vscode_key: "runAndDebug", default_en: "Run and Debug" },
    ChromeStringEntry { key: "activityBar.extensions", domain: "activityBar", vscode_section: "vs/workbench/contrib/extensions/browser/extensions.contribution", vscode_key: "extensions", default_en: "Extensions" },
    ChromeStringEntry { key: "activityBar.testing", domain: "activityBar", vscode_section: "vs/workbench/contrib/testing/browser/testing.contribution", vscode_key: "testing", default_en: "Testing" },
    ChromeStringEntry { key: "activityBar.remote", domain: "activityBar", vscode_section: "vs/workbench/contrib/remote/browser/remoteExplorer", vscode_key: "remote.explorer", default_en: "Remote Explorer" },
    ChromeStringEntry { key: "activityBar.accounts", domain: "activityBar", vscode_section: "vs/workbench/browser/parts/activitybar/activitybarPart", vscode_key: "accounts", default_en: "Accounts" },
    ChromeStringEntry { key: "activityBar.manage", domain: "activityBar", vscode_section: "vs/workbench/browser/parts/activitybar/activitybarPart", vscode_key: "manage", default_en: "Manage" },

    // --- Status Bar ---
    ChromeStringEntry { key: "statusBar.noProblems", domain: "statusBar", vscode_section: "vs/workbench/contrib/markers/browser/markers.contribution", vscode_key: "noProblems", default_en: "No Problems" },
    ChromeStringEntry { key: "statusBar.problemsSummary", domain: "statusBar", vscode_section: "vs/workbench/contrib/markers/browser/markers.contribution", vscode_key: "problemsSummary", default_en: "{0} Errors, {1} Warnings" },
    ChromeStringEntry { key: "statusBar.problemsCountIcu", domain: "statusBar", vscode_section: "vs/workbench/contrib/markers/browser/markers.contribution", vscode_key: "problemsCount", default_en: "{count, plural, =0 {No problems} one {# problem} other {# problems}}" },
    ChromeStringEntry { key: "statusBar.gitBranch", domain: "statusBar", vscode_section: "vs/workbench/contrib/scm/browser/scmViewService", vscode_key: "gitBranch", default_en: "Git Branch: {0}" },
    ChromeStringEntry { key: "statusBar.cursorPosition", domain: "statusBar", vscode_section: "vs/workbench/browser/parts/editor/editorStatus", vscode_key: "status.editor.selection.single", default_en: "Ln {0}, Col {1}" },
    ChromeStringEntry { key: "statusBar.indentationSpaces", domain: "statusBar", vscode_section: "vs/workbench/browser/parts/editor/editorStatus", vscode_key: "status.editor.indentation.spaces", default_en: "Spaces: {0}" },
    ChromeStringEntry { key: "statusBar.indentationTabs", domain: "statusBar", vscode_section: "vs/workbench/browser/parts/editor/editorStatus", vscode_key: "status.editor.indentation.tabs", default_en: "Tab Size: {0}" },
    ChromeStringEntry { key: "statusBar.encoding", domain: "statusBar", vscode_section: "vs/workbench/browser/parts/editor/editorStatus", vscode_key: "selectEncoding", default_en: "Select Encoding" },
    ChromeStringEntry { key: "statusBar.eol", domain: "statusBar", vscode_section: "vs/workbench/browser/parts/editor/editorStatus", vscode_key: "selectEOL", default_en: "Select End of Line Sequence" },
    ChromeStringEntry { key: "statusBar.languageMode", domain: "statusBar", vscode_section: "vs/workbench/browser/parts/editor/editorStatus", vscode_key: "selectLanguageMode", default_en: "Select Language Mode" },
    ChromeStringEntry { key: "statusBar.restrictedMode", domain: "statusBar", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrust", vscode_key: "restrictedMode", default_en: "Restricted Mode" },
    ChromeStringEntry { key: "statusBar.notifications", domain: "statusBar", vscode_section: "vs/workbench/browser/parts/notifications/notificationsStatus", vscode_key: "notifications", default_en: "Notifications" },

    // --- Command Palette ---
    ChromeStringEntry { key: "commandPalette.placeholder", domain: "commandPalette", vscode_section: "vs/workbench/contrib/quickaccess/browser/commandsQuickAccess", vscode_key: "commandsQuickAccessPlaceholder", default_en: "Type the name of a command to run." },
    ChromeStringEntry { key: "commandPalette.filePlaceholder", domain: "commandPalette", vscode_section: "vs/workbench/contrib/search/browser/anythingQuickAccess", vscode_key: "anythingQuickAccessPlaceholder", default_en: "Search files by name" },
    ChromeStringEntry { key: "commandPalette.noResults", domain: "commandPalette", vscode_section: "vs/platform/quickinput/browser/quickInput", vscode_key: "noMatchingResults", default_en: "No matching results" },

    // --- Explorer ---
    ChromeStringEntry { key: "explorer.title", domain: "explorer", vscode_section: "vs/workbench/contrib/files/browser/explorerViewlet", vscode_key: "explorerViewletTitle", default_en: "EXPLORER" },
    ChromeStringEntry { key: "explorer.openEditors", domain: "explorer", vscode_section: "vs/workbench/contrib/files/browser/views/openEditorsView", vscode_key: "openEditors", default_en: "Open Editors" },
    ChromeStringEntry { key: "explorer.noFolder", domain: "explorer", vscode_section: "vs/workbench/contrib/files/browser/views/emptyView", vscode_key: "noWorkspaceHelp", default_en: "You have not yet opened a folder." },
    ChromeStringEntry { key: "explorer.newFile", domain: "explorer", vscode_section: "vs/workbench/contrib/files/browser/fileActions", vscode_key: "newFile", default_en: "New File..." },
    ChromeStringEntry { key: "explorer.newFolder", domain: "explorer", vscode_section: "vs/workbench/contrib/files/browser/fileActions", vscode_key: "newFolder", default_en: "New Folder..." },
    ChromeStringEntry { key: "explorer.refresh", domain: "explorer", vscode_section: "vs/workbench/contrib/files/browser/fileActions", vscode_key: "refreshExplorer", default_en: "Refresh Explorer" },
    ChromeStringEntry { key: "explorer.collapseAll", domain: "explorer", vscode_section: "vs/workbench/contrib/files/browser/fileActions", vscode_key: "collapseExplorerFolders", default_en: "Collapse Folders in Explorer" },
    ChromeStringEntry { key: "explorer.outline", domain: "explorer", vscode_section: "vs/workbench/contrib/outline/browser/outlinePane", vscode_key: "outline.name", default_en: "Outline" },
    ChromeStringEntry { key: "explorer.timeline", domain: "explorer", vscode_section: "vs/workbench/contrib/timeline/browser/timelinePane", vscode_key: "timeline.name", default_en: "Timeline" },

    // --- Search ---
    ChromeStringEntry { key: "search.title", domain: "search", vscode_section: "vs/workbench/contrib/search/browser/searchView", vscode_key: "searchViewTitle", default_en: "SEARCH" },
    ChromeStringEntry { key: "search.placeholder", domain: "search", vscode_section: "vs/workbench/contrib/search/browser/searchView", vscode_key: "searchPlaceHolder", default_en: "Search" },
    ChromeStringEntry { key: "search.replacePlaceholder", domain: "search", vscode_section: "vs/workbench/contrib/search/browser/searchView", vscode_key: "replacePlaceHolder", default_en: "Replace" },
    ChromeStringEntry { key: "search.includePlaceholder", domain: "search", vscode_section: "vs/workbench/contrib/search/browser/searchView", vscode_key: "filesToInclude", default_en: "files to include" },
    ChromeStringEntry { key: "search.excludePlaceholder", domain: "search", vscode_section: "vs/workbench/contrib/search/browser/searchView", vscode_key: "filesToExclude", default_en: "files to exclude" },
    ChromeStringEntry { key: "search.resultsSummary", domain: "search", vscode_section: "vs/workbench/contrib/search/browser/searchView", vscode_key: "searchResultsSummary", default_en: "{0} results in {1} files" },
    ChromeStringEntry { key: "search.resultsCountIcu", domain: "search", vscode_section: "vs/workbench/contrib/search/browser/searchView", vscode_key: "searchResultsIcu", default_en: "{count, plural, =0 {No results found} one {# result in {files} file} other {# results in {files} files}}" },
    ChromeStringEntry { key: "search.matchCase", domain: "search", vscode_section: "vs/editor/contrib/find/browser/findWidget", vscode_key: "label.caseDescription", default_en: "Match Case" },
    ChromeStringEntry { key: "search.wholeWord", domain: "search", vscode_section: "vs/editor/contrib/find/browser/findWidget", vscode_key: "label.wordsDescription", default_en: "Match Whole Word" },
    ChromeStringEntry { key: "search.useRegex", domain: "search", vscode_section: "vs/editor/contrib/find/browser/findWidget", vscode_key: "label.regexDescription", default_en: "Use Regular Expression" },

    // --- Source Control (SCM) ---
    ChromeStringEntry { key: "scm.title", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "scmTitle", default_en: "SOURCE CONTROL" },
    ChromeStringEntry { key: "scm.titleBranch", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "scmTitleBranch", default_en: "SOURCE CONTROL: {0}" },
    ChromeStringEntry { key: "scm.commit", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "commit", default_en: "Commit" },
    ChromeStringEntry { key: "scm.commitMessagePlaceholder", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "commitMessage", default_en: "Message (Ctrl+Enter to commit)" },
    ChromeStringEntry { key: "scm.stagedChanges", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "stagedChanges", default_en: "Staged Changes" },
    ChromeStringEntry { key: "scm.changes", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "changes", default_en: "Changes" },
    ChromeStringEntry { key: "scm.mergeChanges", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "mergeChanges", default_en: "Merge Changes" },
    ChromeStringEntry { key: "scm.noRepository", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "noRepository", default_en: "No source control providers registered." },
    ChromeStringEntry { key: "scm.stageAll", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "stageAll", default_en: "Stage All Changes" },
    ChromeStringEntry { key: "scm.discardAll", domain: "scm", vscode_section: "vs/workbench/contrib/scm/browser/scmViewPane", vscode_key: "discardAll", default_en: "Discard All Changes" },

    // --- Debug ---
    ChromeStringEntry { key: "debug.title", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugViewlet", vscode_key: "debugTitle", default_en: "RUN AND DEBUG" },
    ChromeStringEntry { key: "debug.titleConfig", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugViewlet", vscode_key: "debugTitleConfig", default_en: "RUN AND DEBUG: {0}" },
    ChromeStringEntry { key: "debug.start", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugActions", vscode_key: "startDebug", default_en: "Start Debugging" },
    ChromeStringEntry { key: "debug.continue", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugCommands", vscode_key: "continueDebug", default_en: "Continue" },
    ChromeStringEntry { key: "debug.pause", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugCommands", vscode_key: "pauseDebug", default_en: "Pause" },
    ChromeStringEntry { key: "debug.stepOver", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugCommands", vscode_key: "stepOverDebug", default_en: "Step Over" },
    ChromeStringEntry { key: "debug.stepInto", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugCommands", vscode_key: "stepIntoDebug", default_en: "Step Into" },
    ChromeStringEntry { key: "debug.stepOut", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugCommands", vscode_key: "stepOutDebug", default_en: "Step Out" },
    ChromeStringEntry { key: "debug.restart", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugCommands", vscode_key: "restartDebug", default_en: "Restart" },
    ChromeStringEntry { key: "debug.stop", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/debugCommands", vscode_key: "stopDebug", default_en: "Stop" },
    ChromeStringEntry { key: "debug.variables", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/variablesView", vscode_key: "variablesSection", default_en: "Variables" },
    ChromeStringEntry { key: "debug.watch", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/watchExpressionsView", vscode_key: "watchSection", default_en: "Watch" },
    ChromeStringEntry { key: "debug.callStack", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/callStackView", vscode_key: "callStackSection", default_en: "Call Stack" },
    ChromeStringEntry { key: "debug.breakpoints", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/breakpointsView", vscode_key: "breakpointsSection", default_en: "Breakpoints" },
    ChromeStringEntry { key: "debug.console", domain: "debug", vscode_section: "vs/workbench/contrib/debug/browser/repl", vscode_key: "debugConsole", default_en: "Debug Console" },

    // --- Terminal ---
    ChromeStringEntry { key: "terminal.title", domain: "terminal", vscode_section: "vs/workbench/contrib/terminal/browser/terminal.contribution", vscode_key: "terminal", default_en: "Terminal" },
    ChromeStringEntry { key: "terminal.new", domain: "terminal", vscode_section: "vs/workbench/contrib/terminal/browser/terminalActions", vscode_key: "workbench.action.terminal.new", default_en: "New Terminal" },
    ChromeStringEntry { key: "terminal.split", domain: "terminal", vscode_section: "vs/workbench/contrib/terminal/browser/terminalActions", vscode_key: "workbench.action.terminal.split", default_en: "Split Terminal" },
    ChromeStringEntry { key: "terminal.kill", domain: "terminal", vscode_section: "vs/workbench/contrib/terminal/browser/terminalActions", vscode_key: "workbench.action.terminal.kill", default_en: "Kill Terminal" },
    ChromeStringEntry { key: "terminal.clear", domain: "terminal", vscode_section: "vs/workbench/contrib/terminal/browser/terminalActions", vscode_key: "workbench.action.terminal.clear", default_en: "Clear Terminal" },
    ChromeStringEntry { key: "terminal.outputTab", domain: "terminal", vscode_section: "vs/workbench/contrib/output/browser/output.contribution", vscode_key: "output", default_en: "Output" },
    ChromeStringEntry { key: "terminal.problemsTab", domain: "terminal", vscode_section: "vs/workbench/contrib/markers/browser/markers.contribution", vscode_key: "markers.panel.title.problems", default_en: "Problems" },
    ChromeStringEntry { key: "terminal.portsTab", domain: "terminal", vscode_section: "vs/workbench/contrib/remote/browser/tunnelView", vscode_key: "remote.tunnel.title", default_en: "Ports" },

    // --- Tasks ---
    ChromeStringEntry { key: "tasks.runTask", domain: "tasks", vscode_section: "vs/workbench/contrib/tasks/browser/abstractTaskService", vscode_key: "RunTaskAction.label", default_en: "Run Task" },
    ChromeStringEntry { key: "tasks.runBuildTask", domain: "tasks", vscode_section: "vs/workbench/contrib/tasks/browser/abstractTaskService", vscode_key: "BuildAction.label", default_en: "Run Build Task" },
    ChromeStringEntry { key: "tasks.runTestTask", domain: "tasks", vscode_section: "vs/workbench/contrib/tasks/browser/abstractTaskService", vscode_key: "TestAction.label", default_en: "Run Test Task" },
    ChromeStringEntry { key: "tasks.terminate", domain: "tasks", vscode_section: "vs/workbench/contrib/tasks/browser/abstractTaskService", vscode_key: "TerminateAction.label", default_en: "Terminate Task" },
    ChromeStringEntry { key: "tasks.configure", domain: "tasks", vscode_section: "vs/workbench/contrib/tasks/browser/abstractTaskService", vscode_key: "ConfigureTaskRunnerAction.label", default_en: "Configure Tasks..." },
    ChromeStringEntry { key: "tasks.noTasks", domain: "tasks", vscode_section: "vs/workbench/contrib/tasks/browser/abstractTaskService", vscode_key: "noTasksFound", default_en: "No tasks configured." },

    // --- Testing ---
    ChromeStringEntry { key: "testing.title", domain: "testing", vscode_section: "vs/workbench/contrib/testing/browser/testExplorerActions", vscode_key: "testingTitle", default_en: "TESTING" },
    ChromeStringEntry { key: "testing.runAll", domain: "testing", vscode_section: "vs/workbench/contrib/testing/browser/testExplorerActions", vscode_key: "runAllTests", default_en: "Run All Tests" },
    ChromeStringEntry { key: "testing.debugAll", domain: "testing", vscode_section: "vs/workbench/contrib/testing/browser/testExplorerActions", vscode_key: "debugAllTests", default_en: "Debug All Tests" },
    ChromeStringEntry { key: "testing.runWithCoverage", domain: "testing", vscode_section: "vs/workbench/contrib/testing/browser/testExplorerActions", vscode_key: "coverageAllTests", default_en: "Run All Tests with Coverage" },
    ChromeStringEntry { key: "testing.refresh", domain: "testing", vscode_section: "vs/workbench/contrib/testing/browser/testExplorerActions", vscode_key: "refreshTests", default_en: "Refresh Tests" },
    ChromeStringEntry { key: "testing.summaryIcu", domain: "testing", vscode_section: "vs/workbench/contrib/testing/browser/testResultsView", vscode_key: "testSummary", default_en: "{passed} passed, {failed, plural, =0 {0 failed} one {# failed} other {# failed}}" },

    // --- Notebooks ---
    ChromeStringEntry { key: "notebooks.addCodeCell", domain: "notebooks", vscode_section: "vs/workbench/contrib/notebook/browser/controller/insertCellActions", vscode_key: "notebookActions.insertCodeCell", default_en: "+ Code" },
    ChromeStringEntry { key: "notebooks.addMarkdownCell", domain: "notebooks", vscode_section: "vs/workbench/contrib/notebook/browser/controller/insertCellActions", vscode_key: "notebookActions.insertMarkdownCell", default_en: "+ Markdown" },
    ChromeStringEntry { key: "notebooks.runAll", domain: "notebooks", vscode_section: "vs/workbench/contrib/notebook/browser/controller/executeActions", vscode_key: "notebookActions.executeAll", default_en: "Run All" },
    ChromeStringEntry { key: "notebooks.clearOutputs", domain: "notebooks", vscode_section: "vs/workbench/contrib/notebook/browser/controller/executeActions", vscode_key: "notebookActions.clearAllOutputs", default_en: "Clear All Outputs" },
    ChromeStringEntry { key: "notebooks.selectKernel", domain: "notebooks", vscode_section: "vs/workbench/contrib/notebook/browser/viewParts/notebookKernelView", vscode_key: "selectKernel", default_en: "Select Kernel" },
    ChromeStringEntry { key: "notebooks.interruptKernel", domain: "notebooks", vscode_section: "vs/workbench/contrib/notebook/browser/controller/executeActions", vscode_key: "interrupt", default_en: "Interrupt" },
    ChromeStringEntry { key: "notebooks.restartKernel", domain: "notebooks", vscode_section: "vs/workbench/contrib/notebook/browser/controller/executeActions", vscode_key: "restart", default_en: "Restart" },

    // --- Extensions ---
    ChromeStringEntry { key: "extensions.title", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsViewlet", vscode_key: "extensionsTitle", default_en: "EXTENSIONS" },
    ChromeStringEntry { key: "extensions.searchPlaceholder", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsViewlet", vscode_key: "searchExtensions", default_en: "Search Extensions in Marketplace" },
    ChromeStringEntry { key: "extensions.installed", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsViewlet", vscode_key: "installed", default_en: "Installed" },
    ChromeStringEntry { key: "extensions.recommended", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsViewlet", vscode_key: "recommended", default_en: "Recommended" },
    ChromeStringEntry { key: "extensions.install", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsActions", vscode_key: "installAction", default_en: "Install" },
    ChromeStringEntry { key: "extensions.uninstall", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsActions", vscode_key: "uninstallAction", default_en: "Uninstall" },
    ChromeStringEntry { key: "extensions.enable", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsActions", vscode_key: "enableAction", default_en: "Enable" },
    ChromeStringEntry { key: "extensions.disable", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsActions", vscode_key: "disableAction", default_en: "Disable" },
    ChromeStringEntry { key: "extensions.update", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsActions", vscode_key: "updateAction", default_en: "Update" },
    ChromeStringEntry { key: "extensions.reloadRequired", domain: "extensions", vscode_section: "vs/workbench/contrib/extensions/browser/extensionsActions", vscode_key: "reloadRequired", default_en: "Reload Required" },

    // --- Settings ---
    ChromeStringEntry { key: "settings.title", domain: "settings", vscode_section: "vs/workbench/contrib/preferences/browser/settingsEditor2", vscode_key: "settingsEditorName", default_en: "Settings" },
    ChromeStringEntry { key: "settings.searchPlaceholder", domain: "settings", vscode_section: "vs/workbench/contrib/preferences/browser/settingsEditor2", vscode_key: "SearchSettings.AriaLabel", default_en: "Search settings" },
    ChromeStringEntry { key: "settings.scopeUser", domain: "settings", vscode_section: "vs/workbench/contrib/preferences/browser/settingsEditor2", vscode_key: "userSettings", default_en: "User" },
    ChromeStringEntry { key: "settings.scopeWorkspace", domain: "settings", vscode_section: "vs/workbench/contrib/preferences/browser/settingsEditor2", vscode_key: "workspaceSettings", default_en: "Workspace" },
    ChromeStringEntry { key: "settings.scopeFolder", domain: "settings", vscode_section: "vs/workbench/contrib/preferences/browser/settingsEditor2", vscode_key: "folderSettings", default_en: "Folder" },
    ChromeStringEntry { key: "settings.openJson", domain: "settings", vscode_section: "vs/workbench/contrib/preferences/browser/preferencesActions", vscode_key: "openSettingsJson", default_en: "Open Settings (JSON)" },
    ChromeStringEntry { key: "settings.restrictedNotice", domain: "settings", vscode_section: "vs/workbench/contrib/preferences/browser/settingsTree", vscode_key: "restrictedSettingNotice", default_en: "This setting can only be applied in a trusted workspace." },
    ChromeStringEntry { key: "settings.keybindingsTitle", domain: "settings", vscode_section: "vs/workbench/contrib/preferences/browser/keybindingsEditor", vscode_key: "keybindingsEditorName", default_en: "Keyboard Shortcuts" },
    ChromeStringEntry { key: "settings.configureDisplayLanguage", domain: "settings", vscode_section: "vs/workbench/contrib/localizations/browser/localizationsActions", vscode_key: "configureLocale", default_en: "Configure Display Language" },

    // --- Notifications ---
    ChromeStringEntry { key: "notifications.empty", domain: "notifications", vscode_section: "vs/workbench/browser/parts/notifications/notificationsCenter", vscode_key: "notificationsEmpty", default_en: "No new notifications" },
    ChromeStringEntry { key: "notifications.clearAll", domain: "notifications", vscode_section: "vs/workbench/browser/parts/notifications/notificationsActions", vscode_key: "clearNotifications", default_en: "Clear All Notifications" },
    ChromeStringEntry { key: "notifications.doNotDisturb", domain: "notifications", vscode_section: "vs/workbench/browser/parts/notifications/notificationsActions", vscode_key: "toggleDoNotDisturbMode", default_en: "Toggle Do Not Disturb Mode" },
    ChromeStringEntry { key: "notifications.dismiss", domain: "notifications", vscode_section: "vs/workbench/browser/parts/notifications/notificationsActions", vscode_key: "clearNotification", default_en: "Clear Notification" },
    ChromeStringEntry { key: "notifications.countIcu", domain: "notifications", vscode_section: "vs/workbench/browser/parts/notifications/notificationsStatus", vscode_key: "notificationCount", default_en: "{count, plural, =0 {No notifications} one {# new notification} other {# new notifications}}" },

    // --- Welcome ---
    ChromeStringEntry { key: "welcome.title", domain: "welcome", vscode_section: "vs/workbench/contrib/welcomeGettingStarted/browser/gettingStarted", vscode_key: "welcome.title", default_en: "Welcome" },
    ChromeStringEntry { key: "welcome.subtitle", domain: "welcome", vscode_section: "vs/workbench/contrib/welcomeGettingStarted/browser/gettingStarted", vscode_key: "welcome.subtitle", default_en: "Editing evolved" },
    ChromeStringEntry { key: "welcome.start", domain: "welcome", vscode_section: "vs/workbench/contrib/welcomeGettingStarted/browser/gettingStarted", vscode_key: "start", default_en: "Start" },
    ChromeStringEntry { key: "welcome.recent", domain: "welcome", vscode_section: "vs/workbench/contrib/welcomeGettingStarted/browser/gettingStarted", vscode_key: "recent", default_en: "Recent" },
    ChromeStringEntry { key: "welcome.cloneRepository", domain: "welcome", vscode_section: "vs/workbench/contrib/welcomeGettingStarted/browser/gettingStarted", vscode_key: "cloneRepo", default_en: "Clone Git Repository..." },
    ChromeStringEntry { key: "welcome.connectTo", domain: "welcome", vscode_section: "vs/workbench/contrib/welcomeGettingStarted/browser/gettingStarted", vscode_key: "connectTo", default_en: "Connect to..." },
    ChromeStringEntry { key: "welcome.walkthroughs", domain: "welcome", vscode_section: "vs/workbench/contrib/welcomeGettingStarted/browser/gettingStarted", vscode_key: "walkthroughs", default_en: "Walkthroughs" },

    // --- Workspace Trust ---
    ChromeStringEntry { key: "trust.promptTitle", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrust", vscode_key: "trustPromptTitle", default_en: "Do you trust the authors of the files in this folder?" },
    ChromeStringEntry { key: "trust.promptBody", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrust", vscode_key: "trustPromptBody", default_en: "Code provides features that may automatically execute files in this folder. If you don't trust the authors of these files, we recommend continuing in Restricted Mode." },
    ChromeStringEntry { key: "trust.trustParentCheckbox", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrust", vscode_key: "trustParent", default_en: "Trust the authors of all files in the parent folder '{0}'" },
    ChromeStringEntry { key: "trust.yesTrust", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrust", vscode_key: "yesTrust", default_en: "Yes, I trust the authors" },
    ChromeStringEntry { key: "trust.noRestrict", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrust", vscode_key: "noRestrict", default_en: "No, I don't trust the authors" },
    ChromeStringEntry { key: "trust.manageTitle", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrustEditor", vscode_key: "workspaceTrustEditor", default_en: "Workspace Trust" },
    ChromeStringEntry { key: "trust.bannerMessage", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrust", vscode_key: "restrictedModeBanner", default_en: "Restricted Mode is intended for safe code browsing. Trust this window to enable all features." },
    ChromeStringEntry { key: "trust.bannerMessageFolder", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspace.contribution", vscode_key: "restrictedModeBannerFolderMessage", default_en: "Restricted Mode is intended for safe code browsing. Trust this folder to enable all features." },
    ChromeStringEntry { key: "trust.bannerMessageWorkspace", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspace.contribution", vscode_key: "restrictedModeBannerWorkspaceMessage", default_en: "Restricted Mode is intended for safe code browsing. Trust this workspace to enable all features." },
    ChromeStringEntry { key: "trust.manageAction", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrust", vscode_key: "manage", default_en: "Manage" },
    ChromeStringEntry { key: "trust.learnMoreAction", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspace.contribution", vscode_key: "restrictedModeBannerLearnMore", default_en: "Learn More" },
    ChromeStringEntry { key: "trust.bannerClose", domain: "trust", vscode_section: "vs/workbench/browser/parts/banner/bannerPart", vscode_key: "closeBanner", default_en: "Close Banner" },
    ChromeStringEntry { key: "trust.revokeAction", domain: "trust", vscode_section: "vs/workbench/contrib/workspace/browser/workspaceTrustEditor", vscode_key: "dontTrust", default_en: "Don't Trust" },

    // --- Dialogs ---
    ChromeStringEntry { key: "dialogs.ok", domain: "dialogs", vscode_section: "vs/platform/dialogs/common/dialogs", vscode_key: "ok", default_en: "OK" },
    ChromeStringEntry { key: "dialogs.cancel", domain: "dialogs", vscode_section: "vs/platform/dialogs/common/dialogs", vscode_key: "cancel", default_en: "Cancel" },
    ChromeStringEntry { key: "dialogs.save", domain: "dialogs", vscode_section: "vs/workbench/services/dialogs/common/fileDialogService", vscode_key: "save", default_en: "Save" },
    ChromeStringEntry { key: "dialogs.dontSave", domain: "dialogs", vscode_section: "vs/workbench/services/dialogs/common/fileDialogService", vscode_key: "dontSave", default_en: "Don't Save" },
    ChromeStringEntry { key: "dialogs.unsavedPrompt", domain: "dialogs", vscode_section: "vs/workbench/services/dialogs/common/fileDialogService", vscode_key: "saveChangesMessage", default_en: "Do you want to save the changes you made to {0}?" },
    ChromeStringEntry { key: "dialogs.deleteConfirm", domain: "dialogs", vscode_section: "vs/workbench/contrib/files/browser/fileActions", vscode_key: "confirmDeleteMessageFile", default_en: "Are you sure you want to delete '{0}'?" },
    ChromeStringEntry { key: "dialogs.restartToUpdate", domain: "dialogs", vscode_section: "vs/workbench/contrib/update/browser/update", vscode_key: "restartToUpdate", default_en: "Restart to Update" },
    ChromeStringEntry { key: "dialogs.openExternalUrl", domain: "dialogs", vscode_section: "vs/workbench/contrib/url/browser/trustedDomains", vscode_key: "openUrlPrompt", default_en: "Do you want RustCode to open the external website?" },
    ChromeStringEntry { key: "dialogs.crashRecovered", domain: "dialogs", vscode_section: "vs/workbench/electron-sandbox/window", vscode_key: "crashRecovered", default_en: "RustCode recovered from an unexpected crash. Open crash report?" },

    // --- Accessibility ---
    ChromeStringEntry { key: "accessibility.accessibleViewTitle", domain: "accessibility", vscode_section: "vs/workbench/contrib/accessibility/browser/accessibleView", vscode_key: "accessibleView", default_en: "Accessible View" },
    ChromeStringEntry { key: "accessibility.openAccessibleView", domain: "accessibility", vscode_section: "vs/workbench/contrib/accessibility/browser/accessibleViewActions", vscode_key: "openAccessibleView", default_en: "Open Accessible View" },
    ChromeStringEntry { key: "accessibility.screenReaderDetected", domain: "accessibility", vscode_section: "vs/workbench/contrib/accessibility/browser/accessibilityConfiguration", vscode_key: "screenReaderDetected", default_en: "Screen Reader Optimized Mode Enabled" },
];

/// Look up a built-in chrome string entry by its RustCode `key`.
pub fn find_chrome_entry(key: &str) -> Option<&'static ChromeStringEntry> {
    BUILTIN_CHROME_STRINGS.iter().find(|e| e.key == key)
}

/// Return all distinct UI domain labels covered by [`BUILTIN_CHROME_STRINGS`].
pub fn chrome_domains() -> Vec<&'static str> {
    let mut domains = Vec::new();
    for entry in BUILTIN_CHROME_STRINGS {
        if !domains.contains(&entry.domain) {
            domains.push(entry.domain);
        }
    }
    domains
}
