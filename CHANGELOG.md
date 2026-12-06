# Changelog

All notable changes to RustCode are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [2.0.0] - 2026-12-06

Major general-availability release completing **1:1 VS Code Parity & Original Extension Compatibility** (Phases 1–9, `M1.1`–`M9.2` in [rustcode-implementation-plan.md](rustcode-implementation-plan.md), incorporating the post-1.0 Phase 13 native GUI work). Verified across Linux, macOS, and Windows (11/11 GitHub Actions CI jobs green in run `47587143076`, 24/24 release performance budgets passing at `scale = 1.0`, `28.17 MB` release binary, `48/50` / `96.0%` live Top-50 Open VSX `.vsix` compatibility).

### Added

- **Native Desktop GUI & Production Wiring (Phase 1 & Phase 13):** Live Tokio runtime on the `winit` desktop UI thread; real `PortablePtyBackend` / `RemotePtySpawner` terminals; comment-preserving JSONC config persistence (`jsonc_edit.rs`); real text measurement, proportional UI font, Codicons, custom/native title bar, cursor shapes, file drop, overlay scrollbars, smooth scrolling, and macOS application menu; live `accesskit` updates; automated 3-OS CI with tests, clippy, and GUI smoke checks.
- **Original VS Code Extension Host (`vscode` 1.100.0, Phase 2):** VS Code 1.74+ implicit activation and full `on*` activation events, ESM `import()` + CJS support, `deactivate()`, per-window isolated Node.js host with auto-restarting watchdog, live `scm`/`debug`/`tasks`/`auth`/`vfs` RPC wiring with `await_responses`, real `TextDocumentProxy`/`CancellationToken`/`Uri` objects, SQLite WAL persisted `globalState`/`workspaceState`, 14 `vscode.*` namespaces (including `comments`, disabled-by-default `createTelemetryLogger`, `workspace.registerNotebookSerializer`, and inert `lm.registerTool` shim), and 40 manifest contribution points.
- **GPU Renderer, Themes, Icons & Rich Markdown (Phase 3):** Raster `Image`, SVG (`resvg`/`tiny-skia`), SDF wavy/dashed paths, strikethrough/overline, 2D transforms (`~spin` Codicons), CSS font-family fallback, BiDi/RTL caret and hit-testing, and split-pass glyph atlas safety; theme `include` inheritance, 17 built-in themes (defaulting to Dark Modern / Light Modern), `semanticTokenColors`, spec-compliant TextMate scope specificity (`scope_matcher.rs`), 400+ color tokens, SVG/PNG `IconThemeRenderer`, `ProductIconTheme` fonts, and a shared rich Markdown renderer.
- **Monaco-Parity Editor Engine (Phase 4):** Monotonic-revision AVL `PieceTable` with zero per-keystroke/per-frame `to_string()` copies and cached `VisualLayout` word wrap, incremental `tree-sitter`, coalesced undo + `WorkspaceUndoStack`, 43 `encoding_rs` encodings + read-only hex viewer, full multi-cursor/word/subword editing, 58 core languages (47 `.tmLanguage.json` grammars + 14 fast lexers), verified pure-Rust TextMate/snippet/language-config/diff/merge engines, character minimap, LSP sticky scroll and folding, non-overlapping inlay hints/CodeLens/peek, and editable word-level Diff Editor.
- **Workbench Chrome, Workspaces, Search, Settings & Keymaps (Phase 5):** Flexible `ViewPlacementRegistry` across primary/secondary sidebar and panel, floating auxiliary OS windows, dynamic native menus, Windows 11 Snap Layouts, centered/Zen fullscreen, full status bar pickers, pinned/wrapped/locked/scrollable tabs, clickable breadcrumbs; multi-root `.code-workspace` support, `files.exclude`/`files.watcherExclude`, OS Trash, Explorer inline CRUD/filtering/nesting/Outline/Local History; `.code-search` Search Editor, multiline/open-editor search, scrollable QuickInput; `[lang]` settings, schema validation, live `ConfigurationFileWatcher` hot-reload, Enterprise Policies; verified `context_key.rs` and `keybindings/mod.rs` with `-command` unbind, `args`, scan codes, N-key chords, table-style Keyboard Shortcuts editor, Notification Center, and Welcome walkthroughs.
- **LSP 3.17, Full DAP/`js-debug`, Git & 3-Way Merge (Phase 6):** Spec-compliant LSP 3.17 (server-to-client requests, `LocationLink`, incremental `didChange`, built-in offline TS/JS/HTML/CSS/JSON/Markdown/Emmet, Hierarchy/Refactor Preview/Problems); full DAP (`runInTerminal` → PTY, `startDebugging`, `compounds`/`inputs`, `ms-vscode.js-debug` + built-in Node Inspector CDP↔DAP bridge, full breakpoint types, Watch, Variables, Call Stack, interactive Debug Console, Disassembly/Memory); full `GitCliBackend` (`push`/`pull`/`fetch`/`sync`/`clone`/rebase/hunk staging/multi-repo/Commit Graph/`GIT_ASKPASS`/Gutter Diff Peek) and editable 3-Way Merge Editor.
- **Terminal, Tasks, Testing, Notebooks & Webviews (Phase 7):** Automatic OSC 633 shell integration (`bash`/`zsh`/`pwsh`/`fish`), command decorations/sticky scroll/quick fix/suggest, copy/paste, Find, OSC 8 & file links, TUI keys & mouse reporting, profiles, tabs sidebar, splits, editor-area terminals, persistent sessions; terminal-backed TTY `tasks.json` with auto-detection, transitive `dependsOn` DAG, and 13 problem matchers; ANSI/highlighted Output panel; full Testing UI, continuous run, peek diff, and code coverage gutters; embedded-`EditorView` Notebooks (LaTeX/Mermaid, rich MIME, Jupyter kernels with interrupt); hardened `wry` Webviews (CSP, `--vscode-*` CSS vars, `OverlayOcclusionCoordinator`), Simple Browser, and PDF Preview.
- **Marketplace, Profiles, Remote Dev, CLI, Security, A11y & I18n (Phase 8):** Native `reqwest` (`rustls`) Open VSX marketplace (pagination, rollback, Extension Bisect, CPU profiler, icon cache, Ed25519 VSIX verification); full `ProfileManager` (`.code-profile`, default keybindings preserved); SQLite WAL + recursive split-layout persistence; Remote - WSL (`wsl+`), interactive SSH auth (`SSH_ASKPASS`, `ControlMaster`, `ssh_config.rs`, 8-target server bootstrap), Dev Containers (Compose, Features, Podman, `forwardPorts`, Rebuild), TLS (`rustls`) + 256-bit CSPRNG tokens (refusing plaintext non-loopback `--listen`), Remote Explorer & Ports panel, dual local-UI + remote-Workspace extension host; full `code`-compatible CLI (`-d`/`-m`/`-a`/`--remove`/`-w`/`-`/`-v`/`--profile`/`--transient`/`--status`/`--locate-shell-integration-path`/`serve-web`), portable `data/` mode, `rustcode://` URL handlers, structured redacted crash dumps, per-file delta updater (`RCFDLT1`), Flatpak manifest, hardened Workspace Trust & native OS Keychain/DPAPI/Secret Service secrets, full ARIA/AccessKit + audio cues + `Alt+F2` Accessible View, and VS Code language-pack I18n (`i18n/icu.rs`).
- **Certification, Unified Test Suite & Goldens (Phase 9):** Domain-organized workspace test architecture (`tests/e2e/`, `tests/js/` on Node 22 `node:test`, `tests/gui/` driver scripts); pinned Top-50 Open VSX `.vsix` live matrix (`48/50` / `96.0%` PASS on all 3 OSes); 9 Windows live-swapchain golden PNG baselines (`≤ 0.1%` diff); keymap and color-token parity suites; 15 `#![forbid(unsafe_code)]` `/rust-anything`-verified core engines (`23,500/23,500` exact diff).

