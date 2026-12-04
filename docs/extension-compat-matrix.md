# Extension Compatibility Matrix (v2.0 Tracker)

> **Honest, Code-Verified Compatibility Baseline** of the RustCode Extension Host (`crates/rustcode-ext-host` + `ext-host-js/`) against Microsoft VS Code's Extension API (`vscode.version = '1.95.0'` currently advertised; v2.0 targets modern core VS Code extension compatibility).
>
> Legacy v1.0 phase trackers (Phases 7–13) have been cleared and replaced by the **v2.0 Original Extension Compatibility Tracker** below, synchronized with [rustcode-implementation-plan.md](../rustcode-implementation-plan.md).
>
> **Status Legend:** `✅ Parity` = matches VS Code end-to-end in live desktop runs · `🟡 Partial` = core subset works, with verified gaps listed · `🔴 Broken / Unwired` = JS/Rust scaffolding exists, but unwired or broken in production desktop · `❌ Missing` = not yet implemented · `⛔ Out of Scope` = explicitly excluded from v2.0.

---

## 1. `vscode.*` API Namespaces & Core Types (`ext-host-js/vscode-api/`)

| Namespace / Module | Current Status | Present Surface | Verified Gaps & Production Wiring Issues | Target v2.0 Phase |
|---|---|---|---|---|
| **Core Types (`types.js`, `index.js`)** | 🟡 Partial | `vscode.version = '1.95.0'`, `Position`, `Range`, `Selection`, `Uri`, `Disposable`, `CancellationToken*`, `EventEmitter`, `Diagnostic*`, `CompletionItem*`, `Hover`, `MarkdownString`, `Location`, `TextEdit`, `WorkspaceEdit`, `CodeAction*`, `ThemeColor`, `ThemeIcon`, `SnippetString`, `TreeItem*`, `DataTransfer*`, `SignatureHelp*`, `SemanticTokens*`, `InlayHint*`, `CodeLens`, `DocumentLink`, `SymbolKind`, `CallHierarchy*`, `TypeHierarchy*`, `RelativePattern`, `FileSystemError`, `LogLevel`, `FileChangeType` | Missing `Uri.{joinPath, with, isUri}`, `WorkspaceEdit.{createFile, deleteFile, renameFile}`, `DocumentSymbol`, `SymbolInformation`, `CompletionList`, `DiagnosticTag`, `DiagnosticRelatedInformation`, `ProgressLocation`, `QuickPickItemKind`, `QuickInputButtons`, `Color*`, `FoldingRange*`, `SelectionRange`, `DocumentHighlight*`, `TabInput*`, `ExtensionMode`, `ExtensionKind`, `ColorThemeKind`, `FileDecoration`. Bug: `Location.uri`, `DocumentLink.target`, `CallHierarchyItem.uri`, `TypeHierarchyItem.uri` store strings instead of `Uri` objects. | Phase 2 (`M2.2`, `M2.3`) |
| **`vscode.commands`** (`commands.js`) | 🟡 Partial | `registerCommand`, `executeCommand`, `getCommands` | Missing `registerTextEditorCommand`; builtin Rust commands ignore arguments and return fabricated optimistic JSON; JS-registered commands dispatch fire-and-forget returning `{ dispatched: true }`; first-run `onCommand` queues activation without re-executing the command. | Phase 1 (`M1.3`), Phase 2 (`M2.1`–`M2.3`) |
| **`vscode.window`** (`window.js`) | 🔴 Broken / Partial | `show*Message`, `showQuickPick`, `showInputBox`, `activeTextEditor`, `visibleTextEditors`, `showTextDocument`, `createOutputChannel`, `createTerminal`, `createStatusBarItem`, `createWebviewPanel`, `registerWebviewViewProvider`, `registerCustomEditorProvider`, `registerTreeDataProvider`, `createTreeView`, 6 events | **`ExtHostWindowManager.await_responses` defaults to `false` in production** (messages/prompts immediately return `null`/`undefined`); `TextEditorProxy.{setDecorations, revealRange, show, hide}` & `TreeView.reveal` are no-ops; `insertSnippet` inserts raw `$1`; `createTerminal` spawns `pty: None`, ignores `Pseudoterminal`, and `shellIntegration.executeCommand` never runs a PTY command. Missing `withProgress`, `setStatusBarMessage`, `showOpenDialog`/`showSaveDialog`, `showWorkspaceFolderPick`, `createQuickPick`/`createInputBox`, `createTextEditorDecorationType`, `registerUriHandler`, `registerTerminalLinkProvider`/`ProfileProvider`, `registerFileDecorationProvider`, `registerWebviewPanelSerializer`, `tabGroups`, `activeColorTheme`, `state`, `terminals`/`activeTerminal`, notebook editor properties/events. | Phase 1 (`M1.1`), Phase 2 (`M2.2`, `M2.3`), Phase 7 (`M7.1`, `M7.3`) |
| **`vscode.workspace`** (`workspace.js`) | 🟡 Partial | `rootPath`, `workspaceFolders`, `name`, `isTrusted`, `textDocuments`, `fs`, `getWorkspaceFolder`, `asRelativePath`, `getConfiguration`, `openTextDocument`, `saveAll`, `applyEdit`, `findFiles`, `registerFileSystemProvider`, `registerTextDocumentContentProvider`, text & notebook doc events | **`ExtHostVfsManager` has 0 consumers in Workbench/App**; missing `createFileSystemWatcher`, `onWillSaveTextDocument`, `on{Will,Did}{Create,Delete,Rename}Files`, `workspaceFile`, `notebookDocuments`, `openNotebookDocument`, `updateWorkspaceFolders`, `save`/`saveAs`, `TextDocument.getWordRangeAtPosition`. `onDidChangeTextDocument` sends full text (no incremental ranges); `WorkspaceConfiguration.inspect` fails in live Node stdio (`callSync` returns `null`); `workspace.fs.{createDirectory, delete, rename, copy}` omit custom-scheme RPC routing. | Phase 2 (`M2.2`, `M2.3`), Phase 5 (`M5.2`) |
| **`vscode.languages`** (`languages.js`) | 🔴 Broken / Partial | `createDiagnosticCollection`, `register{CompletionItem, Hover, Definition, Reference, SignatureHelp, Implementation, TypeDefinition, Rename, DocumentSemanticTokens, InlayHints, CodeLens, DocumentLink, CallHierarchy, TypeHierarchy, DocumentFormattingEdit, CodeActions}Provider` | **Critical bug:** `rpc-bridge.js` invokes providers with a raw `uri` string instead of a `TextDocumentProxy` and omits `CancellationToken` (crashing real extensions); selector flattening drops `scheme`/`pattern`/`notebookType`. Missing `register{DocumentSymbol, WorkspaceSymbol, DocumentHighlight, DocumentRangeFormattingEdit, OnTypeFormattingEdit, FoldingRange, SelectionRange, LinkedEditingRange, Color, EvaluatableExpression, InlineValues, DocumentDropEdit, DocumentPasteEdit, Declaration}Provider`, `getDiagnostics`, `onDidChangeDiagnostics`, `getLanguages`, `setTextDocumentLanguage`, `match`, `setLanguageConfiguration`, `createLanguageStatusItem`, and full `DiagnosticCollection` methods. | Phase 1 (`M1.1`), Phase 2 (`M2.2`, `M2.3`), Phase 4 (`M4.4`), Phase 6 (`M6.1`) |
| **`vscode.notebooks`** (`notebooks.js`) | 🟡 Partial | `registerNotebookSerializer`, `createNotebookController`, `Notebook*` classes, misplaced editor/doc events | Window/workspace notebook events misplaced on `vscode.notebooks`; post-creation controller property mutations don't sync; binary MIME outputs destroyed to placeholder strings; missing `createRendererMessaging`, status bar item providers. | Phase 2 (`M2.3`), Phase 7 (`M7.3`) |
| **`vscode.scm`** (`scm.js`) | 🔴 Unwired | `createSourceControl`, `inputBox`, `SourceControl*` classes | **`ExtHostScmManager` has 0 consumers in Workbench/App** — extension SCM providers never appear in Source Control UI. Missing `actionButton`, `historyProvider`, `SourceControlResourceDecorations`. | Phase 2 (`M2.2`), Phase 6 (`M6.3`) |
| **`vscode.debug`** (`debug.js`) | 🔴 Unwired | `startDebugging`, `stopDebugging`, `addBreakpoints`, `removeBreakpoints`, provider registration, 5 events | **`ExtHostDebugManager` has 0 consumers in Workbench/App** (`startDebugging` only writes in-memory state, never launches DAP); `registerDebugAdapterTrackerFactory` registers no RPC proxy; `DebugAdapterInlineImplementation` has no message transport. Missing `activeStackItem`, `DebugSession.customRequest`, `DataBreakpoint`. | Phase 2 (`M2.2`), Phase 6 (`M6.2`) |
| **`vscode.tasks`** (`tasks.js`) | 🔴 Unwired | `registerTaskProvider`, `fetchTasks`, `executeTask`, `ProcessExecution`, `ShellExecution`, `CustomExecution`, 4 events | **`ExtHostTaskManager` has 0 consumers in Workbench/App**; `tasks.fetchTasks` returns provider metadata instead of calling `provideTasks()`; `tasks.executeTask` never spawns processes; `CustomExecution` ignores `handleInput`/`setDimensions`. | Phase 2 (`M2.2`), Phase 7 (`M7.2`) |
| **`vscode.tests`** (`tests.js`) | 🟡 Partial | `createTestController`, `TestItem*`, `TestRun*`, `TestingSidebarView` basic run/status | Post-`add()` `TestItem` field mutations never sync over RPC; `TestingSidebarView` discards `RunOutputAppended` text and cannot collapse/expand trees; missing coverage APIs (`TestRun.addCoverage`, `FileCoverage`, `StatementCoverage`, `BranchCoverage`, `DeclarationCoverage`). | Phase 2 (`M2.3`), Phase 7 (`M7.2`) |
| **`vscode.authentication`** (`authentication.js`) | 🔴 Unwired | `getSession`, `getAccounts`, `registerAuthenticationProvider`, `onDidChangeSessions` | **`ExtHostAuthManager` has 0 consumers in Workbench/App**; `getSession` ignores `options` (`createIfNone`, `forceNewSession`, `silent`, `account`) and never calls provider `getSessions`/`createSession`; `onDidChangeSessions` never pushes notifications. | Phase 2 (`M2.2`, `M2.3`) |
| **`vscode.env` & `ExtensionContext`** (`env.js`) | 🟡 Partial | `appName` (`'RustCode'`), `uriScheme` (`'rustcode'`), `clipboard`, `openExternal`, `remoteName`, `secrets` (OS keyring/DPAPI) | **`globalState`, `workspaceState`, and `environmentVariableCollection` are ephemeral in-memory JS `Map`s** (never persisted / never applied to terminals); `storageUri`/`globalStorageUri`/`logUri` point inside `extPath`; `machineId`/`sessionId` are PID-derived ephemeral strings. Missing `asExternalUri`, `logLevel`, `onDidChangeLogLevel`, `onDidChangeShell`. | Phase 2 (`M2.2`, `M2.3`), Phase 7 (`M7.1`), Phase 8 (`M8.3`) |
| **`vscode.l10n`** (`l10n.js`) | 🔴 Unwired | `t(...)`, `bundle`, `uri` | Reads `process.env.RUSTCODE_L10N_BUNDLE`, which **Rust never sets** (`bundle`/`uri` always `undefined` in production); `uri` is a plain object, not a `Uri` instance. | Phase 2 (`M2.1`), Phase 8 (`M8.3`) |
| **`vscode.extensions`** (`env.js`) | 🟡 Partial | `all`, `getExtension`, `onDidChange`, `Extension.activate()` | CommonJS `require()` only (no ESM `import()`); `deactivate()` never called; `extensionKind` hardcoded `1`; `ExtensionKind` enum not exported. | Phase 2 (`M2.1`, `M2.3`) |
| **`vscode.comments`** | ❌ Missing | — | Completely missing (`createCommentController`, `CommentThread`, `CommentReply`). | Phase 2 (`M2.3`) |
| **`vscode.lm`, `vscode.chat`, `vscode.speech`, `vscode.interactive`** | ⛔ Out of Scope | — | Explicitly out of scope for RustCode v2.0. | Out of Scope |

