# RustCode v2.0 — 1:1 VS Code & Original Extension Compatibility Implementation Plan

> **Master Roadmap & Progress Tracker** for `https://github.com/revelino01/vscode-in-rust.git`.
>
> All legacy **v1.0 (Phases 0–13)** checklists and superseded prototype blueprints have been cleared. Historical v1.0 release notes remain archived in [CHANGELOG.md](CHANGELOG.md). This document is the authoritative, code-verified **v2.0** plan to achieve a **1:1 Visual Studio Code experience in Rust with unmodified VS Code extension compatibility**.

---

## 1. v1.0 Foundation & Verified Gap Baseline

RustCode v1.0 established a 9-crate Cargo workspace (`rustcode-base`, `rustcode-platform`, `rustcode-editor`, `rustcode-terminal`, `rustcode-protocols`, `rustcode-remote`, `rustcode-ext-host`, `rustcode-workbench`, `rustcode-app`) plus `ext-host-js/`, running on a locked-in native Rust hybrid stack (`winit` + `wgpu` + `cosmic-text`, live Node.js `NodeExtHostProcess`, `alacritty_terminal` + `portable-pty`, `wry`, TextMate + `tree-sitter`, `git` CLI, `ripgrep` + `nucleo-matcher`, `rusqlite` / `arboard` / `rfd` / `dirs`, `accesskit`, and `rustcode-remote`).

A full code audit at the v1.0 baseline (`HEAD` at the start of v2.0) compared against **Microsoft VS Code `1.149.0` / `1.95+`** established the exact starting baseline that v2.0 closes:

| Dimension | v1.0 Verified Baseline | Original Microsoft VS Code (`1.149.0` / `1.95+`) | Target v2.0 Phase |
|---|---|---|---|
| **Desktop Runtime Wiring** | Tokio runtime not entered on `winit` thread (30 `try_current()` LSP/DAP/TreeView sites no-op); UI creates `pty: None` terminals; Settings UI edits never saved to disk; AltGr/Option stripped; multi-window command broadcast leak; frozen `accesskit`; `ci.yml` runs 0 tests | Live async LSP/DAP/TreeViews, real PTYs, comment-preserving persistence, full international input, isolated windows, live ARIA, full CI | **Phase 1** |
| **Extension Host & `vscode.*` API** | `vscode.version = '1.95.0'`; 13 partial namespaces; 5 Rust managers unwired (`scm`/`debug`/`tasks`/`auth`/`vfs`); `await_responses = false`; raw URI string passed to language providers; only 3 activation events (no 1.74+ implicit activation); 6 parsed-only contributions (`grammars`, `keybindings`, etc.); ephemeral `globalState`/`workspaceState` | Full `vscode.*` API surface, implicit + full activation events, real `TextDocument` + `CancellationToken`, ESM + CJS, `deactivate()`, all contribution points wired, persisted storage | **Phase 2** |
| **GPU Renderer, Themes & Icons** | 5 `Scene` primitives (no Image/SVG/wavy path/strikethrough/transforms); mid-frame atlas reset bug; broken font fallback & BiDi/RTL; 6 themes (no `include`, no `semanticTokenColors`, broken descendant scope specificity); 137 color tokens read (`≤ 104/175` drawn); `vs-seti` font only (0 SVG/PNG icons); plain Markdown | Full visual fidelity (SVG/PNG icons, folder icons, `include` themes, semantic highlighting, full theme token coverage, hover states, rich Markdown, BiDi/RTL, 120 FPS) | **Phase 3** |
| **Editor Engine (Monaco Parity)** | PieceTable O(N) copies on keystroke (`refresh_merge_conflicts`) & frame (`matching_bracket_pair`); 6 encodings (`save_async` writes UTF-8); no `Ctrl+Left/Right/Backspace/Delete` or `PageUp/Down`; `is_dirty` never clears on undo; unwired `SnippetRegistry`; overlapping Inlay Hints; read-only Diff Editor | Full Monaco editing, multi-cursor, 40+ encodings, spec-compliant TextMate + 45+ grammars, interactive snippets, full Find/Replace/Folding/Wrap/Minimap/Widgets, editable word-level Diff | **Phase 4** |
| **Workbench, Workspaces, Config & Keymaps** | 71 default settings (no `[lang]`, no schema, no hot-reload); 156 commands (ignore args); 84–90 keybindings (4 shadowed on macOS, no `-command` unbind, `args` dropped, no scan codes); 0 `.code-workspace` support; `files.exclude`/`search.exclude` ignored; no Trash; missing Status Bar pickers; QuickInput doesn't scroll; hardcoded Secondary Sidebar; 3 context menu locations | Full flexible layout, multi-root `.code-workspace`, full Status Bar pickers, complete Search/QuickInput/Settings/Keybindings UIs, Notification Center, full context menus & keymap parity | **Phase 5** |
| **LSP, DAP, Git & Merge Editor** | LSP Server→Client `id` collision & broken `LocationLink`; 5 hardcoded external LSP binaries; DAP drops `runInTerminal`, ignores `preLaunchTask`, spawns bare `node` (no `js-debug`); Git lacks `push`/`pull`/`fetch`/`sync`/rebase/hunk staging; read-only Merge Editor Result pane | Spec-compliant LSP 3.17 + bundled core language features; full DAP + `js-debug` + Watch/Breakpoints/Console; complete Git workflow & editable 3-Way Merge Editor | **Phase 6** |
| **Terminal, Tasks, Testing, Notebooks & Webviews** | Passive unwired OSC 633; no terminal copy/paste/Find/hyperlinks/TUI keys; tasks run in Output Panel (no TTY); Testing discards run output & lacks coverage/collapse; toy single-line `NotebookKernel` & append-only cells; `wry` missing `Content-Type`/`--vscode-*`/CSP + Z-order overlay occlusion | Full PTY terminal w/ shell integration injection, terminal-backed tasks + auto-detect, full Testing/Coverage, embedded-editor Jupyter Notebooks, hardened Webviews | **Phase 7** |
| **Marketplace, Profiles, Remote, CLI, Security, A11y & I18n** | `curl` marketplace (no pagination/version rollback/pack UI/auto-update); Profile switch wipes default keybindings; no WAL SQLite; no Remote-WSL, `BatchMode=yes` SSH, no Compose/Features; missing 30+ `code` CLI flags & stdin `-`; no portable mode or URI schemes; macOS updater breaks `.app`; 1 partial `de` pack (27 strings); 19 a11y roles / no Audio Cues | Native HTTP marketplace & full Profiles; Remote-WSL/SSH/Dev Containers/Dual ExtHost; complete `code` CLI, portable mode, URI schemes, reliable updater, hardened trust/secrets, full A11y & VS Code language packs | **Phase 8** |
| **Certification & Verification** | Uncommitted golden PNGs; 500 ms loose driver scroll check; synthetic `.vsix` tests masking live desktop wiring bugs | Top-50 unmodified real `.vsix` CI matrix, live-swapchain goldens (`≤ 0.1%`), full keymap/color parity & enforced GPU/RAM/latency budgets on every push | **Phase 9** |

---

## 2. Scope & Explicitly Out-of-Scope Boundaries

### In Scope (v2.0)
- **1:1 Visual Studio Code desktop IDE experience in Rust** on Windows, Linux, and macOS (architecture, visual fidelity, editor/Monaco mechanics, workbench chrome, multi-root workspaces, LSP/DAP/Git/Terminal/Tasks/Testing/Notebooks/Webviews/Remote/CLI/Security/Accessibility/I18n).
- **Original, unmodified VS Code extension compatibility** in the Node.js extension host (`ext-host-js/vscode-api/` + `rustcode-ext-host`), targeting modern core VS Code extension APIs and verified against real downloaded `.vsix` packages.

### Explicitly Out of Scope (v2.0)
- **AI, Chat, Agents & MCP Surfaces:** GitHub Copilot, Inline Completions / Ghost Text (`registerInlineCompletionItemProvider`), Chat Panel, Inline Chat (`Ctrl+I`), Agent Mode, Agent Sessions (`--agents`, `chat`, `agent` CLI subcommands), `vscode.lm`, `vscode.chat`, and Model Context Protocol (`mcp.json`, `--add-mcp`, `contributes.mcpServerDefinitionProviders`).
- **Proprietary Microsoft Services & Lock-In:** Direct Visual Studio Marketplace API coupling (Open VSX remains the legal default alongside local `.vsix` installation and configurable `extensions.gallery.serviceUrl`), Microsoft telemetry (`telemetry-core.json`), cloud Settings Sync, GitHub Codespaces, and Microsoft's proprietary VS Code Tunnels relay (`code tunnel`).

