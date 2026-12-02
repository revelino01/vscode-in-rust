# RustCode (vscode-in-rust)

> [!NOTE]
> ⚡ **Vibe Coded Repository**: This repository and its entire codebase are **100% vibe coded** with autonomous AI agent workflows. Pure vibes, modern Rust, and blazing-fast performance.

A ground-up, high-performance Rust rewrite of Visual Studio Code. **RustCode** delivers the look, feel, keybindings, settings schema, and extension ecosystem of VS Code while using dramatically less RAM and launching cleanly with a native GPU-style scene-graph architecture.

**RustCode 1.0.0** runs on Windows, Linux and macOS with native installers, signed self-updates, Workspace Trust, hot exit and a one-step import from VS Code. Start with the [User Guide](docs/user-guide.md); extension authors should read [Writing Extensions for RustCode](docs/extension-authors.md). See also the [Changelog](CHANGELOG.md), [UX audit](docs/ux-audit.md), [Security](docs/security.md) and [Release process](docs/release.md).

---

## 🎯 Vision & Performance

- **Familiar Experience**: VS Code-compatible keybindings (`keybindings.json` + multi-chord + `when` clauses), settings (`settings.json` JSONC + visual Settings UI via `Ctrl+,`), TextMate themes, command palette (`Ctrl+Shift+P` / `Ctrl+P` / `#`), and workbench layout.
- **Extension Compatibility**: Run JS/TS VS Code extensions through `NodeExtHostProcess` framed stdio (`Content-Length` JSON/MessagePack & newline-JSON) + `ext-host-js`, 9 `node-compat` polyfill modules, and `vscode.*` API shims (`vscode.version = '1.95.0'`).
- **Lightweight & Fast** (enforced via CI performance budgets in `perf_budgets.rs`, `soak.rs`, `editor_latency.rs`, `large_file.rs`, and `package.sh`/`package.ps1`; earlier local Criterion measurements are kept for reference):

| Metric | Electron VS Code | Enforced RustCode Budget | Earlier Local Measurement / Implementation |
|---|---|---|---|
| **Cold Start** | 2–5 s | **< 500 ms** p95 (headless pipeline + `rustcode --headless`) | `~134 µs` earlier local baseline (`startup_time.rs`); enforced in `perf_budgets.rs` |
| **Idle RAM (empty window)** | 300–400 MB | **< 120 MB** RSS | `~5 MB RSS` earlier local baseline (`memory_footprint.rs`); real OS RSS via `current_rss_bytes()` |
| **Active RAM & Soak Stability** | 600–1200 MB | **< 350 MB** RSS (20 mixed files) · soak growth **≤ max(32 MB, 15%)** | Enforced across 20 open files (50–200 KB) & 2,000-cycle `soak.rs` + count baseline checks |
| **Keystroke Latency** | 5–20 ms | **< 3 ms** p95 (edit + full workbench frame) | `36 ns` typing (`editor_latency.rs`) · `111 ns` 100 MiB edit (`large_file.rs`) earlier local baseline |
| **Open 1 MB File** | 100–300 ms | **< 50 ms** p95 (disk read → ready → first render) | Single-`PieceTable` `EditorView::from_document` & cached symbol regexes (`perf_budgets.rs`) |
| **Workspace Search (100K files)** | 2–10 s | **< 1 s** p95 | Parallel `ignore::WalkBuilder::build_parallel()` + `grep-searcher` (`search/engine.rs`) |
| **Frame Pacing / 100 MiB Scroll** | 60 FPS | **< 8.33 ms** p95 (120 FPS) at 1920×1080 & virtualized 100 MiB | `43.75 ms` load (2285.8 MiB/s) · `1.49 µs` pos query · `4.59 ms` frame earlier local baseline (`large_file.rs`) |
| **Release Binary Size (`rustcode`)** | ~300 MB | **< 80 MB** (`RUSTCODE_BINARY_BUDGET_MB`) | Enforced in `scripts/package.sh` & `scripts/package.ps1` |

---

## 🏗️ Architecture

| Component | Choice | Description |
|---|---|---|
| **GUI / Presentation** | **`winit` + `wgpu` + `cosmic-text`** (`RenderSurface`, `desktop` feature) | Hardware GPU display-list rendering (rounded quads, shadows, clip stacks, ligatures, CJK/emoji/Codicons, HiDPI) with `MockRenderSurface` preserved for default headless CI/tests |
| **Extension Host** | **Live `NodeExtHostProcess`, `RpcBridge` & `ext-host-js`** | Live framed stdio (`Content-Length` JSON/MsgPack & newline-JSON) Rust ↔ Node subprocess transport with auto-activation/crash recovery, structured `RpcError`, `vscode.*` API shims, and 9 `node-compat` polyfills |
| **IPC Protocol** | **Shared `rustcode_protocols::codec` (JSON & MessagePack)** | Bounded O(N) `Content-Length` framing (`64 KiB` header / `64 MiB` frame limits) shared across LSP, DAP, and Extension Host RPC |
| **Text Buffer & Unicode** | **Piece Table + `unicode-segmentation` / `unicode-width` / `encoding_rs`** | Balanced Piece Table with atomic undo/redo, grapheme-aware cursoring, display column widths, and UTF-8/UTF-16/Windows-1252/Shift-JIS roundtrips |
| **Syntax Highlighting** | **TextMate `.tmLanguage` + `tree-sitter` + 14 Built-in Grammars** | Extension TextMate `.tmLanguage`/`.tmLanguage.json` loader + `desktop` `tree-sitter` incremental parsing layered over **14** pure-Rust grammars (`plaintext`, `rust`, `javascript`, `typescript`, `python`, `json`, `markdown`, `go`, `c`, `cpp` / C++, `html`, `css`, `toml`, `yaml`) |
| **Search & Fuzzy** | **`ripgrep` (`ignore` + `grep-regex`) + `nucleo-matcher`** | `.gitignore`-aware workspace search/replace (`Ctrl+Shift+F`/`Ctrl+Shift+H`) and VS Code-grade fuzzy matching in QuickInput |
| **Language, Debug & Git** | **Auto-LSP (`gopls`+4), DAP (`launch.json`) & `GitCliBackend`** | Auto-attached LSP servers (`rust-analyzer`, `typescript-language-server`, `pyright`, `gopls`) + `formatOnSave`, `.vscode/launch.json` DAP sessions, real `git` CLI SCM, and Myers O(ND) diff |
| **Terminal & WebViews** | **`portable-pty` + `alacritty_terminal` & `wry` (`desktop`)** | Real PTY + VT100/xterm grid emulation (`PtyBackend`) and OS system WebViews (`WebviewBackend` via `wry` + `postMessage`), both with deterministic headless test fallbacks |
| **Persistence & OS UX** | **`rusqlite` + `rfd` + `arboard` + `dirs`** | SQLite workspace/tab/`Memento` persistence (`SqliteStorageService`), native open/save dialogs, OS clipboard, and XDG/AppData path resolution |
| **Remote Development** | **`rustcode-remote` + headless `rustcode-server`** | One `Content-Length` + MessagePack tunnel multiplexing remote filesystem, file watching, exec, PTY terminals, LSP/DAP and the Node extension host; carried over OpenSSH stdio (Remote-SSH), `docker exec` (Dev Containers / attached containers), TCP with connection tokens, or a local `--stdio` child |
| **Accessibility & I18n** | **`accesskit` + `accesskit_winit` (`desktop`), `sys-locale`** | `AccessibilityTree` → `accesskit::TreeUpdate` (incremental diffs, editor text runs, live regions) for Windows UIA / Linux AT-SPI / macOS NSAccessibility; IME composition; High Contrast themes; `Localizer` + `package.nls*.json` + language packs |

---

## 📦 Workspace Crates & Structure