---

## 2. Extension Host Runtime & `node-compat/`

| Runtime Capability | Current Status | Verified Reality in Code | Target v2.0 Phase |
|---|---|---|---|
| **Node.js Subprocess Transport** | 🟡 Partial | Live framed stdio (`Content-Length` JSON/MsgPack & newline-JSON), `require('vscode')` hook via `Module._resolveFilename`. Shared across all windows (not per-window). | Phase 2 (`M2.1`) |
| **Activation Events** | 🔴 Partial | **Only 3 events work**: `*`, `onLanguage:<id>`, `onCommand:<cmd>` (and first-run `onCommand` fails to re-execute). **No VS Code 1.74+ implicit activation**, no `onStartupFinished`, `workspaceContains`, `onView`, `onUri`, `onWebviewPanel`, `onFileSystem`, `onCustomEditor`, `onDebug*`, `onTaskType`, `onNotebook`. | Phase 2 (`M2.1`) |
| **Module Format & Lifecycle** | 🟡 Partial | CJS `main` only; no ESM (`"type": "module"` / `.mjs`), no `deactivate()`, `inspect_node_runtime` unused at spawn, watchdog warns instead of auto-restarting hung hosts. | Phase 2 (`M2.1`) |
| **Native Node Passthrough vs. `node-compat/`** | 🟡 Note | The 9 `ext-host-js/node-compat/*.js` modules are **test-only** and not hooked in production Node.js; real Node built-ins (`fs`, `path`, `child_process`, `crypto`, `net`, etc.) run natively. Unpinned system Node (`>= 18`) may mismatch native `.node` addons compiled for Electron V8 ABI. | Phase 2 (`M2.1`) |
| **Dual Local UI + Remote Workspace Host** | ❌ Missing | Single opt-in `remote.extensionHostLocation` (`"local"` or `"remote"`); sends local extension paths to remote host. | Phase 8 (`M8.2`) |
| **Web Extensions (`browser` / Worker) & Proposed APIs** | ❌ / ⛔ | No Web Extension Worker host; `enabledApiProposals` not supported. | Post-v2.0 / Out of Scope |