---

## 3. Recommended Porting Workflow (`/rust-anything`) & Anti-Drift Guardrails

### Using `/rust-anything` for Pure-Logic VS Code Subsystems (Recommended)
Where exact edge-case equivalence with original Microsoft VS Code TypeScript code matters most, **using `/rust-anything` is recommended** instead of guessing semantics by hand:
- **Best candidates for `/rust-anything` (`analyze` → `bridge` → `record` → `diff` → `bench` → `gate`):**
  - `when`-clause parser & evaluator (`ContextKeyExpr`: `not in`, `<`/`<=`/`>`/`>=`, object `in`, regexes, scoping)
  - Comment-preserving JSONC edit engine (`jsonc-parser` formatting/AST edits for `settings.json` / `keybindings.json`)
  - TextMate scope specificity matcher & snippet parser/transform engine (`${1:?if:else}`, `\u`/`\l`/`\U`/`\L`)
  - Keybinding precedence, `-command` negation, and scan-code layout-independent resolution
  - Word-level / Patience diff & 3-way conflict-marker synthesis algorithms
  - `language-configuration.json` indentation & on-enter rules
- Record edge-case inputs from upstream VS Code (or its open-source packages such as `vscode-textmate` / `jsonc-parser`), require `diff` at `N/N` and `gate` green before lifting/integrating into workspace crates, and never loosen a `gate` verdict silently.

### Mandatory v2.0 Anti-Drift & Honesty Guardrails
1. **No `[x]` Without Live Production Wiring:** A milestone checkbox MUST NOT be ticked if the feature only passes in `#[tokio::test]` / headless mocks while remaining unwired or broken in `rustcode --features desktop`.
2. **Real Unmodified `.vsix` Verification:** Extension compatibility milestones MUST be verified with unmodified `.vsix` binaries running over live `NodeExtHostProcess`, not synthetic stub extensions that omit `TextDocument` or `CancellationToken` checks.
3. **Locked-In Native Stack:** Preserve `winit` + `wgpu` + `cosmic-text`, live Node.js `NodeExtHostProcess`, `alacritty_terminal` + `portable-pty`, `wry`, TextMate + `tree-sitter`, `git` CLI, `ripgrep` + `nucleo-matcher`, `rusqlite`/`arboard`/`rfd`/`dirs`, `accesskit`, and `rustcode-remote` behind clean trait boundaries (`Mock*`/`Headless*` preserved for CI unit tests, real backends wired in `desktop`).
4. **Synchronized Trackers on Every Milestone:** Completing any milestone updates `README.md`, `rustcode-implementation-plan.md`, `docs/extension-compat-matrix.md`, and `docs/ux-audit.md` in the same PR.

---

## 4. Phase Dependency Graph (v2.0 Phases 1–9)

```mermaid
flowchart TD
    P1["Phase 1: Production Wiring, Critical Fixes & Live CI Gate"]
    P2["Phase 2: Original VS Code Extension Host & Core vscode.* API"]
    P3["Phase 3: GPU Renderer, Full Themes, SVG Icons & Rich Markdown"]
    P4["Phase 4: Monaco 1:1 Text Buffer, Syntax, Snippets & Diff Editor"]
    P5["Phase 5: Workbench Chrome, Multi-Root, Search, Settings & Keymaps"]
    P6["Phase 6: Spec-Compliant LSP 3.17, Full DAP/js-debug, Git & Merge"]
    P7["Phase 7: Real PTY Terminal, Terminal Tasks, Testing, Notebooks & Webviews"]
    P8["Phase 8: Marketplace, Profiles, Remote (WSL/SSH/Containers), CLI & Packaging"]
    P9["Phase 9: v2.0 1:1 Parity Certification, Top-50 .vsix & Golden Suite"]

    P1 --> P2
    P1 --> P3
    P1 --> P4
    P2 --> P5
    P3 --> P5
    P4 --> P5
    P2 --> P6
    P4 --> P6
    P5 --> P7
    P6 --> P7
    P2 --> P8
    P5 --> P8
    P7 --> P8
    P8 --> P9
```

---

## 5. Master v2.0 Progress Tracker (Phases 1–9)

### Phase 1 — Production Runtime Wiring, Critical Fixes & Automated CI Gate
> **Goal:** Make every subsystem already implemented in the codebase actually run in the live `rustcode --features desktop` binary, eliminate showstopper runtime/input/multi-window defects, and restore automated CI testing on every push/PR.

- [x] **M1.1 — Tokio UI-Thread Runtime & Real PTY Wiring** (`rustcode-app/{main,desktop,runtime}.rs`, `rustcode-workbench/{window,terminal_panel}.rs`, `rustcode-terminal`)
  - Enter the `RuntimeLoop` Tokio runtime guard on the desktop UI thread (or route all 30 `Handle::try_current()` LSP/DAP/TreeView call sites through an explicit `tokio::runtime::Handle`), unblocking live auto-LSP, completions, hover, definition, formatting, `formatOnSave`, contributed TreeViews, and DAP toolbar/state sync.
  - Wire `PortablePtyBackend` (local) and `RemotePtySpawner` (remote) into `TerminalPanelView` (`ensure_default_terminal`, `create_terminal`, `split_active_terminal`, `workbench.action.terminal.new`, `vscode.window.createTerminal`) so production terminals spawn real interactive PTYs rather than `pty: None` one-shot `cmd /C` / `sh -c` calls.