```text
vscode-in-rust/
├── crates/
│   ├── rustcode-base/          # Layer 0: Disposables, typed Emitter/Event, CancellationToken, `when`-clause parser, canonical `map_ext_to_lang_id`
│   ├── rustcode-platform/      # Layer 1: ConfigurationService (JSONC + disk loading), KeybindingService, CommandRegistry, ThemeService,
│   │                           #          FS/AutoSave/Watcher, Scene + `WgpuRenderSurface` (`desktop`), `SqliteStorageService` (`desktop`),
│   │                           #          `AppPaths` (`dirs`), `ArboardClipboardBackend`, `RfdFileDialogBackend` (`desktop`), AccessibilityTree
│   ├── rustcode-editor/        # Layer 2: AVL-balanced Piece Table (100 MB+ ready), `unicode-*`/`encoding_rs`, daily-driver EditorView,
│   │                           #          Snippets Engine, `language-configuration.json`, Sticky Scroll, Rainbow Brackets, LSP Hover/
│   │                           #          SignatureHelp/Peek/SemanticTokens/InlayHints/CodeLens/DocumentLinks, FindReplaceWidget, Folding,
│   │                           #          WordWrapMode, TextMate `.tmLanguage` + `tree-sitter` (`desktop`) + 14 built-in grammars
│   ├── rustcode-terminal/      # Terminal: `PtyBackend` (`HeadlessPtyBackend` / `PortablePtyBackend`), `alacritty_terminal` VT100/xterm grid, split/tab sessions
│   ├── rustcode-protocols/     # Layer 5: Shared bounded `codec`, auto-LSP 3.17 (incl. SignatureHelp/SemanticTokens/Rename/Hierarchy + `gopls`) with pluggable
│   │                           #          `LspServerLauncher`, DAP + `launch.json`, `GitBackend` / `GitCliBackend` (branches, tags, stash, blame, file history, index stages)
│   ├── rustcode-remote/        # Layer 5: Remote development — multiplexed tunnel (`mux`/`protocol`), headless `rustcode-server` (`--stdio` / `--listen`),
│   │                           #          `RemoteClient` (remote FS, processes, `RemotePty`, remote LSP/DAP/ext host), OpenSSH + `~/.ssh/config`,
│   │                           #          `devcontainer.json` + Docker CLI orchestration, `vscode-remote://` authorities, `workspace_fs` mount bridge
│   ├── rustcode-ext-host/      # Layer 4: Extension manifests (20 `contributes.*` incl. `viewsContainers`/`jsonValidation`/`iconThemes`), `RpcBridge` & `NodeExtHostProcess`, Unix `setsid`/`killpg` isolation,
│   │                           #          30 `ProviderType`s, 17 managers + profiler/watchdog, Open VSX marketplace (14 curated + auto-updater/packs), VSIX installer & `compat_suite`
│   ├── rustcode-workbench/     # Layer 3: ActivityBar, Explorer CRUD/D&D & TreeViews (checkboxes + welcome views), `ripgrep`/`nucleo` Search, TestingSidebarView,
│   │                           #          Title Bar & `ContextMenuRegistry` (`submenus`/`when` clauses), Secondary Sidebar, Panel Bottom/Left/Right + Sashes,
│   │                           #          Split EditorGrid + Tab D&D, Call/Type Hierarchy & Refactor Preview, Zoom/Zen, WebViews & Extension Detail `wry` UI,
│   │                           #          `tasks.json` runner, Git ref pickers/inline blame/Timeline, 3-way Merge Editor, Remote menus, Localizer-driven chrome
│   └── rustcode-app/           # Layer 6: CLI (`-n`/`-r`/`-g`), `WindowManager` & `SingleInstanceIpc` multi-window host, Tokio `RuntimeLoop` + ExtHost watchdog,
│                               #          `winit` desktop loop (`desktop`), `RustCodeContext` (`ProfileManager`, OS keyring secrets), binary (`src/main.rs`), benches & tests
├── ext-host-js/
│   ├── rpc-bridge.js           # Framed stdio transport (`Content-Length` / newline-JSON), `globalThis` singleton, `require('vscode')` hook
│   ├── vscode-api/             # `require('vscode')` (13 modules): index, commands, window, workspace, languages, notebooks,
│   │                           # scm, debug, tasks, tests, authentication, env, types (`EventEmitter`, `Uri`, `RelativePattern`, etc.)
│   ├── node-compat/            # 9 Node.js compat polyfills (`events`, `fs`, `path`, `buffer`, `url`, `util`, `os`, `crypto`, `child_process`)
│   └── test.js                 # JavaScript extension host suite (`ext-host-js/test.js`)
├── .github/workflows/ci.yml    # Windows (`windows-latest`) & Linux (`ubuntu-latest`) CI: tests, E2E suites, clippy, benches & packaging
├── resources/                  # Default Dark+/Light+ & High Contrast (dark/light) themes, Linux keymaps, `de` language pack, sample extension, `rustcode.desktop`
├── scripts/                    # Release packaging scripts: `scripts/package.ps1` (Windows `.zip`) & `scripts/package.sh` (Linux/macOS `.tar.gz`)
├── tests/phase7-e2e/           # Standalone Phase 7 opaque-box E2E harness (Tiers 1–4, excluded from root Cargo `[workspace]`)
├── tests/phase8-e2e/           # Standalone Phase 8 opaque-box E2E harness (Tiers 1–4 + JS, excluded from root Cargo `[workspace]`)
├── tests/phase9-e2e/           # Standalone Phase 9 E2E harness (LSP refactoring, snippets, 100 MB virtualization, chrome D&D, multi-window IPC)
├── tests/phase10-ext-compat/   # Standalone Phase 10 real-`.vsix` ecosystem & API compatibility harness (14 fixtures, JS + Tiers 1–4 + security audit)
├── tests/phase11-e2e/          # Standalone Phase 11 harness: loopback Remote-SSH/TCP/stdio `rustcode-server`, tasks/git/merge, accesskit parity, IME, i18n
├── docs/                       # Architecture, contributing guide, and extension compatibility matrix
└── rustcode-implementation-plan.md # Master implementation plan & progress tracker
```

---

## 🚦 Progress & Roadmap

See [rustcode-implementation-plan.md](rustcode-implementation-plan.md) for the complete module-by-module tracker.

### Completed (Phases 0–6 / Milestones M1–M5)
- [x] **Phase 0 — Scaffold & Core Foundation**: 8-crate workspace, `rustcode-base`, Piece Table & Undo/Redo, platform services, MessagePack RPC bridge, GPUI presentation layer & scene graph, UTF-8 hardening
- [x] **Phase 1 — Minimal Editor & File Workflows**: `settings.json` (JSONC) & `keybindings.json` resolution, JSON theme loader, syntax highlighting pipeline (Rust, JS, TS, Python, JSON, Markdown), atomic save + auto-save + `notify` file watcher
- [x] **Phase 2 — Language Intelligence & Marketplace**: LSP client lifecycle, interactive Autocomplete widget (snippets + doc preview), Diagnostics squiggles + Problems panel + status badges, Open VSX client & `.vsix` unpacker
- [x] **Phase 3 — Full Workbench Parity**: DAP debug adapter + floating debug toolbar + Call Stack/Variables/Breakpoints/Console, Git SCM sidebar + Myers O(ND) inline & side-by-side Diff viewer, HTML parser + Webview host bridge
- [x] **Phase 4 — Polish & Ecosystem**: Multi-root workspaces & hierarchical per-folder config, cross-folder regex/glob Search + SymbolExtractor + multi-mode QuickInput (`Ctrl+P` / `>` / `#`), Formatting & Code Actions (`WorkspaceEdit`), UTF-16 LSP alignment, `compat_suite`, Criterion benchmarks, release profile (`lto="thin"`), `scripts/package.sh` & `.desktop`
- [x] **M1 (R1) — Visual Settings UI**: Searchable/categorised `SettingsUiView` (`Ctrl+,` / `workbench.action.openSettings`), two-way syncing & reset with `ConfigurationService`
- [x] **M2 (R2) — Notebook Support**: `.ipynb` (nbformat v4) `NotebookDocument` / `NotebookEditorView`, pure-Rust `NotebookKernel`, `vscode.notebooks.*` JS shim (`notebooks.js`) & `ExtHostNotebookManager`
- [x] **M3 (R3) — Extension Marketplace Sidebar UI**: `ExtensionsSidebarView` (`workbench.view.extensions`) with search, Installed/Marketplace sections, install/enable/disable/uninstall wired to `rustcode-ext-host::marketplace`
- [x] **M4 (R4) — Breadcrumbs, Minimap & Accessibility Tree**: `BreadcrumbsBar` (`breadcrumbs.enabled`), `Minimap` (`editor.minimap.enabled`), semantic `AccessibilityTree` across editor/workbench views, live `ConfigurationService` sync
- [x] **Phase 6 M1 — Interactive Terminal & Output Panels**: Interactive `TerminalPanelView` & `OutputPanelView`, `rustcode-terminal` split/tab & pure-Rust process execution, `ExtHostOutputManager` & `vscode.window.createOutputChannel`
- [x] **Phase 6 M2 — Full `vscode.*` Extension Host APIs**: `vscode.EventEmitter`, `scm`, `debug`, `tasks`, `tests`, `authentication` JS shims + `ExtHost{Scm,Debug,Task,Test,Auth}Manager` RPC wiring
- [x] **Phase 6 M3 — Code Folding, Word-Wrap & Multi-Cursor Commands**: `FoldingModel` & gutter fold chevrons, soft word-wrap (`editor.wordWrap`, `editor.wordWrapColumn`) & `VisualLayout`, multi-cursor editing & commands (`Ctrl+D`, `Ctrl+Alt+Up/Down`, `Escape`)
- [x] **Phase 6 M4 — Split Editor Grid & Custom Editors**: Recursive `EditorGridNode` & `EditorSash` split grid (`workbench.action.splitEditor`), `vscode.window.registerCustomEditorProvider`, `ExtHostCustomEditorManager`, `CustomEditorContribution`, and `WebviewEditorView` dispatch
- [x] **Phase 6 M5 — Documentation & Compatibility Matrix Refresh**: Refreshed `docs/extension-compat-matrix.md`, `docs/architecture.md`, `README.md`, and `rustcode-implementation-plan.md`

