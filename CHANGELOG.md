# Changelog

All notable changes to RustCode are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

Phase 13 (native GUI and VS Code parity). Written without local builds; not yet verified by CI.

### Added

- Real text measurement, proportional UI font, editor/terminal font settings, Codicons.
- Custom/native title bar, window title, cursor shapes, file drop, window state, full screen,
  OS theme following, redraw on change.
- Default Dark Modern / Light Modern, `workbench.colorCustomizations`, Codicon activity bar,
  Seti file icons.
- Line and selection commands, Go Back/Forward, reopen closed editor, recent pickers, theme and
  profile pickers, keyboard shortcuts list, Welcome page, explorer git badges and file
  copy/paste, search results editor.
- Table-style keyboard shortcuts editor, explorer file nesting, notebook kernel picker.
- Remote Explorer view, Ports panel and port forwarding (`rustcode-server` gains `tcp.connect`,
  loopback only; dev container `forwardPorts` are forwarded).
- macOS application menu, overlay scrollbars, `editor.smoothScrolling`, widget color tokens.
- VS Code `when` clauses on the default keymaps, interrupt for extension notebook kernels,
  automatic port forwarding (`remote.autoForwardPorts`), theme tokens for the workbench chrome.
- `--smoke-screenshot`, `--test-driver`, `tests/phase13-e2e`, golden screenshot tests.

### Changed

- The default color theme is now Default Dark Modern.
- Default keymaps gained VS Code's keys for the new commands; Windows has its own keymap.
- F5 starts debugging from `launch.json`.

### Fixed

- Compile failures reported by the first Phase 12 CI run.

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

[Unreleased]: https://github.com/revelino01/vscode-in-rust/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/revelino01/vscode-in-rust/releases/tag/v1.0.0