- [x] **M1.2 — International Input, Desktop Launch & Multi-Window Isolation** (`rustcode-app/{desktop,runtime,multi_window,crash_recovery}.rs`, `rustcode-app/src/lib.rs`)
  - Fix AltGr (Windows/Linux) and Option (macOS) text input in `desktop.rs` (`translate_winit_key`) so non-US keyboards can type `@`, `€`, `[`, `]`, `{`, `}`, `\`, `|`, `~`, and accented characters.
  - Replace `opts.gui` gates in `runtime.rs` with `use_os_backends` so normal desktop launches (`rustcode` / `rustcode .`) perform empty-window session restore, Workspace Trust startup prompts, and first-run VS Code migration offers.
  - Scope `RustCodeContext::dispatch_to_sinks` to the active/invoking window (fixing multi-window command broadcast leaks), give each desktop window isolated watcher/autosave/trust/crash-backup state and `user_settings_path`/`user_keybindings_path`/`argv_path` persistence, and absolutize relative paths before forwarding via `SingleInstanceIpc` (with cryptographic tokens and `0600` Unix socket auth).
- [x] **M1.3 — Settings Persistence, Comment-Preserving JSONC & Broken Menus/Commands/Keymaps** (`rustcode-platform/{configuration,keybindings}`, `rustcode-workbench/{settings_ui,titlebar,context_menu,window}`, `rustcode-app/src/lib.rs`, `resources/default-keymaps/`)
  - Flush `SettingsUiView::pending_writes` to `settings.json` on disk; replace destructive whole-file JSON rewrite with comment-preserving JSONC span/AST edits (candidate for `/rust-anything` against `jsonc-parser`) so `settings.json` and `keybindings.json` with comments save cleanly.
  - Fix all 8 dead Title Bar / macOS native menu commands (`editor.action.undo`/`redo`, `copyLinesDownAction`, `moveLinesUpAction`/`DownAction`, `goToReferences`, `debug.continue`/`stepOver`), dead `editor.action.addCommentLine` (`Ctrl+K Ctrl+C`), dead `editor.action.peekDefinition`, and live no-op `editor.action.quickFix` (`Ctrl+.`); register all 19 unregistered handled commands in `CommandRegistry`.
  - Fix modifier-order normalization in `generate-keymaps.js` and `KeybindingService` tests to eliminate all 4 shadowed/dead macOS bindings (`editor.fold`, `editor.unfold`, `findInFiles`, `terminal.split`), fix close-only `Ctrl+Shift+U` (`toggleOutput`) on Windows/macOS, and align canonical VS Code command IDs (`workbench.action.toggleSidebarVisibility`, `renameFile`, `deleteFile`, `Ctrl+0` vs `Ctrl+Numpad0`, cross-file `F8`).
- [x] **M1.4 — Live Desktop Accessibility, Automated CI Gate & Release Pipeline Fixes** (`rustcode-app/src/desktop.rs`, `.github/workflows/{ci,full-tests,release}.yml`)
  - Wire `accesskit_adapter.process_event(&win.os_window, &event)` and incremental `update_if_active` calls into `desktop.rs`.
  - Restore automated `cargo test --workspace` (default + `desktop`), `ext-host-js/test.js`, `clippy -D warnings`, Linux desktop builds, and GUI smoke tests in `.github/workflows/ci.yml` on push/PR; pass `-Desktop`/`--desktop` in `full-tests.yml` installer steps; set `RUSTCODE_PACKAGE_ARCH` in `release.yml` to fix the macOS `arm64`/`x64` `.dmg` overwrite collision; make `--smoke-screenshot` verify the live desktop swapchain path.

**Phase 1 Exit Criteria:** Launching `rustcode` (built with `--features desktop`) opens real PTY shells, attaches real LSP/DAP servers on user edits, persists visual Settings UI changes into commented `settings.json`, handles AltGr/Option and multi-window commands cleanly, emits live AccessKit updates, and runs full tests + clippy automatically on CI.

> **Phase 1 Verified Completion Summary:**
> - **Runtime, PTYs, Input & Isolation:** Entered the Tokio runtime guard on the desktop UI thread (`desktop.rs`/`runtime.rs`), wired `LocalPtySpawner` (`PortablePtyBackend`) & `RemotePtySpawner` into live desktop terminals, fixed AltGr/Option typing, replaced `opts.gui` gates with `interactive_desktop`, scoped `dispatch_to_sinks` to the active window with isolated per-window runtime/watcher/autosave/trust/backup/settings/keybindings state, and hardened `SingleInstanceIpc` (absolutized paths, 256-bit CSPRNG tokens, Windows Named Pipe with Protected DACL / Unix `0600` sockets). Also fixed the Windows DPAPI empty-slice `CryptProtectData` bug in `os_ux.rs`.
> - **`/rust-anything` JSONC Gate:** Ported comment-preserving JSONC editing in `crates/rustcode-platform/src/configuration/jsonc_edit.rs` and wired it into `ConfigurationService`, `SettingsUiView`, and `KeybindingService` (**1373/1373** exact diff vs `jsonc-parser@3.3.1`, 0 dropped, 89% coverage, `rust-anything gate` passed with zero loosened flags, 14/14 crate unit tests).
> - **Commands, Keymaps, A11y, CI & Live Smoke:** Fixed all dead menu/editor/debug commands, registered the 19 previously unregistered handled commands, cleared all 4 shadowed macOS bindings & close-only `Ctrl+Shift+U` (`tier1_keymap_parity.test.js` green across Windows/Linux/macOS), wired live `accesskit` event & incremental tree updates, restored automated 3-OS test/clippy/build/smoke CI in `.github/workflows/ci.yml` (plus `full-tests.yml` `-Desktop`/`--desktop` & `release.yml` `RUSTCODE_PACKAGE_ARCH`), and verified live desktop swapchain `--smoke-screenshot` (`1280x800 @1x`, non-flat PNG verified, 0 clippy warnings across default & `--features desktop`).

---

### Phase 2 — Original VS Code Extension Host & Core `vscode.*` API Compatibility
> **Goal:** Run unmodified real VS Code `.vsix` extensions cleanly inside the Node.js extension host, closing all runtime crashes, unwired managers, activation gaps, and core `vscode.*` API omissions.

- [x] **M2.1 — Extension Lifecycle, Implicit 1.74+ Activation, ESM & Watchdog Recovery** (`rustcode-ext-host`, `ext-host-js/`, `rustcode-app/src/runtime.rs`)
  - Implement VS Code 1.74+ implicit activation events (derived from `contributes.{commands,languages,views,customEditors,debuggers,taskDefinitions,authentication,localizations}`) plus full explicit activation events (`onStartupFinished`, `workspaceContains:*`, `onView:*`, `onUri`, `onWebviewPanel:*`, `onFileSystem:*`, `onCustomEditor:*`, `onDebug*`, `onTaskType:*`, `onAuthenticationRequest:*`, `onNotebook*`, `onTerminalProfile:*`).
  - Fix first-run `onCommand:<cmd>` to await activation completion and automatically re-execute the command with its arguments.
  - Add ESM (`"type": "module"` / `.mjs`) dynamic `import()` support, invoke `deactivate()` on shutdown/reload/disable/uninstall, isolate one `NodeExtHostProcess` per window, run `inspect_node_runtime` at spawn, make the unresponsive-host watchdog actually kill & restart hung hosts (with user opt-out/backoff), and pass `RUSTCODE_L10N_BUNDLE` from Rust into the host environment.
- [x] **M2.2 — Wire Disconnected Rust Managers & Fix Core RPC Contracts** (`rustcode-ext-host`, `ext-host-js/`, `rustcode-workbench`, `rustcode-app`)
  - Wire all 5 disconnected Rust managers (`ExtHostScmManager`, `ExtHostDebugManager`, `ExtHostTaskManager`, `ExtHostAuthManager`, `ExtHostVfsManager`) end-to-end into `rustcode-workbench` and `rustcode-app`.
  - Enable `ExtHostWindowManager::set_await_responses(true)` in production so `show*Message`, `showQuickPick`, and `showInputBox` await user selection/dismissal.
  - Fix `ext-host-js/rpc-bridge.js` to construct and pass real `TextDocumentProxy` instances and `CancellationToken`s to every language provider instead of raw URI strings.
  - Fix `types.js` (`Location.uri`, `DocumentLink.target`, `CallHierarchyItem.uri`, `TypeHierarchyItem.uri`) to hold real `Uri` objects; forward arguments and await return values across `commands.executeCommand`; persist `ExtensionContext.{globalState,workspaceState}` in SQLite (`Memento`); move `storageUri`/`globalStorageUri`/`logUri` into isolated `<user-data>/globalStorage` & `workspaceStorage` directories outside `extPath`; apply `ExtensionContext.environmentVariableCollection` to spawned PTYs.
- [x] **M2.3 — High-Frequency Missing `vscode.*` APIs & `vscode.comments` Namespace** (`ext-host-js/vscode-api/*.js`, `rustcode-ext-host`, `rustcode-workbench`)
  - Bump `vscode.version` target as parity lands (`1.95.0` → `1.100+` core).
  - **`vscode.window`:** Implement `withProgress`, `setStatusBarMessage`, `showOpenDialog`, `showSaveDialog`, `showWorkspaceFolderPick`, `createQuickPick`, `createInputBox` (buttons, steps, separators, `canPickMany`), `createTextEditorDecorationType` + real `TextEditor.setDecorations` rendering, `TextEditor.{revealRange, insertSnippet, edit(setEndOfLine)}`, `registerUriHandler`, `registerTerminalLinkProvider`, `registerTerminalProfileProvider`, `registerFileDecorationProvider`, `registerWebviewPanelSerializer`, `tabGroups`, `activeColorTheme`, `state`, `activeTerminal`, `terminals`, `Pseudoterminal` (`options.pty`), `StatusBarItem(id, alignment, priority)` + `backgroundColor`/`color`, `TreeView.{reveal, title, description, message, badge, selection, onDidChangeCheckboxState}`, and missing window/terminal/notebook events.
  - **`vscode.workspace`:** Implement `createFileSystemWatcher`, `onWillSaveTextDocument` (`waitUntil`), `on{Will,Did}{Create,Delete,Rename}Files`, incremental `onDidChangeTextDocument` `contentChanges`, `workspaceFile`, `updateWorkspaceFolders`, `notebookDocuments`, `openNotebookDocument`, `save`/`saveAs`, `TextDocument.getWordRangeAtPosition`, async-safe `WorkspaceConfiguration.inspect`, `overrideInLanguage`, and custom-scheme routing for all `workspace.fs` methods.
  - **`vscode.commands` & `vscode.languages`:** Implement `commands.registerTextEditorCommand`; implement `languages.register{DocumentSymbol, WorkspaceSymbol, DocumentHighlight, DocumentRangeFormattingEdit, OnTypeFormattingEdit, FoldingRange, SelectionRange, LinkedEditingRange, Color, EvaluatableExpression, InlineValues, DocumentDropEdit, DocumentPasteEdit, Declaration}Provider`, `getDiagnostics`, `onDidChangeDiagnostics`, `getLanguages`, `setTextDocumentLanguage`, `match`, `setLanguageConfiguration`, `createLanguageStatusItem`, full `DocumentFilter` matching (`scheme`/`pattern`/`notebookType`), and full `DiagnosticCollection` methods.
  - **Other namespaces & `types.js`:** Add `vscode.comments` (`createCommentController`, `CommentThread`, `CommentReply`), `env.asExternalUri`, `env.logLevel`, `authentication.getSession` full provider flow & options, `tasks.fetchTasks`/`executeTask` real provider & execution wiring, `tests` coverage APIs & `TestItem` live sync, and complete `types.js` (`Uri.{joinPath, with, isUri}`, `WorkspaceEdit.{createFile, deleteFile, renameFile}`, `DocumentSymbol`, `SymbolInformation`, `CompletionList`, `DiagnosticTag`, `DiagnosticRelatedInformation`, `ProgressLocation`, `QuickPickItemKind`, `QuickInputButtons`, `ColorThemeKind`, `ExtensionMode`, `ExtensionKind`, `TabInput*`, `FileDecoration`, etc.).
- [x] **M2.4 — Wire All Manifest Contribution Points & Unmodified `.vsix` Gate** (`rustcode-ext-host/src/manifest/`, `rustcode-app/src/runtime.rs`, `tests/`)
  - Wire every currently parsed-only/dead-end contribution point: `grammars`, `keybindings` (with `mac`/`win`/`linux`/`args`), `debuggers`, `taskDefinitions`, `authentication`, `jsonValidation`, full `configuration` defaults/schemas into `ConfigurationService` & Settings UI, `languages.{extensions, aliases, filenames, filenamePatterns, firstLine}`; stop theme hot-install from overwriting the user's active theme.
  - Parse and wire missing core VS Code contribution points: `configurationDefaults`, `colors`, `breakpoints`, `notebooks`, `notebookRenderer`, `notebookPreload`, `semanticTokenTypes`/`Modifiers`/`Scopes`, `typescriptServerPlugins`, `markdown.{markdownItPlugins, previewStyles, previewScripts}`, `terminal` (profiles), `walkthroughs`, `resourceLabelFormatters`, `html.customData`, `css.customData`, `problemPatterns`, `commands.{enablement, icon, shortTitle}`, `extensionKind`, `l10n` dir.
  - Build a real-`.vsix` integration gate exercising unmodified downloaded packages (Prettier, ESLint, rust-analyzer, Error Lens, Todo Tree, GitLens, One Dark Pro, YAML, Markdown All in One) end-to-end.

**Phase 2 Exit Criteria:** Unmodified real `.vsix` extensions activate implicitly and via `onStartupFinished`/`onCommand`, receive real `TextDocument`s and `CancellationToken`s, persist state, show interactive prompts/progress, render decorations/views/SCM/tasks/debug adapters, and pass the Phase 2 unmodified-`.vsix` gate.

> **Phase 2 Verified Completion Summary:**
> - **Host Lifecycle, RPC & Core API (`vscode.version = '1.100.0'`):** Implemented VS Code 1.74+ implicit + full explicit activation events, first-run `onCommand` auto re-execution, CJS + ESM (`"type": "module"` / `.mjs` / `.cjs`) loading, `deactivate()`, per-window isolated `NodeExtHostProcess`, `inspect_node_runtime`, `ExtHostSupervisor` auto-restarting watchdog (`extensions.autoRestartOnHang`), and `RUSTCODE_L10N_BUNDLE`/`VSCODE_NLS_CONFIG` forwarding. Wired all 5 previously disconnected Rust managers (`scm`, `debug`, `tasks`, `auth`, `vfs`), enabled `ExtHostWindowManager::set_await_responses(true)` in production, fixed `rpc-bridge.js` to pass real `TextDocumentProxy` + `CancellationToken`s, added SQLite-backed Memento + isolated `<user-data>/{globalStorage,workspaceStorage,logs}` directories, wired `EnvMutatingPtySpawner` (`environmentVariableCollection`), expanded to 14 `vscode-api/` namespaces (incl. `vscode.comments`), 53 `ProviderType`s, 21 Rust domain managers, and 40 parsed & wired manifest contribution points (`ExtensionContributionRegistry`, without theme hot-install overwrite).
> - **Live Unmodified Open VSX `.vsix` Gate (10/10 PASS):** Verified via `node tests/phase2-vsix-gate/runner.js --live`, `cargo test -j 2 -p rustcode-ext-host --test phase2_exthost_suite` (default + `--features desktop` SQLite Memento), `real_vsix_gate`, `phase2_live_wiring`, and `node ext-host-js/test.js`. All 10 unmodified Open VSX `.vsix` packages passed live activation & behavior checks (`esbenp.prettier-vscode` 12.4.0 ESM, `dbaeumer.vscode-eslint` 3.0.34, `rust-lang.rust-analyzer` 0.4.3142, `usernamehw.errorlens` 3.30.0, `gruntfuggly.todo-tree` 0.0.215, `eamodio.gitlens` 2026.12.40410, `zhuangtongfa.Material-theme` 3.20.7, `PKief.material-icon-theme` 5.41.0, `redhat.vscode-yaml` 2.1.2026112008, `yzhang.markdown-all-in-one` 3.6.2); honest caveats and remaining Phase 4/6/7 desktop gaps are tracked in [docs/extension-compat-matrix.md](docs/extension-compat-matrix.md).

---

### Phase 3 — GPU Renderer, Full Themes, SVG File Icons & Rich Markdown
> **Goal:** Upgrade the `wgpu`/`cosmic-text` rendering pipeline, theme engine, and icon renderer so VS Code themes, SVG icon packs, rich Markdown, hover states, and BiDi/RTL render faithfully at 120 FPS.

- [x] **M3.1 — Scene Primitives, Font Shaping, BiDi/RTL & Atlas Reliability** (`rustcode-platform/src/render/{scene,wgpu_surface,font,codicons}.rs`)
  - Extend `Scene` with raster `Image` textures, SVG rasterization (`resvg` / `tiny-skia`), vector path/wavy/dashed strokes (for real wavy diagnostic squiggles and dashed borders), `strikethrough`/`overline` on `GlyphRun`, 2D transforms (enabling `~spin`/`~pulse` Codicons), shadow corner radii, and theme-driven swapchain clear color.
  - Fix mid-frame glyph atlas overflow by flushing/splitting render passes before clearing the atlas texture.
  - Fix CSS comma-separated font-family fallback chains, pass `line_height`/`tab_size` into `GlyphRun` shaping, remove silent 16,384-char truncation where visible, implement BiDi/RTL visual↔logical caret and hit-testing (`unicode-bidi`), and add linear-light alpha blending / configurable LCD subpixel AA.
- [x] **M3.2 — Full Theme Engine & Color Token Parity** (`rustcode-platform/src/theme/`, `rustcode-platform/src/render/theme_style.rs`, `resources/default-themes/`)
  - Implement theme `include` inheritance chains; replace stub `dark_plus.json`/`light_plus.json` with full definitions and ship VS Code's remaining built-in themes (Visual Studio Dark/Light, Monokai, Monokai Dimmed, Solarized Dark/Light, Abyss, Kimbie Dark, Quiet Light, Red, Tomorrow Night Blue).
  - Support `semanticHighlighting`, `semanticTokenColors`, token `background`, `editor.tokenColorCustomizations`, `editor.semanticTokenColorCustomizations`, multi-theme `"[A][B]"` & wildcard `"[*Dark*]"` customization blocks, and Linux OS High Contrast detection.
  - Replace broken TextMate scope matcher with spec-compliant specificity (multi-scope descendant chains, exclusions `-`, tie-breaking last-wins, full `fontStyle` bold/italic/underline/strikethrough — candidate for `/rust-anything`).
  - Expand `theme_style.rs` from 137 read tokens to full workbench/editor/terminal/diff/git/bracket/symbol/chart/hover/focus coverage (eliminating fallback masking and drawing all 16 `terminal.ansi*`, `diffEditor.*`, `gitDecoration.*`, `editorGutter.*`, `editorOverviewRuler.*`, `editorIndentGuide.*`, and hover/active tokens).
- [x] **M3.3 — Full Icon Theme Renderer (SVG/PNG + Folders) & Rich Markdown Surface** (`rustcode-platform/src/render/file_icons.rs`, `rustcode-platform/src/theme/`, `rustcode-editor/src/view/lsp_widgets.rs`, `rustcode-workbench`)
  - Replace the `vs-seti`-only hardcode in `FileIcons` with a full `IconTheme` renderer supporting SVG and PNG file/folder/open-folder/root icons (Material Icon Theme, VSCode Icons, VS Code Modern Icons, `vs-minimal`), `light`/`highContrast` overrides, `hidesExplorerArrows`, custom icon fonts, and `ProductIconTheme` glyph overrides.
  - Build a shared rich Markdown renderer (word wrapping, scrolling, clickable links, tables, blockquotes, ordered/unordered lists, strikethrough, syntax-highlighted fenced code blocks, inline images) used across Hover, Extension Details, Notebook Markdown cells, Release Notes, and Welcome/Walkthroughs.

**Phase 3 Exit Criteria:** Material Icon Theme (SVG icons + folders), Monokai/Solarized/Dark+ themes (`include` chains), semantic token colors, `fontStyle` italics/strikethrough, RTL text editing, hover states, and wrapped Markdown hovers render accurately on GPU at 120 FPS.

> **Phase 3 Verified Completion Summary:**
> - **GPU Primitives, Shaping, BiDi & Split-Pass Atlas Safety:** Extended `Scene` & `WgpuRenderSurface` with `ImageData`/`ImageQuad` (atlas + LRU texture cache), `svg.rs` (`resvg 0.45` + `tiny-skia 0.11` HiDPI & `currentColor` rasterizer), GPU SDF `VectorPath` (`Solid`/`Dashed`/`Dotted`/`Wavy` squiggles), `GlyphRun` `strikethrough`/`overline`/`line_height`/`tab_size`, `Transform2D` (`~spin`/`~pulse` Codicons), `RoundedShadow`, theme-driven `Scene.clear_color`, linear-light + `swash` dual-source subpixel AA, CSS font-family fallback chains, >16,384-char chunked shaping, `unicode-bidi` UAX #9 BiDi/RTL caret & hit-testing, and GPU-readback-tested split-pass mid-frame glyph/image atlas flushing.
> - **`/rust-anything` TextMate/Semantic Scope Gate & 17 Built-In Themes:** Ported spec-compliant scope specificity & semantic fallback matching in `crates/rustcode-platform/src/theme/scope_matcher.rs` (**3233/3233** exact diff vs `vscode-textmate`, 0 dropped, 98% line coverage, `rust-anything gate` passed with zero loosened flags, 14/14 crate tests). Shipped recursive cycle-safe `include` chains, full `dark_plus`/`light_plus` + all 17 built-in VS Code themes, `semanticTokenColors`, multi-theme/wildcard customization blocks, Linux OS High Contrast detection, and 400+ color tokens in `theme_style.rs` (wired across terminal ANSI, diff, git decorations, gutters, overview ruler, indent guides, and hover/active states).
> - **SVG/PNG Icons & Rich Markdown Surface:** Replaced the `vs-seti`-only hardcode with full `IconThemeRenderer` (SVG/PNG/custom font file, folder, open-folder, root-folder icons, `light`/`highContrast`, `hidesExplorerArrows`, built-in `vs-minimal` & `vs-seti`, verified against Material Icon Theme's 1,261 SVGs), wired `ProductIconTheme` glyph/font overrides into `codicons.rs`, and wired the shared rich Markdown renderer (`crates/rustcode-platform/src/render/markdown.rs`) across all 5 surfaces (Editor Hover, Extensions Detail, Notebook Markdown cells, Release Notes / Markdown Preview, and Welcome Walkthroughs). *(Enforced live-swapchain 120 FPS & pixel-golden CI certification remains Phase 9 `M9.2`.)*

---

### Phase 4 — Monaco 1:1 Text Buffer, Syntax Engines, Snippets & Diff Editor
> **Goal:** Match VS Code's Monaco editor behavior, performance on large files, TextMate/tree-sitter highlighting, snippets, widgets, and interactive diffing.

- [ ] **M4.1 — Buffer Performance, CRLF/EOL, Undo/Redo & 40+ Encodings** (`rustcode-editor/src/{model,document,view}/`)
  - Eliminate per-keystroke full-buffer `to_string()` in `refresh_merge_conflicts`, per-frame full-buffer `to_string()` in `matching_bracket_pair`, and double-copy `tree-sitter` edits (wire incremental `apply_tree_sitter_edit` + lazy line-chunk scanning); add `editor.maxTokenizationLineLength` (20,000) and align 20 MB / 300k-line thresholds.
  - Implement CRLF split protection across piece edits, majority EOL detection, buffer-converting `set_eol`, CRLF-preserving Enter, typing undo coalescing / undo stops, saved-version `is_dirty` clearing on undo, and cross-file workspace undo.
  - Expose 40+ encodings via `encoding_rs` (plus BOM-less UTF-16 & `files.autoGuessEncoding`), fix `EditorView::save_async` to honor `TextDocument.encoding`, add a read-only binary/hex viewer fallback, default `files.autoSave` to `"off"`, and call `AutoSaveService::unregister` on close.
- [ ] **M4.2 — Complete Navigation, Multi-Cursor, Editing Commands & Visual Decorations** (`rustcode-editor/src/{cursor,view,viewmodel}/`)
  - Implement word & CamelCase subword navigation/deletion (`Ctrl+Left/Right`, `Ctrl+Shift+Left/Right`, `Ctrl+Backspace/Delete`), `PageUp/Down`, `Ctrl+Home/End`, `Ctrl+Up/Down` viewport scroll, smart `Home`, `Ctrl+L`, `Ctrl+Enter`/`Ctrl+Shift+Enter`, `Ctrl+Shift+\` jump to bracket, arrow selection collapse, drag-and-drop selected text, linked editing, auto-indent on paste & outdent on `}`, format-on-type, format selection, `trimTrailingWhitespace`/`insertFinalNewline`/`trimFinalNewlines`, Join Lines, Sort Lines, Delete Duplicate Lines, Transform Case, Transpose, Overtype (`Insert`), `cursorRedo`, and `editor.wordSeparators` / `Shift+Alt+A` block comment.
  - Make comments, line move/duplicate, indent/outdent, copy/cut, Enter, bracket auto-close, and `delete_lines` truly multi-cursor; distribute multi-line paste across matching cursor counts; add `Alt+Click`, `Ctrl+K Ctrl+D`, `Shift+Alt+I`, and visual-column box selection (`Ctrl+Shift+Alt+Arrows`).
  - Render Git gutter diff bars, Quick Fix lightbulbs (`💡`), Overview Ruler markers, indentation guides, occurrence highlights, `renderWhitespace`, `renderControlCharacters`, `rulers`, `lineNumbers` (`relative`/`interval`/`off`), cursor styles (`block`/`underline`), and `TextEditorDecorationType` (`DecorationModel`).
- [ ] **M4.3 — Spec-Compliant TextMate + Tree-Sitter, Core Grammars, Snippets & Language Config** (`rustcode-editor/src/{syntax,snippets,language_config}/`, `rustcode-base/src/lib.rs`)
  - Fix TextMate engine (capture sub-`patterns`, external grammar includes `source.*`, injections, trailing `\n`, `\G`, Oniguruma compatibility, multi-digit/escaped backrefs, nested captures, full scope stack, `fontStyle`, scanner caching — candidate for `/rust-anything` against `vscode-textmate`), respect TextMate precedence cleanly alongside `tree-sitter`, and ship core language grammars + `language-configuration.json` covering 45+ common languages + filename detection (`Dockerfile`, `Makefile`, `CMakeLists.txt`, `.gitignore`, `.env`, etc.) and distinct `javascriptreact`/`typescriptreact`/`jsonc`/`scss`/`less` IDs.
  - Wire `SnippetRegistry` + `SnippetSession` into autocomplete and user/extension snippets with conditionals (`${1:+if}`, `${1:?a:b}`), `\u`/`\l`/`\U`/`\L` transforms, choice dropdown UI, multiline indentation adjustment, local timezone, all `$TM_*`/`$WORKSPACE_*`/`$CURSOR_*` variables, and full edit-op mirror sync.
  - Enforce full `language-configuration.json` (`notIn`, `decreaseIndentPattern`, `removeText`, `Outdent`, `folding.markers`, `colorizedBracketPairs`, `autoCloseBefore`, `wordPattern`, fixed JSDoc/Rustdoc rule) and wire extension language configs into `EditorView::set_language`.
- [ ] **M4.4 — Find/Replace, Folding, Word Wrap, Minimap, Sticky Scroll, LSP Widgets & Editable Diff Editor** (`rustcode-editor/src/{find_replace,folding,view,completion,diff}/`)
  - Upgrade Find/Replace with `TextInputState`, Find in Selection (`Alt+L`), Preserve Case (`Alt+P`), Multiline Find/Replace, `\n`/`\t`/`\u`/`\U` replace escapes, history, `Alt+Enter`, match limits, and minimap/scrollbar markers.
  - Add LSP `textDocument/foldingRange`, Fold Levels 1–7, Fold Comments/Regions/Imports/Manual, and persistent fold state; upgrade Word Wrap with visual-row Up/Down/Home/End, `wrappingIndent`, display-width CJK/tab wrapping, cached `VisualLayout`, and horizontal wheel; upgrade Minimap with character rendering, git/find/selection markers, `MARK:` headers, and `side`/`autohide`; upgrade Sticky Scroll to LSP/AST outline; fix Brackets for Rust lifetimes `'a` + add horizontal/active guides.
  - Fix Inlay Hints line layout shifting (no code overlap), ViewZone CodeLens above lines, overload-cycling Signature Help, UTF-16-safe Autocomplete + `completionItem/resolve`/`additionalTextEdits`/`commitCharacters`/`quickSuggestions`, editable inline ViewZone Peek View (+ Peek Definition), and `TextInputState` Inline Rename with error display.
  - Replace read-only Myers Diff Editor with an **editable**, syntax-highlighted, linear-space Patience/Myers word-level Diff Editor supporting hidden unchanged regions, moved-code detection, next/prev hunk navigation, and inline hunk stage/revert.

**Phase 4 Exit Criteria:** Editing 100 MiB and multi-language files feels indistinguishable from Monaco with zero O(N) frame stalls, full multi-cursor/snippet/TextMate parity, and an interactive editable Diff Editor.

---

### Phase 5 — Workbench Chrome, Multi-Root Workspaces, Search, Settings & Keybindings
> **Goal:** Deliver 1:1 VS Code workbench layout flexibility, `.code-workspace` multi-root support, complete Search/QuickInput/Settings/Keybindings UX, and full `when`-clause/keybinding semantics.

- [ ] **M5.1 — Flexible Layout, Full Status Bar, Tabs, Breadcrumbs, Menus & Window Modes** (`rustcode-workbench/{layout,activitybar,titlebar,statusbar,editor_area,breadcrumbs,workbench_view}`, `rustcode-app/{desktop,native_menu}.rs`)
  - Honor `workbench.sideBar.location` (`left`/`right`), add `workbench.activityBar.location` (`default`/`top`/`bottom`/`hidden`), allow moving arbitrary views between Primary Sidebar, Secondary Sidebar (removing the Outline/Hierarchy hardcode), and Panel; add Panel Top position & Maximize Panel (`workbench.action.toggleMaximizedPanel`).
  - Build real Manage (`settings-gear`) and Accounts popup menus; implement missing Status Bar items & interactive pickers (`Ln X, Col Y` + selection count, Indentation `Spaces/Tab Size`, Encoding, EOL `LF/CRLF`, Language Mode, Notifications Bell, Git Sync ahead/behind) + hide/show context menu.
  - Add pinned tabs, multi-select tabs, wrap tabs, tab sizing modes, middle-click close, manual tab-bar scroll, double-click preview promotion, group locking, split-in-group, Compare with Saved/Clipboard, and full Reopen Closed Editor state (group + cursor + untitled).
  - Add clickable Breadcrumb sibling picker dropdowns (`Ctrl+Shift+.`), Centered Layout, full `zenMode.*` options (fullscreen, center, hide tabs/line numbers, silent notifications, double-`Esc`), floating/auxiliary editor windows, complete top-level menus with separators/submenus/accelerators/dynamic macOS refresh (plus Windows/Linux menu support & Windows 11 Snap Layouts).
- [ ] **M5.2 — Multi-Root `.code-workspace`, Explorer Parity, OS Trash & Filtered File Watching** (`rustcode-workbench/{workspace,explorer}`, `rustcode-platform/src/{fs,workspace_fs}.rs`)
  - Implement full `.code-workspace` JSON loading, saving, Add/Remove Folder to Workspace, multi-folder `load_folder_settings` wiring, and embedded workspace-file settings.
  - Wire `files.exclude` into Explorer and `files.watcherExclude` (+ debouncing & polling fallback) into `FileSystemWatcher`; add OS Trash / Recycle Bin (`files.enableTrash`); preserve symlinks and Unix permissions/mode on atomic save; fix RFC 8089 percent-encoding in `path_to_file_uri`.
  - Add Explorer tree filter (`Ctrl+F`), diagnostic decorations, `explorer.autoReveal`, `explorer.sortOrder`, symlink indicators, multi-selection, tree indent guides, inline row CRUD `TextInputState`, Explorer Outline pane, Local History in Timeline, and working contributed TreeView checkboxes & welcome views.
- [ ] **M5.3 — Search, QuickInput, Config/Settings UI, Keybindings Engine/UI, Context Menus & Notifications** (`rustcode-workbench/{search,quickinput,settings_ui,keybindings_ui,context_menu,notifications,welcome}`, `rustcode-platform/{configuration,keybindings}`, `rustcode-base/src/context_key.rs`)
  - **Search:** Merge `search.exclude`/`files.exclude`, enable multiline search, support Open Editors + dirty/untitled buffer search, add context lines, query history, per-match dismiss in Replace All, live interactive `.code-search` Search Editor, and LSP `workspace/symbol`.
  - **QuickInput:** Fix result-list scrolling, full dynamic prefix switching (`>`, `:`, `@`, `@:`, `#`, `?`, `edt `, `ext `, `term `, `task `, `debug `, `view `, `help `), match character highlighting, separators/groups, item buttons, multi-step indicators, `TextInputState` input, and fuzzy matching in `PromptOverlay`.
  - **Configuration & Settings UI:** Add `[language]` overrides, JSON schema validation & deprecation warnings, disk file watching/hot-reload, key-level object merging, Restricted Mode filtering in `inspect()`, Enterprise Policy/ADMX loading; render extension-contributed settings, User/Workspace/Folder scope tabs, `@modified`/`@ext:`/`@id:`/`@lang:` filters, Array/Object-table/Color editors, and "Open Settings (JSON)".
  - **Keybindings & Context Keys:** Implement `-command` unbinding, `args` dispatch, layout-independent scan-code dispatch (`[KeyA]`), N-key chords, `mac`/`win`/`linux` fields, source priority tiers, fail-closed `when` parsing, full `ContextKeyExpr` (`not in`, `<`/`<=`/`>`/`>=`, object-key `in`, cached regex, scoped child contexts, real non-hardcoded context keys — candidate for `/rust-anything`), and Record-Keys UI + `when` editor + `@source`/`@keybinding`/`@command` filters.
  - **Context Menus, Notifications & Welcome:** Wire all major VS Code menu locations (`scm/*`, `view/*`, `terminal/*`, `debug/*`, `testing/*`, `timeline/*`, `panel/*`, `statusBar/*`, etc.) with real nested submenus; build a persistent Notification Center drawer (history, Do Not Disturb, progress bars, expandable details, source attribution); add Welcome Walkthroughs, Clone Repo, Open Workspace, and startup toggle.

**Phase 5 Exit Criteria:** Multi-root `.code-workspace`, `-command` unbinding, `[lang]` settings, full Status Bar pickers, scrollable QuickInput, live `.code-search`, and persistent Notification Center all match VS Code workflows.

---

### Phase 6 — Spec-Compliant LSP 3.17, Full DAP/`js-debug`, Git/SCM & Merge Editor
> **Goal:** Eliminate all LSP/DAP protocol bugs, deliver built-in core language features & JS/TS debugging, complete the Git workflow, and make the 3-way Merge Editor fully interactive.

- [ ] **M6.1 — Spec-Compliant LSP 3.17, Core Language Features & Code Navigation Views** (`rustcode-protocols/src/lsp/`, `rustcode-workbench/{hierarchy,refactor_preview,problems}`)
  - Fix `LspClient` Server→Client request `id` collision and implement proper handlers/responses for `workspace/configuration`, `client/registerCapability`, `client/unregisterCapability`, `window/workDoneProgress/create`, `workspace/applyEdit`, `window/showMessageRequest`, and `workspace/*/refresh`.
  - Fix `LocationLink` serde deserialization and integer `CodeActionTriggerKind`; implement `textDocument/didSave`, true incremental `didChange`, `$/cancelRequest`, `$/progress`, `window/{show,log}Message`, `foldingRange`, `selectionRange`, `documentHighlight`, `linkedEditingRange`, `documentColor`, `rangeFormatting`, `onTypeFormatting`, pull diagnostics, `*/resolve`, `didChangeConfiguration`, `didChangeWatchedFiles`, `executeCommand`, file-operation notifications, and `notebookDocument/*`; route server `stderr` into Output channels.
  - Bundle or auto-manage open-source core language intelligence (TS/JS, HTML, CSS, JSON, Markdown, Emmet) alongside external LSP servers.
  - Upgrade Hierarchy (multi-level lazy expand + scroll + Peek Hierarchy), Refactor Preview (per-edit checkboxes + diff preview + scroll + `changeAnnotations`), and Problems panel (filter input box, keyboard nav, Tree/Table toggle, severity/active-file filters, Quick Fix, Copy Message).
- [ ] **M6.2 — Full DAP Protocol, Built-in `js-debug` & Complete Debug UI** (`rustcode-protocols/src/dap/`, `rustcode-workbench/src/debug/`, `rustcode-workbench/src/window.rs`)
  - Handle DAP reverse requests (`runInTerminal`, `startDebugging`); capture adapter `stderr` into Debug Console/Output; implement missing DAP requests (`terminate`, `setFunctionBreakpoints`, `setExceptionBreakpoints`, `setDataBreakpoints`, `setVariable`, `loadedSources`, `exceptionInfo`, `completions`, `restartFrame`, `disassemble`, `readMemory`/`writeMemory`) and events.
  - Wire `preLaunchTask`/`postDebugTask`, `compounds`, `inputs`, multi-root launch configs, and full `${...}` variable substitution; bundle or integrate open-source `js-debug` (replacing bare `"node"` launch) for real Node/TS/Browser/ExtensionHost debugging.
  - Add Watch expressions, conditional/hit-count/logpoint/function/exception/data/inline breakpoints with enable/disable toggles, lazy-expanding editable Variables tree, multi-thread/multi-session Call Stack, launch config dropdown, scrollable interactive Debug Console (history, autocomplete, expandable object inspection), hover evaluation, inline debug values, and Disassembly/Memory views.
- [ ] **M6.3 — Complete Git Workflow & Editable 3-Way Merge Editor** (`rustcode-protocols/src/git/`, `rustcode-workbench/{scm,merge_editor}/`)
  - Implement Git remote/network ops (`push`, `pull`, `fetch`, `sync`, `publish`, `clone`, remote management, `GIT_ASKPASS` credential prompt), `commit --amend`/`--signoff`/GPG/`--no-verify`/Undo Last Commit, `merge`/`rebase`/`cherry-pick`/`revert`/`reset`/`bisect`, partial hunk/line staging & unstaging, confirmed tracked & untracked discard, multi-repository SCM, submodules, worktrees, Commit Graph / Incoming-Outgoing view, multi-line commit input box, Tree view mode, and inline editor gutter diff peek.
  - Upgrade 3-Way Merge Editor with an **editable**, syntax-highlighted Result `EditorView` (`ConflictResolution::Manual`), Base pane toggle & Compare with Base, Current/Incoming combination checkboxes, handled counter, per-conflict reset, horizontal scrolling, resizable splitters, and fixed `synthesize_conflict_markers`.

**Phase 6 Exit Criteria:** `rust-analyzer`, `tsserver`, `pyright`, `gopls`, `js-debug`, `codelldb`, full Git push/pull/rebase/hunk workflows, and interactive 3-way conflict resolution work end-to-end in the desktop app.

---

### Phase 7 — Integrated Terminal, Tasks, Testing, Notebooks & Webviews
> **Goal:** Bring the remaining tool panels and specialized editors up to full VS Code parity.

- [ ] **M7.1 — Real PTY Integrated Terminal Parity** (`rustcode-terminal`, `rustcode-workbench/src/terminal_panel/`)
  - Implement automatic shell integration script injection (`bash`, `zsh`, `pwsh`, `fish`) and render UI command decorations (pass/fail gutter dots), terminal sticky scroll, command navigation (`Ctrl+Up/Down`), quick fixes, and terminal suggest.
  - Add mouse/keyboard text selection, clipboard copy/paste (`Ctrl+Shift+C`/`V` without sending SIGINT), Find in Terminal (`Ctrl+F`), URL/`file:line`/OSC 8 hyperlinks, full keyboard & TUI support (`Alt+key`, `F1–F12`, `Shift+Tab`, `Ctrl+Arrows`, DECCKM, X10/SGR mouse reporting for `vim`/`tmux`/`htop`), terminal profiles selector (PowerShell default on Windows), right-side Terminal Tabs sidebar (rename/icon/color), resizable splits, editor-area terminals, workbench-themed ANSI palette, configurable scrollback, extension `EnvironmentVariableCollection` injection, and persistent session reconnection.
- [ ] **M7.2 — Terminal-Backed Tasks, Rich Output & Full Testing/Coverage** (`rustcode-workbench/{tasks,output_panel,testing}/`, `rustcode-ext-host/src/tasks/`)
  - Execute `tasks.json` tasks inside real Integrated Terminal instances (TTY, interactive stdin, ANSI rendering, `presentation.{panel, reveal, clear, close}`), add `inputs` (`promptString`/`pickString`/`command`), `${command:...}`, auto-detected task providers (`npm`, `cargo`, `tsc`, `gulp`, `grunt`, `jake`), pure compound `dependsOn` tasks, fixed transitive `dependsOn` DAG ordering, `runOptions`, and expanded built-in problem matchers.
  - Upgrade Output Panel with ANSI color rendering, log/syntax highlighting, filter (`Ctrl+F`), word wrap, log-level selector, selection/copy, and clickable file links.
  - Upgrade Testing sidebar with working tree expand/collapse, per-test Run/Debug/Cancel, Continuous Run (watch mode), Test Results panel (consuming `RunOutputAppended`), inline Test Peek diff, tags/filter bar, Run at Cursor, and Code Coverage (`FileCoverage` + editor gutter coverage).
- [ ] **M7.3 — Real Notebooks, Hardened Webviews, Simple Browser & PDF Preview** (`rustcode-workbench/{notebook,webview}/`, `rustcode-workbench/src/window/notebooks.rs`)
  - Replace append-only notebook cell editor with embedded `EditorView` instances (full cursor/selection/undo/IME/LSP/snippets), render Markdown/LaTeX/Mermaid cells via Phase 3's rich Markdown engine, render rich MIME outputs (`text/html`, `image/png`, `image/svg+xml`, collapsible JSON, ANSI tracebacks) via Notebook Renderer API & real Jupyter kernel protocol/extensions (retiring the toy evaluator), preserve cell `attachments`, and add cell toolbar, drag-reorder, split/join, outline, diff, and cell debugging.
  - Fix `rustcode-webview://` `Content-Type` headers, inject `--vscode-*` CSS theme custom properties & `vscode-dark`/`vscode-light` body classes, enforce CSP & `retainContextWhenHidden` & `WebviewPanelSerializer` state persistence, queue `post_message` until page ready, resolve native child WebView Z-order occlusion of non-modal GPU overlays, and fix the `HeadlessWebviewBackend` UTF-8 slicing panic & inverted scroll.
  - Add built-in Simple Browser and PDF Preview views over the hardened Webview infrastructure.

**Phase 7 Exit Criteria:** `vim`/`tmux` work smoothly in the terminal with shell integration decorations, interactive TTY tasks and code coverage run cleanly, Jupyter notebooks display rendered Markdown and PNG/HTML plots, and complex Webview extensions render with VS Code theme CSS variables and zero overlay occlusion.

---

### Phase 8 — Marketplace, Profiles, Remote Development, CLI, Security, A11y & Packaging
> **Goal:** Complete the extension ecosystem, remote development targets, full `code` CLI, hardened security/secrets, accessibility/i18n, and cross-platform installers/updates.

- [ ] **M8.1 — Native Marketplace, Profiles Fixes & WAL SQLite Storage** (`rustcode-ext-host/src/marketplace/`, `rustcode-workbench/src/extensions_view/`, `rustcode-platform/src/{profiles,storage}.rs`)
  - Replace external `curl` binary with native Rust HTTP/TLS (`reqwest` honoring `http.proxy*`), fix the broken `ms-vscode.cpptools` curated entry, add marketplace pagination/infinite scroll, render the `RECOMMENDED` section, support all VS Code `@` filter/sort tags, add "Install Specific Version" rollback, workspace-scoped enable/disable, pack/dependency installation via UI (`install_with_pack`), scheduled `apply_updates`, Extension Bisect, live Extension Host CPU profiler, real extension PNG icons, and cryptographic VSIX publisher signature verification.
  - Fix `ProfileManager` (never wipe default keybindings on switch, apply extensions & `globalState`, load edited `<profile>/{settings,keybindings}.json`, include snippets/tasks/per-window profiles, match `.code-profile` wire schema); enable SQLite `WAL` + `busy_timeout` and full split-layout persistence.
- [ ] **M8.2 — Full Remote Development Parity** (`rustcode-remote`, `rustcode-workbench/src/remote/`, `rustcode-app/src/remote.rs`)
  - Implement **Remote - WSL** (`wsl+`) on Windows; add interactive SSH auth (password, 2FA/keyboard-interactive, passphrase, host-key prompt), cross-OS/cross-arch `rustcode-server` release downloads, Windows OpenSSH remote server install, `ControlMaster` reuse, and full SSH config `Match` support.
  - Add Dev Containers `dockerComposeFile`, Dev Container Features installation, `customizations.vscode.{extensions,settings}`, dotfiles, GPU/Podman flags, `portsAttributes`, and "Rebuild Container".
  - Secure `--listen` TCP with TLS + CSPRNG tokens (`getrandom`), replace raw-byte LSP URI rewriting with JSON-aware translation, make `RemoteWorkspaceFs` non-blocking, implement cross-platform listening-port auto-detection, and implement dual local-UI + remote-Workspace extension host split with remote extension installation.
- [ ] **M8.3 — Full CLI, Portable Mode, Security, Updater, Accessibility & I18n** (`rustcode-app/{cli,updater,crash_recovery,migration}.rs`, `rustcode-platform/{trust,os_ux,accessibility,i18n}`, `packaging/`)
  - Implement missing `code` CLI flags (`-d`/`--diff`, `-m`/`--merge`, `-a`/`--add`, `--remove`, `-w`/`--wait`, `-` stdin, lowercase `-v`, `--profile`, `--transient`, `--list/install/uninstall/update-extensions`, `--disable-extension`, `--verbose`/`--log`/`-s`, `--inspect-extensions`, `--locate-shell-integration-path`, `serve-web`).
  - Add real portable `data/` mode (`RUSTCODE_PORTABLE`), OS URL protocol handlers (`rustcode://`) across Windows/macOS/Linux installers, macOS `"Install 'rustcode' in PATH"`, symbolicated out-of-process crash dumps, and fix macOS `.app` self-update destruction, per-file/uncompressed binary deltas, `insiders` feed URL, Windows staging cleanup, Flatpak manifest, and `migration.rs` (`User/tasks.json` loading, `--from` extensions, multi-install picker).
  - Harden Workspace Trust (comprehensive schema-driven restricted settings, symlink-safe canonicalization, wire `untrustedFiles`/`is_resource_trusted`, atomic `trusted-folders.json`, non-destructive parent revoke) and Secret Storage (native macOS Keychain C API without `argv` exposure, Linux Secret Service / KWallet D-Bus without `RCSEC0` XOR fallback, hashed filenames).
  - Complete Accessibility (full ARIA roles/states/actions, per-line/per-char `TextRun` bounds, `TextInput` runs, Audio Cues / Accessibility Signals, Accessible View `Alt+F2`, Screen Reader mode) and I18n (full compatibility with VS Code Marketplace language packs via section-scoped keys, ICU formatting, and full chrome string localization).

**Phase 8 Exit Criteria:** Full cross-platform CLI/installer/updater/portable parity, working Remote-WSL/SSH/Dev-Container workflows, native OS secrets & trust enforcement, and real OS screen-reader + VS Code language-pack support.

---

### Phase 9 — v2.0 1:1 Parity Certification, Top-50 `.vsix` Matrix & Golden Suite
> **Goal:** Objective, automated, CI-enforced proof of 1:1 VS Code experience and original extension compatibility across Windows, Linux, and macOS.

- [ ] **M9.1 — Top-50 Unmodified Real `.vsix` Compatibility CI Matrix** (`tests/`, `.github/workflows/ci.yml`, `docs/extension-compat-matrix.md`)
  - Automated CI harness downloading/pinning **50 unmodified real `.vsix` extensions** across themes, SVG icon themes, languages, formatters, linters, debuggers, Git tools, Webviews, Notebooks, Testing, Tasks, and VFS providers, executed through the live desktop app + Node extension host on Windows, Linux, and macOS.
- [ ] **M9.2 — Live-Swapchain Goldens, Full Keymap/Color Parity & Performance Certification** (`tests/phase13-e2e/`, `crates/rustcode-app/benches/`, `.github/workflows/ci.yml`)
  - Commit reference golden screenshots per OS verified against live desktop swapchain output (`≤ 0.1%` pixel tolerance); assert 100% keymap & `when`-clause parity against VS Code's full default keybinding tables and color tokens; enforce real GPU presentation `< 8.33 ms` (120 FPS), cold-start `< 500 ms`, idle RSS `< 120 MB`, active RSS `< 350 MB`, 100 MiB buffer edit/scroll, and `< 80 MB` binary budgets on every push.

**Phase 9 Exit Criteria:** All 9 phases verified green across Windows, Linux, and macOS CI with zero regressions, ≥ 95% pass rate on the Top-50 unmodified `.vsix` suite, and RustCode v2.0 GA ready to tag.

---

## 6. Performance Budgets & Verification Commands

| Metric | Electron VS Code | RustCode v2.0 Budget | Benchmark / Gate |
|---|---|---|---|
| Cold start (to editable) | 2–5 s | **< 500 ms** p95 | `crates/rustcode-app/benches/perf_budgets.rs` |
| Idle RAM (empty window) | 300–400 MB | **< 120 MB** RSS | `perf_budgets.rs` / `memory_footprint.rs` |
| Active RAM (20 files) & soak | 600–1200 MB | **< 350 MB** RSS · **≤ max(32 MB, 15%)** | `perf_budgets.rs` / `soak.rs` |
| Keystroke latency | 5–20 ms | **< 3 ms** p95 | `crates/rustcode-editor/benches/editor_latency.rs` |
| Open 1 MB file | 100–300 ms | **< 50 ms** p95 | `perf_budgets.rs` |
| Workspace search (100K files) | 2–10 s | **< 1 s** p95 | `perf_budgets.rs` |
| Frame pacing / 100 MiB scroll | 60 FPS | **< 8.33 ms** p95 (120 FPS) | `crates/rustcode-editor/benches/large_file.rs` + live GPU driver |
| Release binary size | ~300 MB | **< 80 MB** | `scripts/package.{sh,ps1}` (`RUSTCODE_BINARY_BUDGET_MB`) |

```bash
# Workspace unit & integration tests (default headless & desktop)
cargo test -j 2 --workspace
cargo test -j 2 --workspace --features desktop

# Extension host suites & real unmodified .vsix gate
cargo test -j 2 -p rustcode-ext-host --test compat_suite
cargo test -j 2 -p rustcode-ext-host --test phase2_exthost_suite
cargo test -j 2 -p rustcode-ext-host --features desktop --test phase2_exthost_suite
cargo test -j 2 -p rustcode-ext-host --test real_vsix_gate
node ext-host-js/test.js
node tests/phase2-vsix-gate/runner.js --offline
node tests/phase2-vsix-gate/runner.js --live

# Strict lints (Windows + desktop + Linux cross-target)
cargo clippy -j 2 --workspace --all-targets -- -D warnings
cargo clippy -j 2 --workspace --all-targets --features desktop -- -D warnings
cargo clippy -j 2 --target x86_64-unknown-linux-gnu --workspace --all-targets -- -D warnings

# Standalone E2E harnesses
node tests/phase7-e2e/runner.js --tier all
node tests/phase8-e2e/runner.js --tier all
node tests/phase9-e2e/runner.js --tier all
node tests/phase10-ext-compat/runner.js --tier all
node tests/phase11-e2e/runner.js --tier all
node tests/phase12-e2e/runner.js --tier all
node tests/phase13-e2e/runner.js --tier all
```
