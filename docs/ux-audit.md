# RustCode 1.0 — Side-by-side VS Code UX Audit

This audit walks VS Code's default workbench and compares RustCode 1.0 against it, area by area.
It was written from the code (registered commands in `crates/rustcode-app/src/lib.rs`, handlers in
`crates/rustcode-workbench/src/window.rs`, default keymaps in `resources/default-keymaps/`, views
under `crates/rustcode-workbench/src/`), not from earlier feature lists.

Status: **parity** = behaves like VS Code for everyday use; **partial** = present with gaps listed;
**missing** = not available in 1.0.

## Workbench layout

| Area | Status | Notes / implementation |
|---|---|---|
| Activity bar, primary sidebar, panel, status bar | parity | `activitybar/`, `layout/`, `statusbar/`; toggles `workbench.action.toggleSidebar` (Ctrl+B), `togglePanel` (Ctrl+J) |
| Secondary sidebar | parity | `workbench.action.toggleAuxiliaryBar` (Ctrl+Alt+B) |
| Panel position (bottom/left/right) | parity | `workbench.action.positionPanel{Bottom,Left,Right}` |
| Editor groups & splits | parity | `splitEditor` (Ctrl+\\), `splitEditorDown`, group focus (Ctrl+1/2, Ctrl+K Ctrl+←/→), tab drag between groups |
| Title bar & menu bar | partial | Custom title bar and menus (`titlebar/`); the "Keyboard Shortcuts" menu entry points at a keybindings editor that 1.0 does not have |
| Zen mode, zoom | parity | `toggleZenMode` (Ctrl+K Z), `zoomIn/Out/Reset` (Ctrl+= / Ctrl+- / Ctrl+0) |
| Breadcrumbs, sticky scroll, minimap | parity | `breadcrumbs/`, editor sticky scroll, minimap; `editor.action.toggleMinimap` added in this audit |
| Full screen | missing | `workbench.action.toggleFullScreen` (F11) is not implemented |
| Multiple windows | parity | `workbench.action.newWindow` (Ctrl+Shift+N), single-instance IPC (`multi_window.rs`) |

## Editing

| Area | Status | Notes / implementation |
|---|---|---|
| Typing, undo/redo, multi-cursor, column selection | parity | Piece table + `UndoRedoStack`; Ctrl+D, Ctrl+Alt+↑/↓ |
| Find / replace in file | parity | `actions.find` (Ctrl+F), `startFindReplaceAction` (Ctrl+H) |
| Line operations | partial | Move/copy lines up/down exist; `editor.action.deleteLines` (Ctrl+Shift+K) and `selectHighlights` (Ctrl+Shift+L) are missing |
| Indent / outdent commands | partial | Tab/Shift+Tab work in the editor; the `editor.action.indentLines` / `outdentLines` commands are not registered |
| Comments | parity | `editor.action.commentLine` (Ctrl+/), `addCommentLine` (Ctrl+K Ctrl+C) |
| Folding | parity | `editor.fold/unfold/foldAll/unfoldAll` |
| Word wrap | parity | `editor.action.toggleWordWrap` (Alt+Z) added in this audit; `editor.wordWrap*` settings |
| Snippets | parity | TextMate snippet engine; extension snippets and user snippets (`<user data>/snippets`) |
| Format document / on save | parity | `editor.action.formatDocument`, `editor.formatOnSave` via LSP or extension providers |
| Encodings & EOL | parity | UTF-8 (BOM), UTF-16 LE/BE, Windows-1252, Shift JIS; LF/CRLF preserved |
| Large files | parity | Virtualized rendering, budgets enforced in CI (`large_file.rs`) |
| Hot exit | parity | `files.hotExit` with backups and crash recovery (Phase 12 M2) |

## Navigation & search

| Area | Status | Notes / implementation |
|---|---|---|
| Command palette, quick open | parity | Ctrl+Shift+P, Ctrl+P (`quickinput/`, `nucleo` fuzzy matching) |
| Go to line / symbol | parity | Ctrl+G, Ctrl+Shift+O, `showAllSymbols` |
| Go to definition / references / implementation | parity | F12, Shift+F12, Ctrl+F12, peek views |
| Navigate back / forward | missing | `workbench.action.navigateBack/Forward` (Alt+←/→) are not implemented |
| Editor history (reopen closed, next/previous editor) | missing | `reopenClosedEditor` (Ctrl+Shift+T), `nextEditor` / `previousEditor` |
| Close all editors | parity | `workbench.action.closeAllEditors` (Ctrl+K Ctrl+W) added in this audit |
| Workspace search & replace | parity | Ctrl+Shift+F / Ctrl+Shift+H, ripgrep engine, include/exclude globs |
| Problems | parity | `workbench.action.problems.focus`; problem matchers from tasks |
| Marker navigation | missing | `editor.action.marker.next/prev` (F8) |
| Open recent | missing | `workbench.action.openRecent` (Ctrl+R); recent workspaces are stored but not exposed in a picker |

