# RustCode Architecture

## Overview & Design Principles

RustCode is a native Rust code editor and IDE organized as a **9-crate Cargo workspace** (`resolver = "2"`) plus a Node.js CommonJS extension host layer (`ext-host-js/`). It targets **Windows**, **Linux**, and **macOS**, and separates deterministic headless CI/test execution (default features) from native desktop GPU/OS subsystems (`--features desktop`):

- **Scene Graph & Hardware GPU Rendering (`RenderSurface`):** `rustcode-platform::render` defines `View`, `ViewContext`, `Scene` (`Quad`, `GlyphRun`, `Shadow`, `PushClip`, `PopClip`), `TextMeasurer`, and the `RenderSurface` trait. Default headless builds use `MockRenderSurface`; `--features desktop` activates `WgpuRenderSurface` (`wgpu` + `cosmic-text`) driven by `winit` in `rustcode-app::desktop`.
- **Node.js Extension Host RPC (`NodeExtHostProcess`):** `rustcode-ext-host` coordinates extensions via `RpcBridge` (`ContentLengthJson`, `ContentLengthMsgPack`, `NewlineJson`), `NodeExtHostProcess`, and `LanguageFeatureBridge`, paired with `ext-host-js/rpc-bridge.js` (`require('vscode')` hook + `ext-host-js/vscode-api/`).
- **PTY & VT100 Terminal (`rustcode-terminal`):** `PtyBackend` isolates `HeadlessPtyBackend` (headless CI/tests) from `PortablePtyBackend` (`portable-pty` ConPTY/Unix PTY) paired with `TerminalCellGrid` (`alacritty_terminal` VT100/xterm emulation) and multi-tab/split `TerminalManager`.
- **System WebViews (`WebviewBackend`):** `rustcode-workbench::webview` isolates `HeadlessWebviewBackend` (headless CI/tests) from `--features desktop` `WryWebviewBackend` (`wry` WebView2 / WebKitGTK / WKWebView) with `acquireVsCodeApi().postMessage` IPC.
- **Remote Development (`rustcode-remote`):** A single `Content-Length` + MessagePack tunnel (`Mux`) connects `RemoteClient` to headless `rustcode-server` over OpenSSH stdio, `docker exec`, TCP, or local `--stdio`.
- **Marketplace & VSIX Installer (`rustcode-ext-host::marketplace`):** Queries Open VSX (configurable via `extensions.gallery.serviceUrl`) and unpacks `.vsix` archives using `zip`/`flate2` with zip-slip, symlink, ADS, and zip-bomb guards.

> **Tracking Active Parity Work:** Legacy v1.0 phase logs have been cleared. See [rustcode-implementation-plan.md](../rustcode-implementation-plan.md) for the active **v2.0 Roadmap (Phases 1–9)** covering live runtime wiring fixes, full unmodified extension compatibility, GPU/icon/theme upgrades, Monaco/workbench parity, LSP/DAP/Git/Terminal/Notebook/Remote parity, and Top-50 `.vsix` certification.

---

## Workspace Dependency Graph

The dependency edges below match `crates/*/Cargo.toml` (`rustcode-protocols` and `rustcode-terminal` have zero internal workspace crate dependencies):