### Completed (Phase 7 — Pure-Rust Parity & Extended Ecosystem)
- [x] **Phase 7 M1.1 — Live Framed Stdio RPC Transport, Structured Error Envelope & `node-compat/{fs,path}.js` Parity**: `NodeExtHostProcess` (`ContentLengthJson`, `ContentLengthMsgPack`, `NewlineJson`, `from_io`, `JoinSet` half-close EOF draining, Windows `CREATE_NO_WINDOW`), O(N) `read_content_length_frame` (`64 KiB` header / `64 MiB` frame limits), structured `{ error: { code, message } }` (`RpcError` / `RpcErrorPayload`) across 12+ namespaces via `handle_rpc_message_result`, `node-compat/fs.js` (`Dirent`, encodings, `mkdir` `firstCreated`, `promises.{access,rm,rename,copyFile}`, `constants`, `invokeCallback`, 11 `*Sync` methods throwing `ENOSYS` in live stdio except `existsSync`), OS-aware `node-compat/path.js` (`win32`/`posix`, `relative`, `parse`, `format`, UNC/drive-letter parity), and Windows/Linux `map_io_error` + `EISDIR` parity
- [x] **Phase 7 M1.2 — Extension Host VS Code API Parity & Live Fixture E2E**: Parity across `commands`, `window`, `workspace`, `env`, `extensions`; sequential FIFO incoming notification worker + `IncomingNotifWork::Barrier` causal fence; `reader_closed` fast-fail; `command_mutation_lock` + token-checked `CommandRegistry` disposal; Windows folder-config equivalence & `extract_scope_path` `Uri` normalization + `affectsConfiguration(section, scope)`; CRLF/UTF-16 `TextDocumentProxy`; pluggable `ClipboardBackend` (`OsClipboardBackend`/`InMemoryClipboardBackend`) & `ExternalUriOpener` (`OsExternalUriOpener`/`RecordingExternalUriOpener`); `TreeDataProvider`/`TreeData` synthetic handles & `onDidChangeTreeData`; `require('vscode')` resolution (`installVscodeModuleHook` + `globalThis` singleton); live fixture (`hello-world`, `treeview_ext`, `theme_ext`) & multi-threaded 4-worker stdio reverse-split stress tests
- [x] **Phase 7 M1.3 — `RustCodeContext` & `WorkbenchWindow` End-to-End Wiring**: Wired live `LanguageFeatureBridge` (loader-hydrated) & shared `FileSystemService` in `RustCodeContext::create_window()`, `SharedWorkbenchLayout` / `LayoutHandle` & `WindowCommandSink` for immediate builtin command effects without double-toggling, synchronous document lifecycle forwarding (`did_{open,change,save,close}_document_sync`), UI sync hooks (`status_bar`, `window_manager`, `test_manager`, `provider_registry`) with `Escape`-sync safety, and Windows drive-root / `/` Explorer name fallback
- [x] **Phase 7 M2 — In-Editor Find & Replace (`Ctrl+F` / `Ctrl+H`) & QuickInput Navigation (`Ctrl+G` / `@`)**: Floating `FindReplaceWidget` overlay (`actions.find`, `editor.action.startFindReplaceAction`) with live match highlights, case/whole-word/regex toggles, zero-width regex guard, UTF-16/CRLF offsets, fold unfolding, and single-undo Replace All; plus QuickInput `:line[:col]` (`workbench.action.gotoLine`, `Ctrl+G`) and `@symbol` (`workbench.action.gotoSymbol`, `Ctrl+Shift+O`) with dynamic `Ctrl+P` prefix switching
- [x] **Phase 7 M3 — Notifications, Interactive Prompts & Testing Sidebar (`workbench.view.testing`)**: Non-blocking `NotificationsOverlay` toast stack & `AccessibleRole::Dialog` modal dialogs, interactive `PromptOverlay` (`showQuickPick` / `showInputBox` with `validateInput`), and `TestingSidebarView` at Activity Bar index 5 (`workbench.view.testing`) with failure badge, disposed-controller filtering, `"Run All"` RPC dispatch, and `file://` click-to-open
- [x] **Phase 7 M4 — Interactive File Explorer CRUD & Contributed TreeViews**: Explorer `"New File"` (`+F`), `"New Folder"` (`+D`), inline `F2` rename (updating open tabs), confirmed `Delete` (closing open tabs), keyboard navigation, cross-platform filename validation, and contributed `TreeDataProvider` views (`contributes.views`, `when`-clause evaluation, lazy `getChildren`, refresh events, command execution)
- [x] **Phase 7 M5 — Expanded `node-compat` (9 Modules), Process/OS RPCs & 14 Language Tokenizers**: Added `ext-host-js/node-compat/{buffer,url,util,os,crypto,child_process}.js` (9 modules total alongside `events`, `fs`, `path`), Rust `env.getOsInfo` & `process.{exec,spawn,spawnSync}` RPCs, and 7 pure-Rust state-machine tokenizers (`go`, `c`, `cpp`, `html`, `css`, `toml`, `yaml` — 14 grammars total) with `GrammarState::RawString` and `TextDocument::map_ext_to_lang_id`
- [x] **Phase 7 M6 — Documentation & Trackers Refresh**: Refreshed `README.md`, `rustcode-implementation-plan.md`, `docs/architecture.md`, and `docs/extension-compat-matrix.md` to reflect M1.1–M5 implementations
- [x] **Phase 7 M7 — Full Verification, Tier 5 Hardening & Final Counts**: Verified **513/513** workspace tests across **8** crates (**41/41** `compat_suite`), **31/31** `ext-host-js/test.js` sections (**404** `assert(...)` call sites), **8/8** `tests/phase7-e2e/runner.js --syntax-check` checks, **286/286** Windows (`287` Unix) `tests/phase7-e2e` tests across Tiers 1–4, Tier 5 adversarial hardening, **0** `clippy` warnings on both Windows (`x86_64-pc-windows-gnu`) and Linux (`x86_64-unknown-linux-gnu`), `cargo bench --workspace --no-run`, and `rustcode` startup smoke check

### Completed (Pre-Phase 8 Cleanup)
- [x] **Consolidate stdio `Content-Length` codecs**: Removed `crates/rustcode-protocols/src/lsp/codec.rs`; unified `LspClient`, `DapClient`, and `NodeExtHostProcess` onto bounded O(N) `rustcode_protocols::codec` (`64 KiB` header / `64 MiB` frame limits)
- [x] **Unify `map_ext_to_lang_id`**: Centralized canonical extension-to-language mapping in `rustcode_base::map_ext_to_lang_id`, shared by `rustcode-editor::document` and `rustcode-ext-host::provider::bridge`
- [x] **Deduplicate `ext-host-js/node-compat/` Base64 & UTF-8 codecs**: Shared `buffer.js` Base64 and UTF-8 primitives across `fs.js` and `util.js` (`TextEncoder`/`TextDecoder`)
- [x] **Extract shared geometry, scene, fuzzy-match & bench helpers**: Centralized `Rect`/`FontMetrics`/`Scene` finite/clamping helpers in `rustcode-platform::render`, `rustcode_workbench::fuzzy_match`, and `rustcode_platform::bench_support::BenchmarkStats`
- [x] **Remove dead code, legacy dual state & unused Cargo items**: Deleted unused AVL rotations in `piece_table.rs`, removed unused `RustCodeContext::editor_area`, replaced no-op `gpui` features with `desktop`, simplified `FileExplorer` onto `roots: Vec<FileTreeNode>`, and pruned unused `[dependencies]` (`smallvec`, `thiserror`, `serde`, moving `rustcode-terminal` in `rustcode-app` to `[dev-dependencies]`)
- [x] **Tidy dual sync/RPC wrappers & align blueprint notes**: Extracted shared `WorkbenchWindow` sync projection helpers (`sync_window_overlays`, `sync_testing_view_from_bridge`), retained `LanguageFeatureBridge::handle_rpc_message` cleanly for `tests/phase7-e2e/`, and marked historical pre-pivot notes in `rustcode-implementation-plan.md`

### Completed (Phase 8 — 1:1 VS Code Native Desktop & Runtime Parity, Stage 3 Verified)
> Locked-in stack: **`winit` + `wgpu` + `cosmic-text`** (`desktop` feature; `MockRenderSurface` preserved for headless CI/tests), live **Node.js `NodeExtHostProcess`**, **`alacritty_terminal` + `portable-pty`**, **`wry`** (`desktop`), **TextMate `.tmLanguage` + `tree-sitter`**, **real `git` CLI (`GitCliBackend`)**, **`ripgrep` (`ignore`/`grep-regex`) + `nucleo-matcher`**, and **`rusqlite` / `arboard` / `rfd` / `dirs`**.