### Changed

- Default color theme is now Default Dark Modern; `files.autoSave` defaults to `off`.
- Default keymaps updated for VS Code parity across Windows, Linux, and macOS (`F5` starts debugging from `launch.json`).
- Legacy `RCSEC0` fallback secret encoding removed in favor of native OS secret stores (DPAPI, macOS Keychain, Linux Secret Service).
- Workspace crates and `ext-host-js` bumped from `1.0.0` to `2.0.0`.

### Fixed

- AltGr/Option international input, multi-window command broadcast isolation, secondary-window persistence, IPC working directory, dead/unregistered/shadowed keymap and menu commands, POSIX `.vsix` execute-bit restoration, mid-frame glyph atlas overflow, and 3,000× `long.rs` layout bottleneck.
- Real-world extension compatibility fixes in `ext-host-js` (`EventEmitter.{fire,dispose}` binding, `mergeDiskPackageJson`, `registerNotebookSerializer`, `createTelemetryLogger`, inert `lm.registerTool`).
- Release workflow macOS universal DMG packaging and cross-OS Linux/macOS CI checks.

### Known limitations

- 2 of 50 pinned Open VSX extensions fail live activation across all 3 OSes: `golang.Go` `0.58.0` (25s activation timeout installing `vscgo` or missing `go` on `PATH`) and `detachhead.basedpyright` `1.40.2` (undeclared Python extension runtime dependency).
- Linux and macOS live-swapchain golden PNG baselines (`tests/goldens/{linux,macos}/`) are optional and can be generated via `workflow_dispatch` with `update_goldens=true`.
- Explicitly out of scope for v2.0: AI/Chat/Agents/MCP surfaces and proprietary Microsoft services (Visual Studio Marketplace API, telemetry, cloud Settings Sync, Codespaces, VS Code Tunnels).