```mermaid
flowchart BT
    base["rustcode-base\n(Disposables, Emitter, Cancellation, Context Keys, map_ext_to_lang_id)"]
    platform["rustcode-platform\n(RenderSurface/Wgpu, Config, Keybindings, Commands, Themes, FS, SQLite, Trust, Backups, Profiles, AccessKit, I18n)"]
    editor["rustcode-editor\n(AVL PieceTable, Undo/Redo, Snippets, LangCfg, Syntax, Folding, Find/Replace, Diff, Merge, EditorView)"]
    terminal["rustcode-terminal\n(PtyBackend, PortablePtyBackend, alacritty_terminal VT Grid, OSC 633, Split/Tab Manager)"]
    protocols["rustcode-protocols\n(Shared Content-Length Codec, LSP 3.17, DAP + launch.json, GitBackend + GitCliBackend)"]
    exthost["rustcode-ext-host\n(RpcBridge, NodeExtHostProcess, Manifests, 30 Providers, 17 Managers, Marketplace)"]
    workbench["rustcode-workbench\n(Workbench Chrome, Explorer, Search, SCM, Debug, Extensions, Testing, Remote, EditorGrid, Panels, Views)"]
    remote["rustcode-remote\n(Tunnel Mux, rustcode-server, RemoteClient/FS/PTY/LSP/ExtHost, SSH, Dev Containers, Port Forward)"]
    app["rustcode-app\n(CLI, MultiWindow, SingleInstanceIpc, RuntimeLoop, RemoteSession, CrashRecovery, Updater, Migration, winit Desktop)"]

    platform --> base
    editor --> base
    editor --> platform
    exthost --> base
    exthost --> platform
    exthost --> protocols
    workbench --> base
    workbench --> platform
    workbench --> editor
    workbench --> terminal
    workbench --> protocols
    workbench --> exthost
    remote --> base
    remote --> platform
    remote --> protocols
    remote --> terminal
    remote --> exthost
    workbench --> remote
    app --> base
    app --> platform
    app --> editor
    app --> protocols
    app --> exthost
    app --> workbench
    app --> remote
```

---

## Crate-by-Crate Subsystem Overview

### 1. `crates/rustcode-base` (Layer 0)
Foundational primitives with zero internal crate dependencies:
- `cancellation.rs`: `CancellationToken`, `CancellationTokenSource`
- `context_key.rs`: `ContextKeyExpr`, `ContextKeyService` (`when`-clause parser & evaluator)
- `disposable.rs`: `Disposable`, `DisposableStore`, `ActionDisposable`, `ArcDisposable`
- `event.rs`: thread-safe `Emitter<T>` and `Event<T>`
- `lib.rs`: canonical `map_ext_to_lang_id` extension-to-language mapper

### 2. `crates/rustcode-platform` (Layer 1)
Platform services, scene graph, persistence, OS integration, trust, accessibility, and localization (`desktop` feature enables `wgpu`, `cosmic-text`, `bytemuck`, `raw-window-handle`, `rusqlite`, `rfd`, `accesskit`):
- `configuration/`: `ConfigurationService` (defaults → user → workspace → folder JSONC layers, `inspect`, Restricted Mode filtering)
- `keybindings/`: `KeybindingService`, `KeyChord`, `KeyCombo`, `Modifiers`
- `commands/`: `CommandRegistry` (token-checked disposables)
- `theme/`: `ThemeService`, `ColorTheme`, `ThemeKind`, `IconTheme`, `ProductIconTheme`, `workbench.colorCustomizations`
- `render/`: `Scene`, `SceneNode`, `View`, `RenderSurface` (`MockRenderSurface` / `WgpuRenderSurface`), `TextMeasurer`, `WorkbenchThemeStyles`, `codicons`, `file_icons` (`vs-seti`), `FontMetrics`
- `fs/` & `workspace_fs.rs`: `FileSystemService`, `FileSystemWatcher` (`notify`), `WorkspaceFileSystem` mount abstraction for local & remote URIs
- `storage.rs`, `os_ux.rs`, `profiles.rs`, `backups.rs`, `trust.rs`: `SqliteStorageService` (`state.db`), `AppPaths` (`dirs::config_dir()/rustcode`), `ArboardClipboardBackend`, `RfdFileDialogBackend`, `OsKeyringSecretStorageBackend`, `ProfileManager`, `BackupService` (hot exit), `WorkspaceTrustService`
- `accessibility/` & `i18n.rs`: `AccessibilityTree`, `AccessKitBridge`, `Localizer`

### 3. `crates/rustcode-editor` (Layer 2)
Text buffer, editing engine, syntax highlighting, and specialized editor models (`desktop` enables `tree-sitter` for Rust, JS, TS/TSX, Python, JSON):
- `model/` & `document/`: AVL `PieceTable`, `UndoRedoStack`, `TextDocument`, `TextEncoding` (`encoding_rs`), `AutoSaveService`
- `cursor/`, `folding/`, `find_replace.rs`, `snippets/`, `language_config.rs`, `merge.rs`
- `syntax/`: `SyntaxHighlighter`, `GrammarRegistry` (14 built-in state-machine lexers), `TextMateGrammar` (`.tmLanguage` / `.tmLanguage.json`), `TreeSitterEngine`, `semantic.rs`
- `completion/`, `diff/` (`myers.rs`, `DiffEditorView`), `viewmodel/`, `view/` (`EditorView`, `brackets`, `commands`, `comments`, `context_menu`, `lsp_widgets`, `minimap`, `sticky_scroll`)