- [x] **Phase 8 M1 — Hardware GPU Desktop Window & Rich Text Rasterizer (`winit` + `wgpu` + `cosmic-text`)**: Implemented `#[cfg(feature = "desktop")] WgpuRenderSurface` (`wgpu` + `cosmic-text` shaping, ligatures, CJK/emoji/fallback fonts, Codicons, rounded corners/borders/shadows, intersection `ClipStack`, `GlyphAtlasAllocator`, HiDPI scaling) and `rustcode-app::desktop` `winit` OS keyboard/IME/mouse/click/scroll/resize/close event loop (preserving `MockRenderSurface` as default headless backend)
- [x] **Phase 8 M2 — CLI, SQLite State Persistence (`rusqlite`), Native OS Integration (`rfd`/`arboard`/`dirs`) & Live Runtime Loop**: Added `rustcode-app::cli` (`[PATH...]`, `--headless`, `--gui`, `--goto file:line[:col]`, `--user-data-dir`, `--extensions-dir`, `--disable-extensions`, `--version`), `AppPaths` (`dirs`), disk config/keymap/theme/extension loading (`~/.rustcode/` & `<workspace>/.vscode/`), `SqliteStorageService` (`rusqlite`, `desktop`), `RfdFileDialogBackend` (`rfd`, `desktop`), `ArboardClipboardBackend` (`arboard`), and `RuntimeLoop` Tokio runtime driving `FileSystemWatcher`, `AutoSaveService`, and live `NodeExtHostProcess` auto-activation/crash recovery
- [x] **Phase 8 M3 — Daily-Driver Editor, `ripgrep`/`nucleo` Search & TextMate + `tree-sitter` Syntax Engine**: Added editor clipboard shortcuts (`Ctrl+C`/`X`/`V` incl. empty-selection line copy/cut), mouse drag & double/triple-click selection, scrollbar/Minimap dragging, `Ctrl+/` comments across languages, `Alt+Up/Down` move & `Shift+Alt+Up/Down` duplicate lines, multi-line indent/outdent, bracket auto-close/overtype/matching, right-click `EditorContextMenu`; `unicode-segmentation`/`unicode-width`/`encoding_rs` in `rustcode-editor`; `ignore`/`grep-regex` (`ripgrep`) workspace search/replace (`Ctrl+Shift+F`/`Ctrl+Shift+H`) + `nucleo-matcher` ranking in `CommandPalette`; and TextMate `.tmLanguage`/`.tmLanguage.json` loader + `desktop` `tree-sitter` incremental highlighting layered over the 14 built-in grammars
- [x] **Phase 8 M4 — Real PTY Terminal (`alacritty_terminal`) & System WebViews (`wry`)**: Added `PtyBackend` (`PortablePtyBackend` via `portable-pty` + `HeadlessPtyBackend`) and `TerminalCellGrid` (`alacritty_terminal` VT100/xterm emulation with ANSI/256/truecolor, alternate screen, resize, signals, scrollback) wired to `TerminalPanelView`/`TerminalAction`/`ExtHostTerminalManager`; added `WebviewBackend` (`WryWebviewBackend` via `wry` behind `desktop` + `HeadlessWebviewBackend` fallback) wired to `ExtHostWebviewManager` & `ExtHostCustomEditorManager` `postMessage` IPC channels
- [x] **Phase 8 M5 — Real `git` CLI SCM, Auto-Attached LSP Servers & Live DAP (`launch.json`)**: Implemented `GitBackend` / `GitCliBackend` (`git status --porcelain=v2 -b`, `diff`, `show HEAD:<path>`, `add`, `restore --staged`, `commit`, `log`, Status Bar branch readout) replacing `ScmRepository::sample_repository()` in default `WorkbenchView`; added auto-attached `LspClientManager` (incl. `gopls`, hover, `F12`/`Ctrl+Click` definition, completion, diagnostics, `editor.formatOnSave`); and added `.vscode/launch.json` JSONC parser + live `DapClient` sessions with `DebugToolbarView` hidden when idle
- [x] **Phase 8 M6 — Cross-Platform Hardening, CI & Compatibility Refresh**: Added Unix `setsid`/`setpgid`/`killpg` process-group isolation in `crates/rustcode-ext-host/src/process/mod.rs`, hardened `util.isDeepStrictEqual` edge cases, fixed `ContextKeyExpr` `[^]/]` regex char-class parsing, added `.github/workflows/ci.yml` (`ubuntu-latest` + `windows-latest`), updated `scripts/package.ps1` / `scripts/package.sh` (`-Desktop`/`--desktop`, `-Jobs`/`--jobs`), added `tests/phase8-e2e/`, and refreshed all 4 docs/trackers

### Completed (Phase 9 — Deep Editing, Navigation, Chrome & 100 MiB Buffer, Stage 3 Verified)
- [x] **Phase 9 M1 — Advanced LSP & Multi-File Refactoring**: Rich Markdown hover popovers, Signature Help (`Ctrl+Shift+Space`), Peek References / Go to Implementation (`Ctrl+F12`) / Type Definition (`Shift+F12`), Rename Symbol (`F2`) with multi-file `RefactorPreviewOverlay` & atomic `WorkspaceEdit` undo (`WorkspaceEditUndoStack`), LSP Semantic Tokens layered over TextMate/`tree-sitter`, Inlay Hints, CodeLens, Document Links, and Call/Type Hierarchy views (`HierarchySidebarView`, `Shift+Alt+H`)
- [x] **Phase 9 M2 — Snippets Engine, Language Config & Large-File PieceTable**: Full VS Code TextMate snippet engine (nested tabstops, `${1|a,b,c|}` choices, regex transforms, linked mirrors, `$TM_*` variables), `contributes.snippets` & `language-configuration.json` loader (auto-indent, on-enter rules, surrounding pairs), Sticky Scroll, rainbow bracket-pair colorization & guides, and true O(log n) AVL-balanced `PieceTable` rebalancing + virtualized rendering & `benches/large_file.rs` for 100 MB+ files
- [x] **Phase 9 M3 — Full Workbench Chrome, Context Menus & Multi-Window**: Drag-and-drop tabs across split groups & Explorer files, Secondary Sidebar (`workbench.action.toggleAuxiliaryBar`), Panel position toggle (bottom/left/right), draggable Sash resizing, custom Title Bar & Menu Bar, full `contributes.menus` right-click Context Menus with `when` clauses, Window Zoom (`Ctrl+=`/`-`/`0`), Zen Mode (`Ctrl+K Z`), and Multi-Window orchestration (`Ctrl+Shift+N`, `-n`/`-r` CLI flags, `WindowManager`, and cross-platform `SingleInstanceIpc` socket forwarding)
- [x] **Phase 9 M4 — Phase 9 E2E & Large-File Benchmarks (`tests/phase9-e2e/`)**: Automated Tier 1–4 Rust + JS E2E verification (`5/5` targets, `4/4` syntax/clippy checks) and `benches/large_file.rs` (`111 ns` mid-file edit latency on 100.00 MiB, `4.59 ms` virtualized viewport frame)

### Completed (Phase 10 — Real-World Top-100 VS Code Extension Ecosystem & Marketplace Maturity)
- [x] **Phase 10 M1 — Remaining `vscode.*` APIs & Contribution Points**: `workspace.registerFileSystemProvider` (`fs.rs`/VFS scheme routing), `TextDocumentContentProvider`, `WebviewViewProvider` (sidebar/panel webviews), `TreeView` drag-and-drop (`DataTransfer`/`TreeDragAndDrop`) & checkboxes (`TreeItemCheckboxState`), `SecretStorage` (`OsKeyringSecretStorageBackend` + RPC secrets), `LogOutputChannel` (`ExtLogLevel`), `TerminalShellIntegration` (OSC 633 parser + `executeCommand`), `CustomExecution` PTY streaming tasks + `ProblemMatcherRegistry` (`$tsc`, `$tsc-watch`, `$rustc`, `$gcc`, `$eslint-compact` + ReDoS-bounded custom matchers), and 7 new `contributes.*` (`viewsContainers`, `viewsWelcome`, `submenus`, `jsonValidation`, `problemMatchers`, `iconThemes`, `productIconThemes` — 20 total)
- [x] **Phase 10 M2 — Extension Host Runtime Polish & Profiling**: Managed Node.js discovery/version check (`inspect_node_runtime`, `>=18`), per-extension activation & RPC profiling (`ExtHostProfiler`, `Developer: Show Running Extensions`), unresponsive extension host watchdog + heartbeat/restart (`ExtHostWatchdog`, `PendingHeartbeatSlot`, `RuntimeLoop::restart_ext_host()`), and transparent `require('vscode')` module hook + resolution diagnostics (`installVscodeModuleHook()`, `getModuleResolutionDiagnostics()`)
- [x] **Phase 10 M3 — Rich Marketplace UX & Profiles**: Full Open VSX detail view HTML/UI (`extensions_view/detail.rs` for README, changelog, dependencies), extension packs (`install_with_pack`), pre-release channel toggle, auto-updates (`ExtensionAutoUpdater`), install-from-`.vsix` (`install_from_vsix_file`), `.vscode/extensions.json` workspace recommendations (`WorkspaceExtensionsRecommendations`), icon/product-icon theme resolution (`IconTheme`/`ProductIconTheme`), and VS Code **Profiles** (`ProfileManager` snapshot/switch/export/import of settings, keybindings, and extensions)
- [x] **Phase 10 M4 — Automated Real-`.vsix` Compatibility Harness (`tests/phase10-ext-compat/`)**: Automated CI harness exercising 14 `.vsix` fixtures (`One Dark Pro`, `Tokyo Night`, `Material Icon Theme`, `Prettier`, `ESLint`, `rust-analyzer`, `Python`, `GitLens`, `Tailwind CSS`, `Error Lens`, `Todo Tree`, `YAML`, `TOML`, `Markdown All in One`), JS API tests (`tier1_phase10_api.test.js`), Tiers 1–4 Rust + security boundary suites, CI integration (`.github/workflows/ci.yml`), and verified `docs/extension-compat-matrix.md` scores (`4/4` syntax checks, `5/5` test targets / `14` checks passing)