## Settings, keybindings, themes

| Area | Status | Notes / implementation |
|---|---|---|
| `settings.json` (user, workspace, folder) | parity | JSONC, language-specific blocks, `inspect`, Restricted Mode filtering |
| Settings editor | parity | `workbench.action.openSettings` (Ctrl+,), `settings_ui/` |
| `keybindings.json` | parity | Chords, `when` clauses, user overrides |
| Keybindings editor UI | missing | `workbench.action.openGlobalKeybindings` has no editor; edit `keybindings.json` directly |
| Color & icon themes | parity | TextMate themes, file icon themes, product icon themes, High Contrast (dark/light, OS detection on Windows and macOS) |
| Theme picker | missing | `workbench.action.selectTheme` (Ctrl+K Ctrl+T); set `workbench.colorTheme` in settings |
| Profiles | partial | `ProfileManager` import/export of settings, keybindings and extensions; no profile switcher UI |
| Display language | parity | `workbench.action.configureLocale`, language packs |
| Import from VS Code | parity | `workbench.action.importVSCodeSettings`, first-run offer, `rustcode --import-vscode` |

## Source control, debugging, terminal, tasks

| Area | Status | Notes / implementation |
|---|---|---|
| Git status, stage, commit, diff | parity | Real `git` CLI (`GitCliBackend`), inline diff editor |
| Branches, stash, tags, blame, timeline | parity | Phase 11 M2 pickers, inline blame, timeline view |
| Merge conflicts | parity | CodeLens actions + 3-way merge editor |
| Debugging (DAP) | parity | `launch.json`, breakpoints, toolbar, variables/call stack; blocked in Restricted Mode |
| Integrated terminal | parity | Real PTY, splits, tabs, shell integration (OSC 633) |
| Tasks | parity | `tasks.json`, Ctrl+Shift+B, problem matchers, dependsOn, background tasks |
| Testing | parity | Testing view fed by extensions' test controllers |

## Extensions, remote, notebooks

| Area | Status | Notes / implementation |
|---|---|---|
| Extensions view & marketplace | parity | Open VSX search, install, update, packs, pre-release, `.vsix` install |
| Extension host | parity | Node.js host with the `vscode.*` API and 9 Node compat modules (see `docs/extension-compat-matrix.md`) |
| Webviews & custom editors | parity | System webview (`wry`) with `localResourceRoots` enforcement |
| Remote development | parity | SSH, Dev Containers, TCP tunnels through `rustcode-server` |
| Remote explorer view | missing | `workbench.view.remote`; remotes are reached through commands and the status bar indicator |
| Notebooks | partial | Notebook editor and `vscode.notebooks` API; no kernel picker UI beyond extension-provided controllers |

## Trust, accessibility, updates

| Area | Status | Notes / implementation |
|---|---|---|
| Workspace Trust | parity | Restricted Mode, banner, status item, manager editor, startup prompt |
| Screen readers | parity | `accesskit` (UIA, AT-SPI, NSAccessibility), `Alt+F1` help |
| IME | parity | Composition in editor, quick input and find |
| Updates | parity | Signed delta updates for archive installs; notifications for package-manager installs |

## Fixed in this audit

- `editor.action.toggleWordWrap` (Alt+Z), `editor.action.toggleMinimap`, and
  `workbench.action.closeAllEditors` (Ctrl+K Ctrl+W; Cmd on macOS) were added with tests.

## Phase 13 status

The tables above describe 1.0. Phase 13 added (not yet verified by CI): full screen, line and
selection commands, marker navigation, Go Back/Forward, editor history, Open Recent, theme and
profile pickers, a table-style keyboard shortcuts editor, a Welcome page, file nesting, the
Remote Explorer view, a Ports panel with port forwarding, a notebook kernel picker, a macOS
application menu, overlay scrollbars, smooth scrolling and widget color tokens.

Also added: VS Code `when` clauses on the default keymaps, interrupt for extension notebook
kernels, automatic port forwarding and chrome color tokens.

Still missing: committed reference screenshots and a verified CI run. Theme colors without a
surface here are listed in `tests/phase13-e2e/fixtures/unmapped-colors.json`, keybindings whose
condition differs in `when-differences.json`. See the Phase 13 section of
`rustcode-implementation-plan.md`.