---

## 3. Manifest Contribution Points (`crates/rustcode-ext-host/src/manifest/mod.rs`)

### Currently Parsed (21 Fields) — Honest Wiring Status

| Contribution Field | Current Status | Verified Runtime Behavior | Target v2.0 Phase |
|---|---|---|---|
| `commands` | 🟡 Partial | Activation stubs (first-run doesn't re-run) & menu titles; hot-install registers fake metadata handlers; omits `icon`/`enablement`/`shortTitle`. | Phase 2 (`M2.1`, `M2.4`) |
| `languages` | 🟡 Partial | Only `configuration` loaded; `extensions` & `aliases` never wired to language detection; omits `filenames`/`filenamePatterns`/`firstLine`. | Phase 2 (`M2.4`), Phase 4 (`M4.3`) |
| `grammars` | 🔴 Parsed Only | **Not wired in production** (`load_textmate_contribution` / `register_textmate` have 0 production callers; `window.rs` passes a no-op closure). | Phase 2 (`M2.4`), Phase 4 (`M4.3`) |
| `themes` | 🟡 Partial | Wired, but lacks `include` inheritance, `semanticTokenColors`, and `fontStyle`; hot-install overwrites active theme. | Phase 2 (`M2.4`), Phase 3 (`M3.2`) |
| `keybindings` | 🔴 Parsed Only | **0 runtime consumers**; omits `mac`/`win`/`linux`/`args`. | Phase 2 (`M2.4`), Phase 5 (`M5.3`) |
| `configuration` | 🔴 Barely Wired | Extracts `"restricted": true` for trust only; defaults/types/descriptions/schemas never registered in `ConfigurationService` or Settings UI. | Phase 2 (`M2.4`), Phase 5 (`M5.3`) |
| `views`, `viewsContainers`, `viewsWelcome` | 🟡 Partial | Wired to sidebar; TreeView checkboxes never toggle on click, `viewsWelcome` never rendered in Explorer, desktop TreeView fetch blocked by Tokio runtime bug. | Phase 1 (`M1.1`), Phase 5 (`M5.2`) |
| `debuggers` | 🔴 Parsed Only | **0 runtime consumers** in Workbench or App. | Phase 2 (`M2.4`), Phase 6 (`M6.2`) |
| `taskDefinitions` | 🔴 Parsed Only | **0 runtime consumers** in Workbench or App. | Phase 2 (`M2.4`), Phase 7 (`M7.2`) |
| `authentication` | 🔴 Parsed Only | **0 runtime consumers** in Workbench or App. | Phase 2 (`M2.4`) |
| `customEditors` | 🟡 Partial | Wired for `filenamePattern`; omits `scheme` selector & `WebviewPanelSerializer`. | Phase 2 (`M2.3`, `M2.4`), Phase 7 (`M7.3`) |
| `snippets` | 🔴 Unwired | Loaded at startup, but `SnippetRegistry` / `EditorView::insert_snippet` are never wired into live autocomplete/editing. | Phase 4 (`M4.3`) |
| `menus`, `submenus` | 🟡 Partial | Only 3 right-click locations wired (`editor/context`, `explorer/context`, `editor/title/context`); submenus emit dead `"submenu:<id>"` commands. | Phase 5 (`M5.3`) |
| `jsonValidation` | 🔴 Dead-End | Registered in `JsonValidationRegistry`, but `schemas_for_filename` has **0 callers**. | Phase 2 (`M2.4`) |
| `problemMatchers` | 🟡 Partial | Wired to `TaskRunner`; tasks run in Output Panel rather than Terminal. | Phase 7 (`M7.2`) |
| `iconThemes` | 🔴 Locked to Seti | Parsed, but `FileIcons` ignores every theme except bundled `vs-seti` and cannot render SVG/PNG icons or folder icons. | Phase 3 (`M3.3`) |
| `productIconThemes` | 🔴 Unwired | Parsed, but `codicons.rs` never queries `active_product_icon_theme()` and custom icon fonts aren't loaded. | Phase 3 (`M3.3`) |
| `localizations` | 🟡 Partial | Wired, but uses custom flat-map keys incompatible with real VS Code Marketplace language packs. | Phase 8 (`M8.3`) |

### Unparsed Core VS Code Contribution Points (Tracked in Phase 2 `M2.4`)
- `configurationDefaults`, `colors`, `breakpoints`, `notebooks`, `notebookRenderer`, `notebookPreload`, `semanticTokenTypes`, `semanticTokenModifiers`, `semanticTokenScopes`, `typescriptServerPlugins`, `markdown.markdownItPlugins`, `markdown.previewStyles`, `markdown.previewScripts`, `terminal` (profiles), `walkthroughs`, `resourceLabelFormatters`, `html.customData`, `css.customData`, `problemPatterns`, `badges`, `extensionKind`, `l10n`. *(AI/MCP contribution points `chatParticipants`, `languageModelTools`, `mcpServerDefinitionProviders` are Out of Scope for v2.0.)*

---

## 4. Real Unmodified `.vsix` Compatibility Tracker (v2.0 Target Suite)

> **v2.0 Rule:** Earlier v1.0 tables marked synthetic fixtures in `tests/phase10-ext-compat/` as `✅ Verified`. In v2.0, an extension only earns `✅ Verified` when its **unmodified real `.vsix` package** installs, activates, and executes its primary user workflow end-to-end inside the live desktop binary (`rustcode --features desktop`).

| Benchmark Extension | Category | Current Live Unmodified `.vsix` Status | Primary Blockers to Clear | Target Phase |
|---|---|---|---|---|
| **One Dark Pro** | Theme + TextMate | 🟡 Partial | `include` / `fontStyle` / `semanticTokenColors` / `contributes.grammars` unwired | Phase 2–3 |
| **Tokyo Night** | Theme | 🟡 Partial | Theme `fontStyle` & full token coverage | Phase 3 |
| **Material Icon Theme** | SVG Icon Theme | 🔴 Broken | `FileIcons` locked to `vs-seti` font only; zero SVG/PNG or folder icon support | Phase 3 (`M3.3`) |
| **Prettier** (`esbenp.prettier-vscode`) | Formatter | 🔴 Broken | Tokio runtime bug on desktop, raw URI passed to provider, `onStartupFinished`/implicit activation, `onWillSaveTextDocument`, `withProgress` | Phase 1–2 |
| **ESLint** (`dbaeumer.vscode-eslint`) | Linter + Code Actions | 🔴 Broken | Implicit activation, `workspace.createFileSystemWatcher`, `window.withProgress`, `vscode-languageclient` (`workspace/configuration`, dynamic registration), `quickFix` no-op | Phase 1–2, Phase 6 |
| **rust-analyzer** (`rust-lang.rust-analyzer`) | Language Server | 🔴 Broken | Tokio UI-thread runtime bug, LSP Server→Client request `id` collision, `LocationLink` double-alias serde bug, `withProgress`, `createFileSystemWatcher`, overlapping Inlay Hints | Phase 1–2, Phase 4, Phase 6 |
| **Python / BasedPyright** | Language + Testing | 🔴 Broken | Implicit activation, `vscode-languageclient`, `TestItem` sync, debug adapter wiring (`ExtHostDebugManager`) | Phase 2, Phase 6–7 |
| **GitLens** (`eamodio.gitlens`) | SCM + Webviews + Views | 🔴 Broken | `ExtHostScmManager` unwired, `createTextEditorDecorationType` missing, `withProgress`, `createFileSystemWatcher`, Webview `--vscode-*` CSS vars & `Content-Type` | Phase 2, Phase 7 |
| **Error Lens** (`usernamehw.errorlens`) | Diagnostics + Decorations | 🔴 Broken | `window.createTextEditorDecorationType` missing, `TextEditor.setDecorations` is a no-op, `languages.getDiagnostics` / `onDidChangeDiagnostics` missing | Phase 2 (`M2.3`), Phase 4 (`M4.2`) |
| **Todo Tree** (`gruntfuggly.todo-tree`) | TreeView + Search | 🔴 Broken | Implicit activation, `createFileSystemWatcher`, desktop TreeView Tokio runtime bug, `createQuickPick` | Phase 1–2 |
| **Tailwind CSS IntelliSense** | Language + Color | 🔴 Broken | `languages.registerColorProvider`, `createFileSystemWatcher`, `vscode-languageclient`, completion resolve | Phase 2, Phase 4, Phase 6 |
| **YAML** (`redhat.vscode-yaml`) | Schema + LSP | 🔴 Broken | `jsonValidation` dead-end, `vscode-languageclient`, `workspace/configuration` | Phase 2, Phase 6 |
| **Even Better TOML** | Grammar + LSP | 🔴 Broken | `contributes.grammars` unwired, `vscode-languageclient`, `language-configuration.json` wiring | Phase 2, Phase 4, Phase 6 |
| **Markdown All in One** | Commands + Snippets | 🔴 Broken | `contributes.keybindings` unwired, `registerTextEditorCommand` missing, `SnippetRegistry` unwired, Markdown preview | Phase 2–4 |
| **Top-50 Real `.vsix` CI Matrix** | Full Ecosystem Gate | `[ ]` Planned | Automated live desktop + Node ext-host CI verification across Windows, Linux, and macOS | Phase 9 (`M9.1`) |