## [1.0.0] - 2026-12-02

First general-availability release. It summarises Phases 0–12 of
[rustcode-implementation-plan.md](rustcode-implementation-plan.md).

### Added

- **Core (Phases 0–2):** Cargo workspace of layered crates; piece-table text buffer with undo
  groups and multi-cursor; `when`-clause context keys; configuration service (defaults, user,
  workspace, folder; JSONC); keybinding service with chords; command registry; TextMate theme
  loading.
- **Workbench (Phases 3–7):** activity bar, explorer, search (ripgrep engine), source control,
  quick input and command palette (fuzzy matching), settings editor, panels (problems, output,
  terminal), status bar, notifications, editor groups and splits, breadcrumbs, folding, minimap,
  find/replace, notebooks, testing view, debugging UI, extensions view with Open VSX.
- **Native desktop (Phase 8):** `winit` + `wgpu` + `cosmic-text` rendering, real PTY terminal with
  `alacritty_terminal`, system webviews via `wry`, SQLite state, native dialogs and clipboard,
  `git` CLI backend, auto-started language servers, DAP debugging from `launch.json`, Windows and
  Linux CI and packaging.
- **Deep editing (Phase 9):** rename with refactor preview, peek views, semantic tokens, inlay
  hints, CodeLens, call/type hierarchy, snippet engine, language configuration, sticky scroll,
  bracket pair colorization, 100 MB+ files, drag-and-drop tabs, secondary sidebar, context menus,
  zen mode, multi-window with single-instance IPC.
- **Extension ecosystem (Phase 10):** file system providers, webview views, tree drag-and-drop and
  checkboxes, secret storage, log output channels, terminal shell integration, custom execution
  tasks and problem matchers, extension host profiling and watchdog, marketplace detail views,
  extension packs, pre-release channel, auto-updates, `.vsix` install, workspace recommendations,
  profiles, and a harness of real `.vsix` extensions.
- **Remote, tasks, accessibility (Phase 11):** `rustcode-remote` and `rustcode-server` (SSH, Dev
  Containers, TCP tunnels) with remote file system, terminals, language servers, debuggers and
  extension host; `tasks.json` runner; Git branches, stash, tags, blame and timeline; 3-way merge
  editor; `accesskit` screen-reader support, IME composition, High Contrast themes, localization.
- **Production hardening (Phase 12):**
  - CI performance budgets (cold start, idle and 20-file memory, keystroke latency, 1 MB open,
    100K-file search, frame pacing, binary size) and a 2,000-cycle soak/leak check.
  - Workspace Trust with Restricted Mode, `.vsix` and path-sandbox security fixes, encrypted
    secret storage (DPAPI, macOS Keychain), hot exit with crash recovery.
  - macOS support; Windows (Inno Setup, MSI, winget), Linux (`.deb`, `.rpm`, AppImage, Flatpak
    manifest) and macOS (`.app`, `.dmg`) installers; signed delta auto-updater and release
    workflow.
  - Import from VS Code, VS Code Insiders and VSCodium (settings, keybindings, snippets, tasks,
    extensions); `Alt+Z` word wrap toggle, minimap toggle, close all editors; user, extension
    author, security, release and UX audit documentation.

### Known limitations

See [docs/ux-audit.md](docs/ux-audit.md#post-10-follow-ups): no keybindings editor or theme picker
UI, no editor navigation history, and a few editing commands (delete lines, select all highlights,
marker navigation) are not implemented yet.

[Unreleased]: https://github.com/revelino01/vscode-in-rust/compare/v2.0.0...HEAD
[2.0.0]: https://github.com/revelino01/vscode-in-rust/releases/tag/v2.0.0
[1.0.0]: https://github.com/revelino01/vscode-in-rust/releases/tag/v1.0.0