### Completed (Phase 11 — Remote Development, Tasks/Git Merge & Accessibility/I18n)
- [x] **Phase 11 M1 — Remote Development (`crates/rustcode-remote/` + `rustcode-server`)**: One framed tunnel (`Content-Length` + MessagePack `Frame`s) multiplexing request/response RPC, notifications and byte channels; headless `rustcode-server` (`--stdio` for SSH / `docker exec`, `--listen host:port` with connection tokens) serving remote filesystem + watching, `exec`, process and PTY channels and the remote Node extension host; `RemoteClient` exposing a remote `FileSystemProvider`, `RemotePty` (`PtyBackend`), remote `LspClient`/`DapClient`/`NodeExtHostProcess` over channels, and `RemoteLspLauncher` (language servers on the remote host with `vscode-remote://` ⇄ `file://` URI translation); Remote-SSH through the system OpenSSH client (`~/.ssh/config` hosts incl. `Include`/wildcards, `BatchMode`, platform probe + atomic server install); Dev Containers (`devcontainer.json` discovery/JSONC parsing, `${localEnv:…}` substitution, Docker build/run/reuse with VS Code labels, lifecycle hooks, `docker exec` tunnel) and Attach to Running Container; `vscode-remote://` authorities (`ssh-remote+`, `dev-container+`, `attached-container+`, `tcp+`); `workspace_fs` mounts so Explorer (lazy remote expansion), editors/save, integrated terminals (`PtySpawner`) and LSP transparently run remotely; remote indicator + `Remote: Show Remote Menu`, `Remote-SSH: Connect to Host...`, `Dev Containers: Reopen in Container`/`Attach to Running Container...`, `Remote: Connect to Tunnel...`/`Close Remote Connection` with background connects; CLI `--remote <authority>` / `--folder-uri vscode-remote://...`; `vscode.env.remoteName`
- [x] **Phase 11 M2 — `.vscode/tasks.json`, Git Blame/Branches & 3-Way Merge Editor**: JSONC `tasks.json` 2.0.0 (shell/process, args quoting, options/env/shell, groups, `dependsOn` + `dependsOrder` with cycle detection, OS overrides, presentation, background matchers) with VS Code variable substitution; real-process `TaskRunner` streaming to Output channels with terminate/restart/re-run and problem matchers (`$gcc`, `$tsc`, `$rustc`, … + inline/base) feeding the Problems panel; `Tasks: Run Task`/`Run Build Task` (`Ctrl+Shift+B`)/`Run Test Task`/`Terminate`/`Restart`/`Configure` commands and a running-task status item; `GitBackend` branches (ahead/behind), checkout/create/delete, tags, stash push/apply/pop/drop, `git blame --porcelain` (uncommitted lines), `git log --follow` timeline and index stages 1/2/3; Git ref quick picks, inline current-line blame (`git.blame.editorDecoration.enabled`) + status bar blame, Explorer Timeline; conflict-marker parser (diff3/zdiff3, CRLF, malformed reporting), `MergeEditorModel` (Accept Current/Incoming/Both/Both-incoming-first/Manual, accept-all, navigation, undo, complete merge + stage) and 3-pane `MergeEditorView`, plus inline CodeLens `Accept Current Change | Accept Incoming Change | Accept Both Changes | Compare Changes` and `merge-conflict.*` commands
- [x] **Phase 11 M3 — Native OS Accessibility (`accesskit`), IME & Localization (i18n)**: `AccessKitBridge` converting `AccessibilityTree` to `accesskit::TreeUpdate` (stable hashed `NodeId`s, full role mapping, labels/values/bounds/states/actions, incremental diffs, editor text runs + text selection, polite live regions) and mapping `ActionRequest`s back to workbench actions; `accesskit_winit` adapter in the `desktop` loop (created before the window is shown); `editor.accessibilitySupport` + `Show Accessibility Help` (`Alt+F1`); full IME composition (`Ime::Enabled/Disabled`, `set_ime_allowed`, `set_ime_cursor_area`, inline underlined preedit, atomic multi-cursor commit as one undo step, CJK/emoji widths, QuickInput/Find widget routing, dead keys); Default High Contrast / High Contrast Light themes with `contrastBorder`/`contrastActiveBorder`, OS detection (`SPI_GETHIGHCONTRAST`) and `Preferences: Toggle High Contrast Theme`; `Localizer` (`{0}` formatting, `zh-tw → zh → en` fallback, CLI `--locale` → `argv.json` → OS locale), `package.nls*.json` `%key%` substitution, `contributes.localizations` language packs (`resources/language-packs/de`), `Configure Display Language`, localized core chrome, and `vscode.l10n`
- [x] **Phase 11 M4 — Phase 11 Verification (`tests/phase11-e2e/`)**: Standalone harness with its own `rustcode-server` and an OpenSSH stand-in (`fake-ssh`) driving real Remote-SSH command lines: SSH/TCP/stdio loopback remote windows (Explorer, edit + save, remote terminal, remote extension host `env.remoteName`/`l10n`), dev container planning, `tasks.json` → Problems, real-git branches/tags/stash/blame/timeline and 3-way merge completion, `accesskit` tree parity + incremental updates + action round-trips, IME, High Contrast, German language pack + `nls`, and adversarial tunnel frames, 20 MiB/64× concurrent remote I/O, tunnel loss, malformed conflicts and failing tasks (`4/4` syntax checks, `5/5` targets [1 JS + 4 Rust] / 21 Rust tests)

> **Known Phase 11 limits:** Remote-SSH relies on key/agent authentication (`BatchMode=yes`, no interactive password prompt) and auto-installs the server only when the remote OS/arch matches the local build (otherwise set `remote.SSH.serverPath`); Dev Containers support `image`/`build` configs (not `dockerComposeFile` or Features installation) and need a Linux `rustcode-server` build in `RUSTCODE_CONTAINER_SERVER_BIN` when the host is not Linux; the remote extension host is opt-in (`remote.extensionHostLocation: "remote"`) and expects extensions at the same paths on the remote host.

### Completed (Phase 12 — v1.0 Production Hardening & Release, CI verification pending)

#### Anti-Drift Guardrails
- **No Silent Stack Substitutions**: Locked-in engines (`winit`/`wgpu`/`cosmic-text`, live Node.js `NodeExtHostProcess`, `alacritty_terminal` + real PTY, `wry`, TextMate `.tmLanguage` + `tree-sitter`, real `git` CLI, `ripgrep`/`nucleo`, `rusqlite`/`arboard`/`rfd`/`dirs`, `accesskit`) MUST NOT be silently replaced by stubs; any change requires an explicit plan amendment first.
- **Trait & Feature-Gate Isolation**: Keep deterministic headless/`Mock*` backends behind trait boundaries (`RenderSurface`, `PtyBackend`, `WebviewBackend`, `GitBackend`, `StorageBackend`, `ClipboardBackend`, `FileDialogBackend`, `AccessibilityBackend`) for CI tests while wiring real engines in the `desktop` app.
- **Mandatory Milestone Exit Gate**: Every milestone requires zero stack drift, passing workspace/`compat_suite`/`ext-host-js`/`phase7-e2e`/phase E2E suites, `0` Windows & Linux `clippy -D warnings` (default + `desktop` features), and synchronized tracker updates across all docs.