### 4. `crates/rustcode-terminal`
Terminal subsystem with zero internal crate dependencies:
- `pty.rs`: `PtyBackend` (`HeadlessPtyBackend` / `PortablePtyBackend`), `PtySpawner`
- `grid.rs`: `TerminalCellGrid` (`alacritty_terminal` VT100/xterm emulation)
- `shell_integration.rs`: `Osc633Parser`
- `lib.rs`: `TerminalManager`, `TerminalTab`, `TerminalInstance`

### 5. `crates/rustcode-protocols` (Layer 5)
Language, debug, and VCS protocols with zero internal crate dependencies:
- `codec.rs`: shared bounded O(N) `Content-Length` stdio codec (`64 KiB` header / `64 MiB` frame limits)
- `lsp/`: `LspClient`, `LspClientManager`, `LspServerLauncher`, LSP 3.17 DTOs
- `dap/`: `DapClient`, `.vscode/launch.json` parser & variable expansion, DAP DTOs
- `git/`: `GitBackend` (`InMemoryGitBackend` / `GitCliBackend`)

### 6. `crates/rustcode-remote` (Layer 5)
Remote development transport & headless server:
- `protocol.rs`, `mux.rs`, `transport.rs`: MessagePack-over-`Content-Length` multiplexed RPC/channel tunnel
- `server.rs` & `bin/rustcode-server.rs`: headless remote server (`--stdio` / `--listen`)
- `client.rs`, `workspace.rs`, `lsp.rs`, `forward.rs`: `RemoteClient`, `RemoteWorkspaceFs`, `RemotePty`, `RemoteLspLauncher`, port forwarding
- `authority.rs`, `ssh.rs`, `devcontainer.rs`, `connection.rs`: `vscode-remote://` authorities, OpenSSH `~/.ssh/config`, Dev Containers Docker orchestration

### 7. `crates/rustcode-ext-host` & `ext-host-js/` (Layer 4)
Extension runtime, manifests, marketplace, and JS `vscode.*` API layer:
- `rpc/`, `process/`, `profiler.rs`, `runtime_health.rs`: `RpcBridge`, `NodeExtHostProcess`, `ExtHostProfiler`, `ExtHostWatchdog`, `inspect_node_runtime`
- `manifest/`: `ExtensionManifest`, `Contributions` (21 parsed fields), `ExtensionLoader`, `JsonValidationRegistry`
- `marketplace/`: Open VSX `MarketplaceClient`, `ExtensionDownloader` (zip-slip/symlink/zip-bomb hardened), `ExtensionInstaller`, `ExtensionAutoUpdater`, `WorkspaceExtensionsRecommendations`
- `provider/` & 17 domain managers (`auth`, `debug`, `env`, `notebook`, `output`, `scm`, `secrets`, `tasks`, `terminal`, `testing`, `vfs`, `webview`, `window`, plus `DiagnosticCollectionManager`, `ExtStatusBarManager`)
- `ext-host-js/`: runtime-only `rpc-bridge.js`, `vscode-api/` (14 namespaces + `types.js`), `node-compat/` (9 compat modules); all JS tests live in `tests/js/` and run via `node --test "tests/js/**/*.test.js"`

### 8. `crates/rustcode-workbench` (Layer 3)
Workbench shell, sidebars, panels, editor grid, overlays, and views:
- Core shell: `layout`, `titlebar`, `activitybar`, `statusbar`, `breadcrumbs`, `context_menu`, `workbench_view`, `window` (+ `window/{commands,close_editors,git_jobs,marketplace_jobs,notebooks,remote_views}`), `workspace`, `navigation`, `text_input`, `notifications`, `quickinput`
- Editors & specialized views: `editor_area`, `webview`, `notebook`, `merge_editor`, `settings_ui`, `keybindings_ui`, `trust_ui`, `welcome`, `refactor_preview`
- Sidebars & panels: `explorer`, `search` (`ripgrep` + `nucleo`), `scm`, `debug`, `extensions_view` (`detail`, `detail_view`, `search_input`), `testing`, `remote`, `hierarchy`, `terminal_panel`, `output_panel`, `problems`, `tasks`