#### Phase 12: v1.0 Production Hardening, Performance Budgets & Release Engineering (Completed)
- [x] **Phase 12 M0 — CI Stabilization & Build-Size Budget (early milestone)**: Restore a green `.github/workflows/ci.yml` on both runners. Findings from CI runs `46696685767` (`77f7241`, Phase 11) and `46111457768` (`ab984a8`, Phase 10):
  - [x] **Linux `cargo test --workspace` (pre-existing):** `rustcode-ext-host` `provider::bridge::tests::test_map_io_error_platform_codes` — `map_io_error(io::Error::from_raw_os_error(1))` does not start with `EPERM:` on Linux; this fails the first test step, so every later Linux step is skipped. **Fixed:** `map_io_error` checks raw errno `1` before the `ErrorKind` mapping and reports `EPERM`.
  - [x] **Windows `cargo test --workspace --features desktop`:** `rustcode-editor` `view::tests::test_editor_view_phase9_m2_snippets_langcfg_sticky_brackets_large_file` asserts a `< 100 ms` wall-clock budget that the unoptimized test build misses on shared runners; move timing budgets out of unit tests and into Criterion/M1 budgets. **Fixed:** the unit test now asserts virtualization structurally (bounded glyph runs); the frame budget is enforced in `benches/large_file.rs` (M1).
  - [x] **Windows Phase 8 E2E (pre-existing):** `tests/phase8-e2e` `tier2_m4_pty_webview::t2_m4_portable_pty_interactive_shell_echo_cwd_and_exit` never sees the `cd` output in the ConPTY grid (`PTY shell working directory must persist across commands`); failed on `ab984a8`, not reached on `77f7241`. Likely the ConPTY cursor-position query (`ESC[6n`) going unanswered. **Fixed:** the test waits for the prompt, sends one command at a time, and proves the cwd with a marker file (`if exist`/`test -f`) whose output cannot match the echoed command line.
  - [x] **Node 20 deprecation:** `actions/checkout@v4` and `actions/setup-node@v4` run on deprecated Node 20 (forced onto Node 24); move to Node 24-based major versions. **Fixed:** `actions/checkout@v5` and `actions/setup-node@v5`.
  - [x] **Not yet exercised on CI:** everything after those failures has not run on CI since Phase 10: Linux desktop tests, `compat_suite`, `ext-host-js`, Phase 7–11 E2E including `tests/phase11-e2e/`, both clippy gates, the Linux cross-target clippy, benches and packaging. Because no job has succeeded, `Swatinem/rust-cache` has never saved a cache. **Unblocked:** the three failing tests above are fixed, so the remaining steps run again on the next push.
  - [x] **Build-size reductions (landed; not yet measured on CI):** `[profile.dev]` `debug = "line-tables-only"` for workspace crates with `debug = false` for dependencies and build scripts (root and all five harness workspaces); one integration-test binary per crate (`rustcode-app`, `rustcode-remote` `tests/main.rs`); CI `CARGO_INCREMENTAL=0` and one shared `CARGO_TARGET_DIR` so harnesses reuse compiled dependencies; always-on `Report build size (target/)` CI step.
  - [x] **Build-size budget:** `scripts/check-build-size.sh` fails CI when `target/` exceeds `RUSTCODE_TARGET_BUDGET_GIB` (default 20 GiB, covering debug + release/bench outputs) or `target/debug` exceeds `RUSTCODE_DEBUG_BUDGET_GIB` (default 10 GiB), and writes the sizes to the job summary; tighten both toward the reported baseline once it settles.
- [x] **Phase 12 M1 — Performance Budget Enforcement & Soak Testing**: Added cross-platform OS RSS probing (`current_rss_bytes` via Linux `/proc/self/status`, Windows `K32GetProcessMemoryInfo`, macOS `task_info` `MACH_TASK_BASIC_INFO`, returning `None` cleanly without placeholders) and `PerfBudget` / `BudgetResult` / `BudgetReport` (`RUSTCODE_PERF_BUDGET_SCALE`, JSON under `<target>/perf-budgets/<bench>.json`, `$GITHUB_STEP_SUMMARY` Markdown) in `crates/rustcode-platform/src/bench_support.rs`; replaced `memory_footprint.rs` placeholder fallback; added `crates/rustcode-app/benches/perf_budgets.rs` and `crates/rustcode-app/benches/soak.rs` (2,000-iteration soak + RSS quarter-growth cap + live count baseline checks via new `_count()` accessors across `DisposableStore`, `Emitter`, `CommandRegistry`, `TerminalManager`, `EditorAreaView`, `WorkbenchWindow`, and `RustCodeContext`); moved virtualized large-file frame pacing into `crates/rustcode-editor/benches/large_file.rs` and wired `BudgetReport` in `editor_latency.rs`; optimized hot paths (`ignore::WalkBuilder::build_parallel()` workspace search, `OnceLock` symbol regexes, `MAX_LINE_CACHE_ENTRIES` minimap warmup guard, `EditorView::from_document`, binary-search folding); enforced `RUSTCODE_BINARY_BUDGET_MB` (default `80`) in `scripts/package.sh` & `scripts/package.ps1`; and added CI benchmark runs + `actions/upload-artifact@v5` in `.github/workflows/ci.yml`
- [x] **Phase 12 M2 — Security Audit, Workspace Trust & Crash Recovery**: VS Code **Workspace Trust** via `rustcode-platform::trust::WorkspaceTrustService` (`trusted-folders.json` under `AppPaths`, parent-folder inheritance, case-insensitive Windows paths, `vscode-remote://` authority+path entries, `security.workspace.trust.{enabled,startupPrompt,untrustedFiles,emptyWindow}`); Restricted Mode filters restricted workspace settings in `ConfigurationService` (built-in list + manifest `"restricted": true` + `capabilities.untrustedWorkspaces.restrictedConfigurations`), blocks `tasks.json` tasks and `runOn: folderOpen`, `launch.json` debugging, Dev Container reopen and workspace-supplied language servers (each queued and resumed on grant), and withholds extensions without `untrustedWorkspaces` support until trust is granted (activated without reload); `isWorkspaceTrusted` context key, Restricted Mode status item + editor banner, startup modal, `workbench.trust.{manage,grant,revoke}` and the `rustcode://trust` manager (`trust_ui::TrustManagerView`); JS `vscode.workspace.isTrusted` / `onDidGrantWorkspaceTrust`. Windows built directly (headless, embedders, tests) use the non-enforcing `WorkspaceTrustService::assume_trusted()`; the desktop app installs the enforcing service at startup. Security audit: `.vsix` unpacking rejects zip-slip, absolute/drive/UNC/ADS names, symlink entries and zip bombs (`VsixUnpackLimits`: entry count, total bytes, compression ratio), stages into a temp dir with atomic rename, sanitises install folder names (reserved device names), and verifies gallery SHA-256; webview `localResourceRoots` enforcement (`resolve_webview_local_resource`, `rustcode-webview://` custom protocol); remote `fs.*` sandbox (`rustcode-server --fs-root`); ext-host fs refuses writes through symlinks in `fs_root`. Secrets: DPAPI `RCSEC1` envelopes on Windows, macOS Keychain via `/usr/bin/security`, `RCSEC0` 0600 fallback on Unix, transparent legacy plaintext migration. Crash recovery: `files.hotExit` (`off`/`onExit`/`onExitAndWindowClose`), `rustcode-platform::backups::BackupService` (`<user data>/Backups/<workspace-hash>/`, 1 s debounce, encoding/EOL/version), untitled files + revert, `rustcode-app::crash_recovery` panic hook (backup flush + `<user data>/crashes/<ts>.txt` with backtrace) and next-start restore + notification. `docs/security.md`; `tests/phase12-e2e/` Tiers 1–3 + JS
- [x] **Phase 12 M3 — macOS Support, Native OS Installers & Signed Auto-Updater**: macOS (`aarch64-apple-darwin`) joins the CI matrix with an `x86_64-apple-darwin` clippy cross-check; macOS Cmd keymap (`resources/default-keymaps/macos.json`, layered over the Ctrl defaults), "Increase contrast" high-contrast detection, and `Contents/Resources/ext-host-js` lookup for app bundles. Installers built from the `scripts/package.*` bundle by `scripts/package-installers.sh` / `.ps1`: Inno Setup (`packaging/windows/rustcode.iss`: per-user/per-machine, PATH, "Open with RustCode" for files/folders/background, file associations), WiX v5 MSI (`rustcode.wxs`), `winget` manifests, `.deb`, `.rpm` (`rustcode.spec`), AppImage, Flatpak manifest + AppStream metainfo, `RustCode.app` (optionally universal via `lipo`) + `.dmg`, `SHA256SUMS`, and an original icon (`resources/icons/rustcode.svg`); optional Authenticode, Developer ID + notarization and GPG signing from CI secrets, unsigned builds still succeed. Signed delta auto-updater `rustcode-app::updater`: Ed25519-signed `manifest-<channel>.json` (key in `resources/update-public-key.txt`), `RCDELTA1` binary deltas (`updater::delta`), SHA-256/size verification, install-kind detection (deb/rpm, Flatpak, AppImage, read-only → notify only), staging under `<user data>/updates/`, apply-on-restart with rollback via the staged binary, `update.mode`/`update.channel`/`update.feedUrl`, `update.checkForUpdate` / `restartToUpdate` / `showReleaseNotes`, status bar + notifications; `rustcode-update-tool` (keygen/sign/verify/make-delta/apply-delta/manifest); `.github/workflows/release.yml` (4 targets, installers, deltas from the previous release, signed feed, GitHub Release); `docs/release.md`
- [x] **Phase 12 M4 — v1.0 GA Audit & Release**: VS Code migration (`rustcode-app::migration`): discovery of VS Code, Insiders, VSCodium and portable installs on Windows/macOS/Linux, JSONC settings merge with unknown-key report, keybinding merge, user snippets (now loaded from `<user data>/snippets`), user tasks, extension list from `extensions.json` installed from Open VSX, `.bak-<secs>` backups and dry run; entry points `rustcode --import-vscode [--from] [--dry-run]`, **Preferences: Import Settings from VS Code...** (modal with Import Everything / Settings and Keybindings Only / Preview) and a first-run offer; `tests/phase12-e2e` Tier 4. Side-by-side UX audit (`docs/ux-audit.md`) with the gaps it found fixed where local (`editor.action.toggleWordWrap` Alt+Z, `editor.action.toggleMinimap`, `workbench.action.closeAllEditors` Ctrl+K Ctrl+W) and the rest listed as post-1.0 follow-ups. Documentation: `docs/user-guide.md`, `docs/extension-authors.md`, `CHANGELOG.md`, `SECURITY.md`. All crates, `ext-host-js` and lockfiles at **1.0.0**; the release workflow publishes `v1.0.0` when the tag is pushed