### 9. `crates/rustcode-app` (Layer 6)
Application entry point, CLI, runtime orchestration, desktop host, and release tooling:
- `cli.rs`, `main.rs`, `lib.rs` (`RustCodeContext` + builtin command registration)
- `desktop.rs` (`#[cfg(feature = "desktop")]` `winit` event loop + `accesskit_winit`), `native_menu.rs` (macOS `muda`), `multi_window.rs` (`WindowManager`, `SingleInstanceIpc`)
- `runtime.rs` (Tokio `RuntimeLoop`), `remote.rs` (`RemoteSession`), `crash_recovery.rs`, `migration.rs` (VS Code importer), `test_driver.rs`
- `updater/` (`UpdateController`, Ed25519 verification, `RCDELTA1` deltas) & `bin/rustcode-update-tool.rs`

---

## Key Cross-Cutting Flows

1. **Input & Command Dispatch:** `InputEvent` → `WorkbenchWindow::dispatch_event` → `KeybindingService::handle_key` (`when`-clause evaluation) → `CommandRegistry` & `WorkbenchWindow::handle_builtin_command_effects` / `handle_workbench_command` → unbound keys routed to the focused view (`EditorAreaView`, `TerminalPanelView`, `SearchView`, etc.).
2. **Configuration & Live Sync:** `ConfigurationService` merges `defaults ← user ← workspace ← folder` layers, filters restricted settings in Restricted Mode, propagates updates into active editors/views via `WorkbenchWindow::sync_configuration()`, and notifies extensions via `LanguageFeatureBridge::attach_configuration_listener()`.
3. **Extension Host RPC Loop:** `ext-host-js/rpc-bridge.js` ↔ `NodeExtHostProcess` (framed stdio) ↔ `LanguageFeatureBridge` ↔ `WorkbenchWindow` sync hooks. *(Note: closing live desktop wiring gaps — including entering Tokio on the UI thread, enabling `await_responses`, passing `TextDocumentProxy` to providers, and wiring the 5 remaining Rust managers — is prioritized in v2.0 Phases 1–2.)*
4. **Split Editor & Shared Buffers:** `EditorArea` stores splits as a recursive binary tree (`EditorGridNode::{Leaf, Split}`) where multiple `EditorGroup` panes share one `Arc<RwLock<TextDocument>>` / `PieceTable` with independent cursor, scroll, and folding state.

---

## v2.0 Architectural & Anti-Drift Guardrails

1. **No Silent Stack Substitutions:** Locked-in native engines (`winit`/`wgpu`/`cosmic-text`, live Node.js `NodeExtHostProcess`, `alacritty_terminal` + real PTY, `wry`, TextMate + `tree-sitter`, real `git` CLI, `ripgrep`/`nucleo`, `rusqlite`/`arboard`/`rfd`/`dirs`, `accesskit`, `rustcode-remote`) must not be bypassed or replaced by stubs in production builds.
2. **Trait & Feature-Gate Isolation:** Every native engine sits behind a trait boundary (`RenderSurface`, `PtyBackend`, `WebviewBackend`, `GitBackend`, `StorageBackend`, `ClipboardBackend`, `FileDialogBackend`) so headless unit tests stay deterministic while `--features desktop` runs real engines.
3. **Production-Wired Milestone Gate:** No v2.0 milestone may be marked done while exercised only in unit tests or synthetic stubs; desktop features must be wired end-to-end in `rustcode --features desktop`, and extension milestones must pass against unmodified real `.vsix` packages.
4. **Recommended `/rust-anything` Workflow:** When porting complex pure-logic VS Code TypeScript algorithms (JSONC edits, TextMate scope matching, `when`-clause evaluation, snippets, keybinding precedence, diff/merge), prefer `/rust-anything` (`record` → `diff` → `gate`) to prove behavioral equivalence against upstream VS Code.