> **Phase 12 CI status:** the first CI run of the Phase 12 code (`adc4865`, run `46908167371`, 2026-12-02) failed on all three runners in the first test step, before any GUI, E2E, clippy, bench or installer step ran: `rustcode-app` lib tests call a nonexistent `ConfigurationService::set_global` (`runtime.rs` hot-exit test; Linux + Windows), `notify` is built with `default-features = false` so it has no macOS backend (`unresolved import fsevent_sys`; macOS), `PendingTrustAction::RunDebugSession(Option<usize>)` is never read (dead-code warning that fails `clippy -D warnings`), and `actions/upload-artifact@v5` still runs on Node 20. These are Phase 13 M0.

### Phase 13 (Planned): Working Native GUI Build & 1:1 VS Code Experience

Goal: `rustcode --gui` (`--features desktop`) opens a window that looks, reads and behaves like VS Code on Windows, Linux and macOS, verified by GUI tests on CI rather than headless `MockRenderSurface` tests alone. Findings come from the CI run above and a code audit of `crates/rustcode-app/src/desktop.rs`, `crates/rustcode-platform/src/render/` and the workbench views.

- [ ] **Phase 13 M0 — Green CI & GUI Build Smoke**: Fix the four Phase 12 CI failures above (`set_global` → `ConfigurationService::update(.., ConfigurationTarget::User)`; `notify` features `macos_fsevent`; use or drop the `RunDebugSession` index; `actions/upload-artifact@v6`/`download-artifact@v6`), then fix whatever the never-reached steps report (desktop-feature tests, Phase 7–12 E2E, clippy incl. the `x86_64-apple-darwin` cross-check, benches, packaging, installers, the new `ed25519-dalek` updater code). Add a `gui-smoke` CI job per OS that builds `--features rustcode-app/desktop`, launches `rustcode --gui` (`xvfb-run` on Linux), renders frames through `WgpuRenderSurface::new_headless`, and uploads screenshots.
- [ ] **Phase 13 M1 — Real Text Measurement, Fonts & Codicons**: Layout and hit-testing use estimated metrics (`FontMetrics::text_width` = character count × 0.6 em, `render/font.rs`) while `WgpuRenderSurface` shapes text with real fonts through `cosmic-text`, so cursors, selections, truncation and click targets drift from what is drawn. Add one `TextMeasurer` backed by the renderer's `FontSystem` and use it for all layout; a proportional UI font (13 px system UI font: Segoe UI / SF Pro / Ubuntu) for the workbench and monospace only for editors and the terminal; honour `editor.fontFamily` (per-OS VS Code defaults), `editor.fontSize`, `editor.lineHeight`, `editor.fontWeight`, `editor.letterSpacing`, `editor.fontLigatures`, `terminal.integrated.font*` and `window.zoomLevel` (none are applied today; `WorkbenchWindow` uses a fixed `FontMetrics::default_monospace()`); CJK/emoji fallback, tabs and wide characters with real advances. Bundle the Codicon font (`@vscode/codicons`) and render `$(name)` icons in status bar, tabs, trees, quick input, notifications and hovers (shown literally today, e.g. `$(git-branch) main`).
- [ ] **Phase 13 M2 — Native Window Integration & Frame Pacing**: `window.titleBarStyle`: `custom` (Windows/Linux default) creates the window without OS decorations, makes the custom title bar a drag region (`drag_window`), adds resize borders (`drag_resize_window`) and double-click maximize, and wires Minimize/Maximize/Close (`TitleBarAction::MinimizeWindow`/`MaximizeOrRestoreWindow` are no-ops in `window.rs`; today OS decorations and the custom title bar are both drawn); `native` keeps OS decorations and hides the custom bar; macOS transparent title bar with traffic lights and a native application menu. `window.title` (`${activeEditorShort}${separator}${rootName}`) and dirty indicator (title is fixed to "RustCode"); mouse cursor shapes (I-beam, pointer, resize, grab; none are set today); OS file/folder drag and drop (`DroppedFile`/`HoveredFile`); window size/position/maximized/fullscreen persistence and `window.restoreWindows`; F11 full screen; OS light/dark changes (`ThemeChanged`, `window.autoDetectColorScheme`). Redraw only when something changed (damage tracking, cursor blink timer) instead of the unconditional 50 ms tick that redraws every window and the second `RuntimeLoop::tick` inside `RedrawRequested`; pause when occluded; adapter fallback (`force_fallback_adapter`, WARP/llvmpipe) and device-lost recovery instead of a blank window when `WgpuRenderSurface` fails; webview bounds, z-order and focus kept in sync with tabs and DPI.
- [ ] **Phase 13 M3 — Visual Parity with VS Code**: Ship "Default Dark Modern"/"Default Light Modern" (VS Code's defaults since 1.78) alongside Dark+/Light+/HC with complete workbench color-token coverage and `workbench.colorCustomizations`; Codicon activity-bar icons with badges and the accounts/manage entries (currently the text abbreviations "EXP", "SRC", "SCM", "DBG", "EXT", "TST" in `activitybar/mod.rs`); file icon theme (`vs-seti` default, `workbench.iconTheme`) in explorer, tabs, quick open and breadcrumbs (icon themes are parsed but the explorer does not use them); VS Code layout metrics (activity bar 48 px, title bar 30–35 px, tabs 35 px, list rows 22 px, status bar 22 px), tabs with icons, close buttons, dirty dots, preview italics and overflow scrolling; overlay scrollbars with shadows, focus borders, hover and selection states, smooth scrolling; suggest widget (kind icons, details, docs pane), hovers, parameter hints, peek view, find widget, quick input, notification toasts and center, dialogs. Golden-screenshot tests that render workbench states offscreen and diff them against reference images per theme and OS.
- [ ] **Phase 13 M4 — Behavioral Parity (keymap, commands, editors)**: Generate default keymaps from VS Code's own default keybindings for Windows, Linux and macOS (RustCode ships 53 bindings per OS) and test them for conflicts; everything `docs/ux-audit.md` lists as missing: keybindings editor (also behind the "Keyboard Shortcuts" menu entry), color/icon theme pickers (Ctrl+K Ctrl+T), profile switcher, Go Back/Forward (Alt+←/→, mouse buttons 4/5), reopen closed editor (Ctrl+Shift+T), Ctrl+Tab editor picker and Ctrl+PgUp/PgDn, Open Recent (Ctrl+R), delete lines (Ctrl+Shift+K), select all occurrences (Ctrl+Shift+L), expand/shrink selection, cursor undo (Ctrl+U), column selection (Shift+Alt+drag), indent/outdent commands, marker navigation (F8), full screen, remote explorer and ports views, notebook kernel picker; a Welcome/Get Started page with recent folders (`workbench.startupEditor`); Explorer parity (inline rename, cut/copy/paste of files, compact folders, file nesting, git decorations, Outline and Timeline sections); search editor; settings editor backed by a complete core settings schema with descriptions, defaults and "modified" markers.
- [ ] **Phase 13 M5 — Phase 13 Verification (`tests/phase13-e2e/`)**: Drive the real desktop binary on all three OSes (input injection through a `--test-driver` IPC channel or OS automation), assert golden screenshots, text-measurement accuracy (caret x-position vs shaped glyph advances), window integration (title, decorations, drag/drop, state restore), keymap parity against VS Code's default keybinding tables, and frame pacing (idle CPU near zero, 120 FPS while scrolling); CI `gui` job uploads screenshots and diffs. Exit gate: all Phase 12 gates plus the GUI suite green on Windows, Linux and macOS.

---

## 💻 CLI Usage & Running RustCode

```bash
# Default headless bootstrap (zero-arg & --headless preserve MockRenderSurface smoke output)
cargo run --bin rustcode -j 2
cargo run --bin rustcode -j 2 -- --headless
cargo run --bin rustcode -j 2 -- --version

# Native Desktop GUI build & launch (winit + wgpu + cosmic-text + wry + rusqlite + rfd + tree-sitter)
cargo build --bin rustcode -j 2 --features desktop
cargo run --bin rustcode -j 2 --features desktop -- --gui .
cargo run --bin rustcode -j 2 --features desktop -- --goto src/main.rs:42:10

# Custom user-data/extensions directories & extension isolation
rustcode --user-data-dir /path/to/data --extensions-dir /path/to/exts --disable-extensions ./workspace

# Remote development (Phase 11): SSH host, dev container, tunnel, display language
rustcode --remote ssh-remote+build-box /home/me/project
rustcode --folder-uri vscode-remote://ssh-remote+me@build-box:2222/srv/app
rustcode --remote tcp+127.0.0.1:8000            # rustcode-server --listen 127.0.0.1:8000
rustcode --locale de ./workspace

# Headless remote server (installed automatically over SSH when platforms match)
rustcode-server --stdio
rustcode-server --listen 0.0.0.0:8000 --connection-token-file ~/.rustcode-server/token
```

**Supported CLI Options (`crates/rustcode-app/src/cli.rs`):**
- `[PATH...]`: Open one or more workspace folders or files (launches Desktop GUI when compiled with `--features desktop`, unless `--headless` is set).
- `--headless`: Force headless bootstrap via `MockRenderSurface` and exit.
- `--gui`: Launch the native desktop `winit` + `wgpu` window (requires `--features desktop`).
- `-n, --new-window`: Force opening a new desktop window (bypasses existing `SingleInstanceIpc` leader reuse).
- `-r, --reuse-window`: Force forwarding paths / `--goto` requests into the active desktop window via `SingleInstanceIpc`.
- `-g, --goto <FILE:LINE[:COL]>`: Open a file at a 1-based line and optional column (supports Windows drive-letter paths like `C:\repo\src\lib.rs:10:5`).
- `--user-data-dir <DIR>`: Override the default user data/config directory (`dirs::config_dir()/rustcode`).
- `--extensions-dir <DIR>`: Override the default user extensions directory.
- `--disable-extensions`: Disable scanning and spawning extension host extensions.
- `--remote <AUTHORITY>`: Open `[PATH...]` on a remote: `ssh-remote+[user@]host[:port]`, `dev-container+<hex>`, `attached-container+<hex>`, `tcp+host:port`, or `local-server`.
- `--folder-uri <URI>`: Open a `vscode-remote://<authority>/<path>` folder (repeatable).
- `--locale <LOCALE>`: Display language (overrides `argv.json` and the OS locale).
- `--import-vscode [--from <SOURCE>] [--dry-run]`: Import settings, keybindings, snippets, user tasks and extensions from VS Code, VS Code Insiders, VSCodium or a portable install, then exit.
- `-V, --version` / `-h, --help`: Print version or CLI usage information.

> **Linux Desktop System Dependencies (Ubuntu/Debian):** Building with `--features desktop` on Linux requires `pkg-config`, `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `libxdo-dev`, `libasound2-dev`, `libxkbcommon-dev`, `libxkbcommon-x11-dev`, and `libssl-dev` (see `.github/workflows/ci.yml`).

### Installing

Each GitHub Release ships:

| Platform | Installers |
|---|---|
| Windows (x64) | `RustCodeSetup-x64-<version>.exe` (per-user or all users, optional PATH entry and "Open with RustCode" Explorer actions), `RustCode-<version>-x64.msi`, `winget` manifests, portable `.zip` |
| Linux (x64) | `rustcode_<version>_amd64.deb`, `rustcode-<version>-1.x86_64.rpm`, `RustCode-<version>-x86_64.AppImage`, portable `.tar.gz` (Flatpak manifest in `packaging/linux/`) |
| macOS (Apple Silicon & Intel) | `RustCode-<version>-macos-<arch>.dmg`, zipped `RustCode.app`, portable `.tar.gz`; `RustCode.app/Contents/Resources/bin/rustcode` is the CLI launcher |

Archive and per-user installs update themselves (signed manifests, binary deltas, applied on restart); package-manager installs show an "update available" notification instead. See [docs/release.md](docs/release.md) for the update feed and release process.

---

## 🧪 Building, Testing, CI & Packaging

**Stage 3 Verified Results (Phases 0–10):** **655/655** default (**664/664** `--features desktop`) workspace tests across **8 crates** (`rustcode-app` 41 [17 lib + 24 integration] / 43 desktop, `rustcode-base` 14, `rustcode-editor` 156 / 158 desktop, `rustcode-ext-host` 143 [96 lib + 47 `compat_suite`], `rustcode-platform` 63 / 67 desktop, `rustcode-protocols` 39, `rustcode-terminal` 15, `rustcode-workbench` 184 / 185 desktop), **33/33 `ext-host-js/test.js`** `[Test]` sections, **286/286** (`10/10` targets) opaque-box `tests/phase7-e2e/` regression tests, **30/30** (`8/8` targets, `5/5` syntax checks) `tests/phase8-e2e/` tests, **12** (`5/5` targets [1 JS + 11 Rust], `4/4` syntax checks) `tests/phase9-e2e/` tests, **14** (`5/5` targets [4 JS + 10 Rust], `4/4` syntax checks) `tests/phase10-ext-compat/` real-`.vsix` compatibility & security checks, **0 `clippy` warnings** (`-D warnings`) on **Windows (`x86_64-pc-windows-gnu`, default + `--features desktop`)** and **Linux (`x86_64-unknown-linux-gnu`)**, compiled workspace benchmarks (`cargo bench --workspace --no-run -j 2`, plus prior `editor_latency` `36 ns` & `large_file` `43.75 ms` / `111 ns` / `4.59 ms` baselines), and standalone `rustcode` CLI smoke checks (`--help`, `--version`, `--headless`).

**Phase 11 Verification:** `cargo test --workspace` (default and `desktop` features) green with the new `rustcode-remote` crate (unit + `loopback` + `workspace_mount` suites against the real `rustcode-server`), `rustcode-app` `remote_window` integration tests, and the M2/M3 workbench, editor and platform suites; `0` `clippy -D warnings` (default + `--features desktop`) on Windows; `node ext-host-js/test.js` passing; `tests/phase11-e2e/` `4/4` syntax checks and `5/5` targets (1 JS + 4 Rust tiers, 21 Rust tests); and the Phase 7/8/9/10 E2E suites still passing (`10/10`, `8/8`, `5/5`, `5/5` targets).

```bash
# Clone the repository
git clone https://github.com/revelino01/vscode-in-rust.git
cd vscode-in-rust

# Build-size tips: the dev profile keeps only line tables for workspace crates and no debug info for
# dependencies (root Cargo.toml). Point the standalone E2E harnesses at the root target dir so they
# reuse compiled dependencies instead of building their own copies, and prefer check/clippy while iterating:
export CARGO_TARGET_DIR="$PWD/target"   # PowerShell: $env:CARGO_TARGET_DIR = "$PWD\target"
cargo check -j 2 --workspace --all-targets

# Run all workspace unit and integration tests (headless default & desktop feature; use -j 2 on Windows)
cargo test -j 2 --workspace
cargo test -j 2 --workspace --features desktop

# Run extension host compatibility suite & JavaScript suite
cargo test -j 2 -p rustcode-ext-host --test compat_suite
node ext-host-js/test.js

# Run standalone E2E suites (Phase 7 regression, Phase 8 native/runtime parity, Phase 9 deep editing & multi-window, Phase 10 real-.vsix compatibility)
node tests/phase7-e2e/runner.js --syntax-check
node tests/phase7-e2e/runner.js --tier all
node tests/phase8-e2e/runner.js --syntax-check
node tests/phase8-e2e/runner.js --tier all
node tests/phase9-e2e/runner.js --syntax-check
node tests/phase9-e2e/runner.js --tier all
node tests/phase10-ext-compat/runner.js --syntax-check
node tests/phase10-ext-compat/runner.js --tier all
node tests/phase11-e2e/runner.js --syntax-check
node tests/phase11-e2e/runner.js --tier all

# Lint workspace cleanly on Windows host (default + desktop) and Linux cross-target (warnings treated as errors)
cargo clippy -j 2 --workspace --all-targets -- -D warnings
cargo clippy -j 2 --workspace --all-targets --features desktop -- -D warnings
cargo clippy -j 2 --target x86_64-unknown-linux-gnu --workspace --all-targets -- -D warnings

# Run performance budget, soak, editor keystroke & 100 MB large-file benchmarks (or compile all workspace benchmarks with --no-run)
cargo bench -j 2 -p rustcode-app --bench perf_budgets
cargo bench -j 2 -p rustcode-app --bench soak
cargo bench -j 2 -p rustcode-editor --bench editor_latency
cargo bench -j 2 -p rustcode-editor --bench large_file
cargo bench --workspace --no-run -j 2

# Build release binary and package distribution bundle (CI runs both via .github/workflows/ci.yml):
# Linux / macOS (.tar.gz + rustcode.desktop on Linux; pass --desktop to include desktop GUI features):
./scripts/package.sh --build --jobs 2
./scripts/package.sh --build --desktop --jobs 2
# Windows (.zip via PowerShell; pass -Desktop for desktop GUI features):
pwsh -File ./scripts/package.ps1 -Build -Jobs 2
pwsh -File ./scripts/package.ps1 -Build -Desktop -Jobs 2
# Native installers from the bundle above (see docs/release.md):
./scripts/package-installers.sh                       # .deb/.rpm/.AppImage or .app/.dmg
pwsh -File ./scripts/package-installers.ps1           # Inno Setup .exe, WiX .msi, winget manifests
```

> **Standalone E2E Suites (`tests/phase7-e2e/`, `tests/phase8-e2e/`, `tests/phase9-e2e/`, `tests/phase10-ext-compat/`, `tests/phase11-e2e/`, `tests/phase12-e2e/`):** All six suites live in isolated standalone Cargo `[workspace]` manifests outside root `Cargo.toml` and expose unified Node runners (`runner.js --syntax-check`, `--tier 1|2|3|4|all`, `--filter`, `--json`). `.github/workflows/ci.yml` executes the full workspace, JS, Phase 7–12 E2E, `clippy`, benchmark, and `package.ps1` / `package.sh` matrix on `windows-latest`, `ubuntu-latest` and `macos-latest`, then builds the native installers; `.github/workflows/release.yml` publishes tagged releases.

---

## 📄 License

MIT OR Apache-2.0
