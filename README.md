# RustCode (vscode-in-rust)

> [!NOTE]
> ⚡ **Vibe Coded Repository**: This repository and its entire codebase are **100% vibe coded** with autonomous AI agent workflows. Pure vibes, modern Rust, and blazing-fast performance.

A ground-up, high-performance Rust rewrite of Visual Studio Code. **RustCode** aims to deliver a **1:1 Visual Studio Code experience in Rust with original, unmodified VS Code extension compatibility**, while avoiding Electron/Chromium overhead through a native GPU scene-graph architecture.

RustCode's **v1.0 foundation** is archived in [CHANGELOG.md](CHANGELOG.md). All **v2.0 Phases 1–9 (`M1.1`–`M9.2`)** for **1:1 VS Code Parity & Original Extension Compatibility** are now complete and locally certified on Windows `win32-x64` (`main` @ `aaa5b8d`; Linux/macOS 3-OS CI & golden baselines pending `git push origin main`; Cargo crate version currently `1.0.0` pending the v2.0 GA tag). Start with the [User Guide](docs/user-guide.md); extension authors should read [Writing Extensions for RustCode](docs/extension-authors.md). See also the [Master Implementation Plan](rustcode-implementation-plan.md), [Extension Compatibility Matrix](docs/extension-compat-matrix.md), [Side-by-Side UX Parity Tracker](docs/ux-audit.md), [Architecture](docs/architecture.md), [Security](docs/security.md), and [Release Process](docs/release.md).

---

## 🎯 Vision & Performance Budgets

- **1:1 VS Code Experience**: VS Code-compatible settings (`settings.json` JSONC + visual Settings UI), keybindings (`keybindings.json` + multi-chord + `when` clauses), themes, icons, command palette, editor/Monaco workflows, LSP/DAP/Git/Terminal/Remote workflows, and workbench layout.
- **Original Extension Compatibility**: Run unmodified JS/TS VS Code `.vsix` extensions in a Node.js extension host (`NodeExtHostProcess` + `ext-host-js/vscode-api/`) with Open VSX as the default registry and full local `.vsix` support.
- **Lightweight & Fast** (performance budgets targeted and tracked via `perf_budgets.rs`, `soak.rs`, `editor_perf.rs`, and `scripts/package.{sh,ps1}`):

| Metric | Electron VS Code | RustCode Target Budget | Notes |
|---|---|---|---|
| **Cold Start** | 2–5 s | **< 500 ms** p95 | Headless pipeline + desktop startup (`perf_budgets.rs`) |
| **Idle RAM (empty window)** | 300–400 MB | **< 120 MB** RSS | Real OS RSS via `current_rss_bytes()` |
| **Active RAM & Soak Stability** | 600–1200 MB | **< 350 MB** RSS (20 mixed files) · soak growth **≤ max(32 MB, 15%)** | 20 open files (50–200 KB) & 2,000-cycle `soak.rs` |
| **Keystroke Latency** | 5–20 ms | **< 3 ms** p95 | Edit + full workbench frame (`editor_perf.rs`) |
| **Open 1 MB File** | 100–300 ms | **< 50 ms** p95 | Disk read → ready → first render (`perf_budgets.rs`) |
| **Workspace Search (100K files)** | 2–10 s | **< 1 s** p95 | Parallel `ignore::WalkBuilder::build_parallel()` + `grep-searcher` |
| **Frame Pacing / 100 MiB Scroll** | 60 FPS | **< 8.33 ms** p95 (120 FPS) | 1920×1080 & virtualized 100 MiB (`editor_perf.rs` + live GPU driver; enforced in CI `perf-budgets`) |
| **Release Binary Size (`rustcode`)** | ~300 MB | **< 80 MB** (`RUSTCODE_BINARY_BUDGET_MB`) | Enforced in `scripts/package.sh` & `scripts/package.ps1` |

---

## 🏗️ Architecture

| Component | Stack | Role |
|---|---|---|
| **GUI / Presentation** | **`winit` + `wgpu` + `cosmic-text` + `resvg`/`tiny-skia` + `unicode-bidi`** (`RenderSurface`, `desktop` feature) | Native GPU scene-graph rendering (raster `Image`, SVG, SDF wavy/dashed paths, 2D transforms, subpixel/linear AA, split-pass atlas safety, BiDi/RTL, 17 built-in themes, SVG/PNG `IconThemeRenderer`, shared rich Markdown surface) with `MockRenderSurface` preserved for deterministic headless CI/tests |
| **Extension Host** | **`NodeExtHostProcess` + `RpcBridge` + `ext-host-js/`** | Per-window isolated framed stdio (`Content-Length` JSON/MsgPack & newline-JSON) Rust ↔ Node.js subprocess transport + `vscode.*` (`1.100.0`, 14 namespaces incl. `comments`, disabled-by-default `createTelemetryLogger`, `workspace.registerNotebookSerializer`, inert `lm.registerTool` shim, bound `EventEmitter.{fire,dispose}`) CommonJS & ESM shims, VS Code 1.74+ implicit activation, auto-restarting watchdog, dual local-UI + remote-Workspace split, SQLite WAL Memento, and **48/50 (96.0%) live Top-50 Open VSX `.vsix` gate** |
| **IPC Protocol** | **`rustcode_protocols::codec`** | Bounded O(N) `Content-Length` framing (`64 KiB` header / `64 MiB` frame limits) shared across LSP, DAP, and Extension Host RPC |
| **Text Buffer & Unicode** | **AVL `PieceTable` + `unicode-segmentation` / `unicode-width` / `encoding_rs`** | Monotonic-revision piece table (zero per-keystroke/per-frame `to_string()` copies, cached `VisualLayout` Word Wrap & `max_line_width_cache` — 3,000× `long.rs` layout fix), CRLF split guard, typing undo coalescing, saved-version `is_dirty`, cross-file `WorkspaceUndoStack`, **43 `encoding_rs` encodings** + BOM-less UTF-16 & CJK `autoGuessEncoding`, and read-only binary/hex viewer fallback |
| **Syntax, Snippets & Diff** | **58 Core Languages (47 `.tmLanguage.json` Grammars + 14 Fast Lexers) + Incremental `tree-sitter` + 5 `/rust-anything` Editor Engines** | `/rust-anything`-verified `#![forbid(unsafe_code)]` engines (`tm_engine.rs` `1,390/1,390` vs `vscode-textmate@9.4.0`, `scope_matcher.rs` `3,233/3,233`, `language_config.rs` `2,303/2,303`, `snippets/engine.rs` `684/684`, `diff/engine.rs` `1,195/1,195`, `merge.rs` `601/601`) + live-wired `contributes.grammars`, filename detection, interactive `SnippetSession`, full Monaco multi-cursor/decorations/character Minimap/LSP Sticky Scroll, and editable word-level Diff Editor |
| **Search & Fuzzy** | **`ripgrep` (`ignore` + `grep-regex` + `grep-searcher`) + `nucleo-matcher`** | `.gitignore`-aware workspace search/replace with deep-merged `search.exclude`/`files.exclude`, multiline, Open Editors & dirty/untitled buffers, live `.code-search` Search Editor, LSP `workspace/symbol`, and scrollable multi-prefix QuickInput |
| **Language, Debug & Git** | **Spec-Compliant LSP 3.17, Full DAP + `js-debug`/CDP↔DAP Bridge & Full `GitCliBackend`** | Full LSP 3.17 (Server→Client requests, `didSave`/incremental `didChange`, auto-discovered servers + built-in offline TS/JS/HTML/CSS/JSON/Markdown/Emmet, Hierarchy/Refactor Preview/Problems), full DAP (`runInTerminal`/`startDebugging`, `compounds`/`inputs`, `ms-vscode.js-debug` + built-in Node Inspector CDP↔DAP bridge, Watch/all Breakpoints/Variables/Console/Disassembly/Memory), full Git (`push`/`pull`/`fetch`/`sync`/`clone`/rebase/hunk staging/multi-repo/Commit Graph/`GIT_ASKPASS`/Gutter Diff Peek), and editable 3-Way Merge Editor |
| **Terminal, Tasks, Testing, Notebooks & WebViews** | **`portable-pty` + `alacritty_terminal` & `wry` (`desktop`)** | Live PTY + VT100/xterm emulation with automatic OSC 633 shell integration (`bash`/`zsh`/`pwsh`/`fish`, `/rust-anything` `osc633_terminal.rs` `2,388/2,388`), command decorations/sticky scroll/quick fix/suggest, copy/paste, Find, OSC 8 & file links, TUI keys & mouse reporting, profiles, tabs sidebar, resizable splits, editor-area terminals, persistent sessions; terminal-backed TTY `tasks.json` (`/rust-anything` `task_engine_lifted.rs` `1,716/1,716`), ANSI/highlighted Output, full Testing/Coverage/Peek diff; embedded-`EditorView` Notebooks (LaTeX/Mermaid, rich MIME, Jupyter kernels); hardened `wry` Webviews (`/rust-anything` `webview_csp.rs` `1,955/1,955`, `--vscode-*` CSS vars, CSP, `OverlayOcclusionCoordinator`) + Simple Browser & PDF Preview |
| **Persistence, Marketplace & OS UX** | **`rusqlite` (WAL) + `reqwest` (`rustls`) + 15 `/rust-anything` Gated Engines + `rfd` + `arboard` + `dirs`** | SQLite WAL + `busy_timeout = 5000` (`state.db`), recursive split-layout persistence, **15 `/rust-anything`-verified `#![forbid(unsafe_code)]` engines (`23,500/23,500` exact diff, 0 dropped)** incl. `jsonc_edit.rs` (`1,373`), `context_key.rs` (`1,159`, 8.0× faster), `keybindings/mod.rs` (`1,313`, 3.8× faster) & `marketplace_query.rs` (`1,205`); native `reqwest` Open VSX marketplace (pagination, `RECOMMENDED`, rollback, Bisect, CPU profiler, PNG/SVG icon cache, Ed25519 VSIX verification); fixed `ProfileManager` (`.code-profile`, default keybindings preserved); portable `data/` mode, `rustcode://` URLs, hardened Trust & native OS Keychain/DPAPI/Secret Service secrets, per-file delta updater, dynamic native menus, floating auxiliary OS windows, Windows 11 Snap Layouts |
| **Remote Development** | **`rustcode-remote` + headless `rustcode-server`** | Multiplexed `Content-Length` + MessagePack tunnel with **Remote - WSL** (`wsl+`), interactive SSH auth (`SSH_ASKPASS` broker, `ControlMaster`, `/rust-anything` `ssh_config.rs` `1,622/1,622`, 8-target bootstrap incl. Windows SSH), Dev Containers (Compose, Features, `customizations.vscode`, dotfiles, GPU/Podman, `portsAttributes`, Rebuild), TLS (`rustls`/`ring`) + 256-bit `getrandom` CSPRNG tokens (refusing plaintext non-loopback `--listen`), JSON-aware LSP URI translation, async `RemoteWorkspaceFs`, cross-platform port detection, and dual UI+Workspace ext host |
| **Accessibility & I18n** | **`accesskit` + `accesskit_winit` (`desktop`), `sys-locale`** | `AccessibilityTree` → OS accessibility bridge (UIA / AT-SPI / NSAccessibility) with full ARIA roles/states/actions, per-char `TextRun` bounds, Audio Cues / `AccessibilitySignalService`, `Alt+F2` Accessible View, Screen Reader mode, IME composition, High Contrast themes, and VS Code Marketplace language packs with `/rust-anything` `i18n/icu.rs` (`1,363/1,363`) |

---

## 📦 Workspace Crates & Structure

```text
vscode-in-rust/
├── crates/                     # 9 workspace crates (Cargo resolver = "2")
│   ├── rustcode-base/          # Layer 0: Disposables, Emitter/Event, CancellationToken, `/rust-anything` `context_key.rs` (1,159/1,159, 8.0× faster), 58-language `map_ext_to_lang_id`/`map_path_to_lang_id`
│   ├── rustcode-platform/      # Layer 1: Configuration (`/rust-anything` `jsonc_edit`, `[lang]` overrides, schema, Enterprise Policies, `ConfigurationFileWatcher`), Keybindings (`/rust-anything` resolver 1,313/1,313, 3.8× faster, `-command` unbind, scan codes, N-key chords), Commands, Themes (`/rust-anything` `scope_matcher`, 17 themes, 400+ tokens), SVG/PNG `IconThemeRenderer`, Rich Markdown, BiDi/RTL, FS/Watcher (`files.watcherExclude`, OS Trash, RFC 8089 URIs), Scene + WgpuRenderSurface, SQLite WAL + layout persistence, hardened Trust & native OS secrets, portable mode & `rustcode://`, Backups, fixed Profiles, full AccessKit + A11y signals, `/rust-anything` `i18n/icu.rs` (1,363/1,363)
│   ├── rustcode-editor/        # Layer 2: Monotonic-revision AVL PieceTable, Coalesced Undo + WorkspaceUndoStack, Full Multi-Cursor/Selection, 43 Encodings + Hex Viewer, 5 `/rust-anything` Engines (`tm_engine`, `snippets/engine`, `language_config`, `diff/engine`, `merge`), 58 Core Languages / 47 TextMate Grammars, Incremental Tree-Sitter, LSP Folding, Cached Word Wrap, Character Minimap, LSP Sticky Scroll, Find/Replace, Editable Word-Level Diff, Decorations/Comments, EditorView
│   ├── rustcode-terminal/      # Terminal: PtyBackend (PortablePty / Headless), Local/Remote PTY spawners w/ auto OSC 633 shell integration (`bash`/`zsh`/`pwsh`/`fish`), `/rust-anything` `osc633_terminal.rs` (2,388/2,388), alacritty_terminal VT grid, selection/links/TUI/mouse, profiles, quick fixes, suggest, split/tab manager, persistent session store
│   ├── rustcode-protocols/     # Layer 5: Bounded Content-Length codec, Spec-compliant LSP 3.17 + `BuiltinLanguageService` (TS/JS/HTML/CSS/JSON/Markdown/Emmet), Full DAP + `js-debug`/Node Inspector CDP↔DAP bridge, Full Git (`ops.rs`, `patch.rs`, remote/rebase/hunk/multi-repo)
│   ├── rustcode-remote/        # Layer 5: Multiplexed tunnel, headless `rustcode-server`, Remote-WSL (`wsl+`), interactive SSH (`SSH_ASKPASS`, `ControlMaster`, `/rust-anything` `ssh_config.rs` 1,622/1,622), Dev Containers (Compose/Features/Podman/Rebuild), TLS (`rustls`) + CSPRNG tokens, JSON-aware LSP URIs, async `RemoteWorkspaceFs`, cross-platform port detection, dual ext-host split
│   ├── rustcode-ext-host/      # Layer 4: Manifest loader (40 contribution points + `ExtensionContributionRegistry`), implicit 1.74+ activation, RpcBridge, NodeExtHostProcess + ExtHostSupervisor, 53 ProviderTypes, 21 domain managers, native `reqwest` Open VSX marketplace (`/rust-anything` `marketplace_query.rs` 1,205/1,205), Ed25519 VSIX verification, Bisect & CPU profiler
│   ├── rustcode-workbench/     # Layer 3: Flexible `ViewPlacementRegistry` Chrome, ActivityBar popups, Status Bar pickers, Multi-Root `.code-workspace` Explorer + Outline/Local History, `.code-search` Search, QuickInput, Settings/Keybindings/Welcome/Notification Center, Hierarchy/RefactorPreview/Problems, Full Debug UI, Full Git/Commit Graph/Gutter Diff Peek, Editable 3-Way Merge Editor, full Terminal panel (decorations/sticky scroll/tabs/splits/editor terminals), TTY Tasks (`/rust-anything` `task_engine_lifted.rs` 1,716/1,716), rich Output, Testing/Coverage/Peek diff, embedded-editor Notebooks (LaTeX/Mermaid/MIME/Jupyter), hardened Webviews (`/rust-anything` `webview_csp.rs` 1,955/1,955, occlusion) + Simple Browser & PDF Preview
│   └── rustcode-app/           # Layer 6: Full `code`-compatible CLI + `serve-web`, multi-window `winit` desktop host (live Tokio UI runtime, AccessKit + `Alt+F2` Accessible View, scan codes, Zen fullscreen, floating auxiliary OS windows, Win11 Snap Layouts, dynamic native menus, config hot-reload/AutoSave wiring), hardened SingleInstanceIpc, Tokio RuntimeLoop, structured redacted CrashRecovery, per-file delta Updater (`rustcode-update-tool`), VS Code Migration, test driver (`<= 0.1%` goldens), benches & tests
├── ext-host-js/                # Runtime-only Node.js extension host (`rpc-bridge.js`, ESM + CJS), `vscode-api/` (14 namespaces incl. `comments`, `vscode 1.100.0`, inert `lm.registerTool` shim), `node-compat/` (9 test-only compat modules)
├── resources/                  # 17 built-in themes, 47 `.tmLanguage.json` default grammars + `language-configurations.json`, per-OS keymaps, Codicon & Seti fonts, `vs-seti`/`vs-minimal` + SVG/PNG icon theme support, `de` lang pack, `rustcode.desktop` (`rustcode://`), sample extension
├── packaging/                  # Windows (Inno Setup, WiX MSI, URL protocol `.reg`), Linux (deb, rpm, AppImage, Flatpak, `.desktop`), macOS (Info.plist w/ URL scheme, entitlements, CLI launcher)
├── scripts/                    # Live GUI test runner (`gui-test.js`, `--update-goldens`/`--strict-goldens`), packaging (`package.{sh,ps1}`, `package-installers.{sh,ps1}`), build-size budget, keymap generation
├── tests/                      # Domain-organized test suites: `e2e/` (workspace Rust E2E crate), `js/` (Node 22 `node:test` suites), `gui/` (6 driver scripts & parity fixtures), `goldens/` (per-OS live-swapchain PNGs; 9 Windows baselines committed), `vsix-gate/` (pinned Top-50 Open VSX `.vsix` catalog v2)
├── docs/                       # Architecture, Extension Compatibility Matrix, Side-by-Side UX Parity Tracker, User/Author/Security/Release guides
└── rustcode-implementation-plan.md # Master v2.0 1:1 VS Code Parity & Extension Compatibility Plan & Tracker
```

---

## 🚦 v2.0 Roadmap — 1:1 VS Code Parity & Original Extension Compatibility

> **Current v2.0 Status: All Phases 1–9 Complete (`M1.1`–`M9.2`) — Locally Certified on Windows `win32-x64` (`main` @ `aaa5b8d`); 3-OS GitHub Actions CI & Linux/macOS Golden Baselines Pending `git push origin main`.**
> - **15 `/rust-anything` Gated `#![forbid(unsafe_code)]` Core Engines (`23,500/23,500` Exact Diff, 0 Dropped, 0 Loosened Flags):** Phases 1–6 (**9 engines, `13,251/13,251`**): `jsonc_edit.rs` (`1,373`), `scope_matcher.rs` (`3,233`), `tm_engine.rs` (`1,390`, 5/5 vs `vscode-textmate@9.4.0` + `vscode-oniguruma`), `snippets/engine.rs` (`684`), `language_config.rs` (`2,303`), `diff/engine.rs` (`1,195`), `merge.rs` (`601`), `context_key.rs` (`1,159`, 8.0× faster), and `keybindings/mod.rs` (`1,313`, 3.8× faster). Phases 7–8 (**6 engines, `10,249/10,249`** via `--kind wasm` on `x86_64-pc-windows-gnu`, lifted native in-process): `osc633_terminal.rs` (`2,388`), `task_engine_lifted.rs` (`1,716`), `webview_csp.rs` (`1,955`), `marketplace_query.rs` (`1,205`), `ssh_config.rs` (`1,622`, 100% cov), and `i18n/icu.rs` (`1,363`, 2 `// recorded-literal:` markers for ECMAScript `±Infinity`).
> - **Final Local Windows Certification (`main` @ `aaa5b8d`):**
>   - **Rust & Clippy:** Full headless workspace (`p8-wiring` @ `e83fc0d`, 9 crates + 4 E2E binaries) **1,667 passed, 0 failed, 2 ignored** (+ M9.1 `vsix_gate` 8/8 offline + M9.2 `keybindings`/`theme` 50/50 & `test_driver` 2/2); post-merge `--features desktop` targeted checks **170 passed, 0 failed** (`platform storage::` **7/7** incl. live SQLite WAL, `workbench webview::` **20/20**, `app --lib` **78/78**, `app --test integration` **65/65** incl. real headless WGPU `render_smoke::` **2/2**); `cargo clippy --workspace --lib --bins --tests --features desktop -- -D warnings` + `rustcode-{app,editor} --benches --features desktop` **0 warnings**.
>   - **JS & Parity Suites:** `node --test "tests/js/**/*.test.js"` **166 passed, 0 failed, 0 skipped** (39 suites, 999.2 ms); `node scripts/gui-test.js --syntax-check` **PASS** (6 scripts + 6 fixtures, all 9 goldens `≤ 0.001`). Keymap parity: **100%** of publishable/in-scope commands (Windows `70/75`, Linux `70/75`, macOS `71/76`, `15` categorized + `5` `when` exceptions). Color token parity: Dark/Light Modern `150/175` (`14` out-of-scope + `11` deferred), all 17 bundled themes `244/274` (`14` out-of-scope + `16` deferred).
>   - **Live Top-50 Unmodified Open VSX `.vsix` Matrix (`win32-x64`):** **48/50 PASS (`96.0%`, `≥ 95%` gate PASS, `0` PARTIAL, `2` FAIL)**, `11/12` categories `100%`, `50/50` SHA-256 verified (`106.91 MB`, `112.86 s`); honest local failures: `golang.Go` `0.58.0` (no `go` on local Windows `PATH`) and `detachhead.basedpyright` `1.40.2` (undeclared Python extension dep).
>   - **Windows Live-Swapchain Goldens (`tests/goldens/windows/*.png`, commit `aaa5b8d`):** **9/9 PASS at `0.000% diff ≤ 0.100%`** (`399,859` bytes total, independent strict re-verify via `RUSTCODE_STRICT_GOLDENS=1`, `6/6` GUI scripts PASS; `--software-renderer` 500 ms scroll tolerance used on unoptimized debug `opt-level=0` `rustcode.exe` where 2,000-line scroll ran `67.6–69.2 ms`). **Linux & macOS baselines** are generated/verified via GitHub Actions (`workflow_dispatch` `update_goldens=true`).
>   - **Benchmarks & Binary Size:** `editor_perf` (unoptimized debug `opt-level=0`) **9/11 PASS** (keystroke p95 `0.2 µs`, 100 MiB edit p95 `58.6 µs`, bracket match p95 `498.8 µs`), **2/11 expected debug `opt-level=0` FAIL** (large-file frame p95 `55.39 ms`, 100 MiB scroll p95 `57.05 ms` vs `8.33 ms`). Release LTO benchmarks (`perf_budgets`, `soak`, `editor_perf` `--check`) & `< 80 MB` binary size are enforced in CI (`perf-budgets` + 3-OS release jobs; local debug `rustcode.exe` is `217.51 MiB` unoptimized).
>
> **v1.0 Baseline:** Historical v1.0 milestones (original scaffold through Phase 13) are archived in [CHANGELOG.md](CHANGELOG.md). All v1.0 trackers have been cleared and replaced by the code-verified **v2.0 Phases 1–9** below.
>
> **Master Tracker:** See [rustcode-implementation-plan.md](rustcode-implementation-plan.md) for full milestone checklists, file-level scope, and exit criteria; see [docs/extension-compat-matrix.md](docs/extension-compat-matrix.md) and [docs/ux-audit.md](docs/ux-audit.md) for API and UX parity tracking.

| Phase | Goal | Milestones | Status |
|---|---|---|---|
| **Phase 1** | **Production Wiring, Critical Fixes & Automated CI Gate** | `M1.1` Enter Tokio runtime on desktop UI thread (unblocking 30 LSP/DAP/TreeView sites) + wire real `PortablePtyBackend`/`RemotePtySpawner` into live terminals · `M1.2` Fix AltGr/Option typing, normal-launch `opts.gui` restore/trust/migration gate, multi-window command isolation & secondary-window persistence, IPC CWD · `M1.3` Flush Settings UI to disk, comment-preserving JSONC writes (`/rust-anything` `jsonc_edit.rs`, 1373/1373), fix 9 dead menu/keymap commands, 19 unregistered commands, 4 shadowed macOS bindings, close-only `Ctrl+Shift+U` & canonical command IDs · `M1.4` Live desktop `accesskit` updates, automated push/PR tests + clippy + Linux CI in `ci.yml`, fix `full-tests.yml` headless installers & `release.yml` macOS artifact collision | `[x]` Complete |
| **Phase 2** | **Original VS Code Extension Host & Core `vscode.*` API** | `M2.1` VS Code 1.74+ implicit activation + all `on*` activation events, first-run `onCommand` re-execution, ESM `import()`, `deactivate()`, per-window host isolation, `inspect_node_runtime`, auto-restarting watchdog, `RUSTCODE_L10N_BUNDLE` · `M2.2` Wire 5 disconnected Rust managers (`scm`, `debug`, `tasks`, `auth`, `vfs`), enable prod `await_responses`, pass real `TextDocumentProxy` + `CancellationToken` to providers, real `Uri` objects, `executeCommand` args/returns, persisted `globalState`/`workspaceState`, proper `storageUri` dirs, `environmentVariableCollection` -> PTY · `M2.3` Implement missing core `vscode.*` APIs (`vscode 1.100.0`, `withProgress`, file dialogs, `createQuickPick`/`InputBox`, `createTextEditorDecorationType`/`setDecorations`, `createFileSystemWatcher`, `onWillSaveTextDocument`, `on*Files`, `registerTextEditorCommand`, `tabGroups`, `activeColorTheme`, missing `languages.*` providers & `getDiagnostics`, `vscode.comments`, `Uri.{joinPath,with,isUri}`, `WorkspaceEdit` file ops) · `M2.4` Wire parsed-only contributions (`grammars`, `keybindings`, `debuggers`, `taskDefinitions`, `authentication`, `jsonValidation`, full `configuration` schemas, `languages` extensions/aliases) + 19 new core contributions + real unmodified `.vsix` gate (10/10 Open VSX PASS) | `[x]` Complete |
| **Phase 3** | **GPU Renderer, Full Themes, SVG File Icons & Rich Markdown** | `M3.1` `Scene` raster `Image` + SVG rasterizer (`resvg`/`tiny-skia`) + vector wavy/dashed paths + `strikethrough`/`overline` + 2D transforms (`~spin` Codicons) + dynamic clear color; fix mid-frame glyph atlas overflow, CSS font-family fallback chain, shaping `line_height`/`tab_size`, BiDi/RTL caret & hit-testing, linear/LCD AA · `M3.2` Theme `include` inheritance, full `dark_plus`/`light_plus` + 17 VS Code built-in themes, `semanticTokenColors`, `editor.tokenColorCustomizations`, spec-compliant TextMate scope specificity (`/rust-anything` `scope_matcher.rs`, 3233/3233) + `fontStyle`, expand `theme_style.rs` (137 → 400+ workbench/editor/terminal ANSI/diff/git/bracket/hover tokens), Linux HC detection · `M3.3` Full `IconThemeRenderer` (SVG/PNG icons for Material Icon Theme / VSCode Icons, folder/open/light/HC icons) + `ProductIconTheme` fonts + shared rich formatted Markdown renderer | `[x]` Complete |
| **Phase 4** | **Monaco 1:1 Text Buffer, Syntax, Snippets & Diff Editor** | `M4.1` Zero per-keystroke/per-frame `to_string()`, incremental `tree-sitter`, 3,000× `long.rs` layout fix (`PieceTable::revision()` + `max_line_width_cache`), `maxTokenizationLineLength`/20 MiB/300k limits, CRLF guard/majority EOL/converting `set_eol`, coalesced undo + saved-version `is_dirty` + `WorkspaceUndoStack`, **43 `encoding_rs` encodings** + hex viewer, `AutoSave` default `off` + close unregister · `M4.2` Full word/subword nav & delete, smart `Home`, drag-drop, linked editing, electric outdent, Join/Sort/Case/Transpose/Overtype/`cursorRedo`, full multi-cursor & box select, Git gutter bars, lightbulbs, Overview Ruler, indent guides, occurrence highlights, whitespace/rulers/relative line numbers · `M4.3` `/rust-anything` `tm_engine.rs` (`1,390/1,390`, 5/5 vs `vscode-textmate@9.4.0`), `snippets/engine.rs` (`684/684`), `language_config.rs` (`2,303/2,303`) + **58 core languages / 47 TextMate grammars** & filename detection · `M4.4` Full Find/Replace, LSP `foldingRange`/Levels 1–7, cached `VisualLayout` Word Wrap, character Minimap, LSP Sticky Scroll, lifetime-safe Brackets, non-overlapping Inlay Hints/ViewZone CodeLens/Autocomplete/editable Peek/Rename, and `/rust-anything` **editable** word-level Diff (`diff/engine.rs` `1,195/1,195`) & Merge (`merge.rs` `601/601`) | `[x]` Complete |
| **Phase 5** | **Workbench Chrome, Multi-Root, Search, Settings & Keymaps** | `M5.1` `sideBar.location`, `activityBar.location`, flexible `ViewPlacementRegistry` across Primary/Secondary Sidebar & Panel, Panel Top + Maximize, Manage & Accounts popups, full Status Bar items & pickers, pinned/multi-select/wrap/locked/scrollable tabs + Reopen Closed Editor, clickable Breadcrumb pickers, Centered/Zen fullscreen, floating auxiliary OS windows, dynamic native menus (macOS/Win/Linux) & Win11 Snap Layouts · `M5.2` Multi-root `.code-workspace` load/save/CLI/IPC/D&D/multi-folder settings; `files.exclude` & `files.watcherExclude`; OS Trash (`files.enableTrash`); symlink/perm-preserving atomic writes; RFC 8089 URIs; Explorer filter, diagnostics, `autoReveal`, `sortOrder`, symlinks, multi-select, inline CRUD (NUL-safe), Outline, Local History Timeline, TreeView checkboxes/`viewsWelcome` · `M5.3` Search (`search.exclude`, multiline, Open Editors + dirty buffers, live `.code-search`, LSP `workspace/symbol`); scrollable multi-prefix QuickInput; `[lang]` settings, schema validation, live `ConfigurationFileWatcher` hot-reload, Enterprise Policies, scope tabs, `@` filters; `/rust-anything` `context_key.rs` (`1,159/1,159`, 8.0× faster) & `keybindings/mod.rs` (`1,313/1,313`, 3.8× faster) w/ `-command` unbind, `args`, physical scan codes, N-key chords & Record-Keys UI; full Context Menus + submenus; Notification Center drawer; Welcome Walkthroughs | `[x]` Complete |
| **Phase 6** | **Spec-Compliant LSP 3.17, Full DAP/`js-debug`, Git & Merge** | `M6.1` Fixed LSP Server→Client request `id` & handlers (`workspace/configuration`, `client/registerCapability`, `workDoneProgress`, `applyEdit`, `*/refresh`), fixed `LocationLink` & integer `CodeActionTriggerKind`, `didSave`/incremental `didChange`/`$/cancelRequest`/`$/progress`/full LSP 3.17 + stderr Output logs + auto-discovered servers & built-in offline TS/JS/HTML/CSS/JSON/Markdown/Emmet; multi-level Hierarchy + `PeekHierarchyWidget`, Refactor Preview checkboxes/diff, interactive Problems panel · `M6.2` DAP reverse requests (`runInTerminal` → PTY, `startDebugging`), adapter `stderr`, `preLaunchTask`/`postDebugTask`, `compounds`, `inputs`, full `${...}` vars, `ms-vscode.js-debug` + built-in Node Inspector CDP↔DAP bridge, Watch, conditional/logpoint/function/exception/data/inline breakpoints, lazy editable Variables, multi-thread Call Stack, scrollable interactive Debug Console, hover/inline values, Disassembly/Memory · `M6.3` Full Git (`push`/`pull`/`fetch`/`sync`/`publish`/`clone`/remotes/`GIT_ASKPASS`, `amend`/`signoff`/GPG/Undo, `merge`/`rebase`/`cherry-pick`/`revert`/`reset`/`bisect`, hunk/line staging, confirmed discard, multi-repo, submodules/worktrees, Commit Graph, multi-line commit box, Git gutter bars + `GutterDiffPeekView`) & **editable** 3-Way Merge Editor (Result `EditorView`, Base pane toggle, combination checkboxes, handled counter) | `[x]` Complete |
| **Phase 7** | **Integrated Terminal, Tasks, Testing, Notebooks & Webviews** | `M7.1` Auto OSC 633 shell integration (`bash`/`zsh`/`pwsh`/`fish`, `/rust-anything` `osc633_terminal.rs` `2,388/2,388`), decorations/sticky scroll/command nav/quick fixes/suggest, selection/copy/paste (`Ctrl+Shift+C`/`V`), Find (`Ctrl+F`), URL/`file:line`/OSC 8 links, Alt/F-key/DECCKM/X10 & SGR 1006 mouse (`vim`/`tmux`/`htop`), profiles, tabs sidebar, resizable splits, editor-area terminals, ANSI palette, scrollback, extension env vars, persistent sessions · `M7.2` Terminal-backed TTY `tasks.json` (`/rust-anything` `task_engine_lifted.rs` `1,716/1,716`), `inputs`, auto-detected npm/cargo/tsc/gulp/grunt/jake tasks, compound & transitive `dependsOn` DAG, `runOptions`, 13 problem matchers; ANSI/highlighted/filtered/wrapped Output Panel w/ links; Testing tree collapse, per-test Run/Debug/Cancel, Continuous Run, Test Results panel, Test Peek diff, Code Coverage gutters · `M7.3` Embedded `EditorView` cells in Notebooks, rich Markdown/LaTeX/Mermaid, MIME outputs (`text/html`/PNG/SVG/JSON/ANSI + Jupyter kernel runners), `attachments`, toolbar/D&D/split/join/outline/diff/debug; hardened `wry` Webviews (`/rust-anything` `webview_csp.rs` `1,955/1,955`, `Content-Type`, `--vscode-*` CSS vars, CSP, `retainContextWhenHidden`, `WebviewPanelSerializer`, ready queue, `OverlayOcclusionCoordinator`, UTF-8 fix) + Simple Browser & PDF Preview | `[x]` Complete |
| **Phase 8** | **Marketplace, Profiles, Remote Dev, CLI, Security, A11y & Packaging** | `M8.1` Native `reqwest` (`rustls`) HTTP/TLS marketplace (`/rust-anything` `marketplace_query.rs` `1,205/1,205`, zero `curl`), `cpptools` → `vscode-clangd`, pagination, `RECOMMENDED`, `@` tags, SemVer rollback, workspace enable/disable, pack/dep install, scheduled updates, Extension Bisect, live CPU profiler, PNG/SVG icon cache, Ed25519 VSIX signature verification; fixed `ProfileManager` (default keybindings preserved, extensions/`globalState`, disk reload, snippets/tasks/per-window, `.code-profile`); SQLite WAL + `busy_timeout` (verified live under `--features desktop`) & recursive split-layout persistence · `M8.2` **Remote - WSL** (`wsl+`), interactive SSH auth (`SSH_ASKPASS` broker), 8-target cross-OS/arch server bootstrap + Windows SSH, `ControlMaster`, `/rust-anything` `ssh_config.rs` (`1,622/1,622`, 100% cov); Dev Containers Compose/Features/`customizations.vscode`/dotfiles/GPU/Podman/`portsAttributes`/Rebuild; TLS + 256-bit CSPRNG tokens (refusing plaintext non-loopback `--listen`), JSON-aware LSP URIs, async `RemoteWorkspaceFs`, cross-platform port detection, dual UI+Workspace ext host · `M8.3` Full `code` CLI (`-d`/`-m`/`-a`/`--remove`/`-w`/`-`/`-v`/`--profile`/`--transient`/ext flags/`--log`/`-s`/`--inspect-extensions`/`--locate-shell-integration-path`/`serve-web`); portable `data/` mode; `rustcode://` URL handlers; structured redacted crash dumps; macOS `.app` safe swap & per-file deltas (`RCFDLT1`), `insiders` feed, Win cleanup, Flatpak; hardened Trust & native Keychain/DPAPI/Secret Service secrets (`RCSEC0` removed); full A11y (ARIA, signals, `Alt+F2` Accessible View, Screen Reader) & VS Code language-pack I18n (`/rust-anything` `i18n/icu.rs` `1,363/1,363`) | `[x]` Complete |
| **Phase 9** | **v2.0 1:1 Parity Certification, Top-50 `.vsix` & Golden Suite** | `M9.1` Pinned **Top-50 unmodified real Open VSX `.vsix` matrix** (`tests/vsix-gate/catalog.json` v2, 12 categories, 50/50 SHA-256 verified): **48/50 PASS (`96.0%`, `≥ 95%` gate PASS)** on Windows `win32-x64` (`golang.Go` `0.58.0` & `detachhead.basedpyright` `1.40.2` honest local failures), 4 real `ext-host-js` fixes, wired 3-OS CI `vsix-matrix` job · `M9.2` **9 Windows live-swapchain golden PNGs** committed (`tests/goldens/windows/*.png`, `399,859` B, **9/9 at `0.000% diff ≤ 0.100%`**; Linux/macOS via CI `update_goldens=true`), keymap parity (`70/75` Win, `70/75` Linux, `71/76` macOS; `15` categorized + `5` `when` exceptions), color token parity (`150/175` Modern, `244/274` all 17 themes), `editor_perf` dev snapshot (`9/11` PASS; release LTO + `perf_budgets` + `soak` + `< 80 MB` binary enforced in CI) | `[x]` Complete *(Win local; 3-OS CI pending push)* |

### Explicitly Out of Scope (v2.0)

- **AI, Chat, Agents & MCP:** GitHub Copilot, Inline Completions / Ghost Text, Chat Panel, Inline Chat (`Ctrl+I`), Agent Mode, Agent Sessions (`--agents`, `chat`, `agent` CLI subcommands), `vscode.lm` *(only a documented inert `lm.registerTool` no-op `Disposable` shim is exposed so non-AI extensions such as `vadimcn.vscode-lldb` do not crash on startup)*, `vscode.chat`, and Model Context Protocol (`mcp.json`, `--add-mcp`, `contributes.mcpServerDefinitionProviders`).
- **Proprietary Microsoft Services:** Direct Visual Studio Marketplace API integration (Open VSX is the default legal registry alongside local `.vsix` and configurable `extensions.gallery.serviceUrl`), Microsoft telemetry (`telemetry-core.json`), Microsoft/GitHub cloud Settings Sync, GitHub Codespaces, and Microsoft's proprietary VS Code Tunnels relay (`code tunnel`).

---

## 💻 CLI Usage & Running RustCode

```bash
# Headless bootstrap (MockRenderSurface smoke output; default build without --features desktop)
cargo run --bin rustcode -j 2
cargo run --bin rustcode -j 2 -- --headless
cargo run --bin rustcode -j 2 -- --version

# Native Desktop GUI build & launch (winit + wgpu + cosmic-text + wry + rusqlite + rfd + tree-sitter)
cargo build --bin rustcode -j 2 --features desktop
cargo run --bin rustcode -j 2 --features desktop -- --gui .
cargo run --bin rustcode -j 2 --features desktop -- --goto src/main.rs:42:10

# GUI smoke screenshot and scripted GUI driver
cargo run --bin rustcode -j 2 --features desktop -- --gui --smoke-screenshot shot.png .
node scripts/gui-test.js

# Diff, 3-way merge, stdin, profiles, and shell integration
rustcode -d old.rs new.rs
rustcode -m ours.rs theirs.rs base.rs merged.rs
echo "hello" | rustcode -
rustcode --profile Rust ./workspace
rustcode --locate-shell-integration-path pwsh

# Custom user-data/extensions directories & transient extension isolation
rustcode --user-data-dir /path/to/data --extensions-dir /path/to/exts --disable-extensions ./workspace
rustcode --transient --disable-extension publisher.ext ./workspace

# Remote development (WSL, SSH host, dev container, TLS/TCP server, display language)
rustcode --remote wsl+Ubuntu /home/me/project
rustcode --remote ssh-remote+build-box /home/me/project
rustcode --folder-uri vscode-remote://ssh-remote+me@build-box:2222/srv/app
rustcode --remote tls+build-box:8443
rustcode --locale de ./workspace

# Local web server & headless remote server (TLS required for non-loopback --listen)
rustcode serve-web --host 127.0.0.1 --port 8000 --accept-server-license-terms
rustcode-server --stdio
rustcode-server --listen 0.0.0.0:8443 --tls-self-signed --connection-token-file ~/.rustcode-server/token
```

**Supported CLI Options ([cli.rs](crates/rustcode-app/src/cli.rs)):**
- **Files, Diff, Merge & Windows:** `[PATH...]` (folders, `.code-workspace`, or files), `-d, --diff <F1> <F2>`, `-m, --merge <P1> <P2> <BASE> <RESULT>`, `-a, --add <FOLDER>`, `--remove <FOLDER>`, `-g, --goto <FILE:LINE[:COL]>`, `-n, --new-window`, `-r, --reuse-window`, `-w, --wait`, `-` (read stdin into untitled buffer), `--locale <LOCALE>`, `--user-data-dir <DIR>`, `--profile <NAME>`, `--transient`, `-h, --help`, `-v, -V, --version`.
- **Extensions Management:** `--extensions-dir <DIR>`, `--list-extensions` (`--show-versions`, `--category <CAT>`), `--install-extension <ID[@VER]|VSIX>` (`--pre-release`, `--force`), `--uninstall-extension <ID>`, `--update-extensions`, `--disable-extensions`, `--disable-extension <ID>`.
- **Troubleshooting & Diagnostics:** `--verbose`, `--log <LEVEL|EXT:LEVEL>`, `-s, --status`, `--inspect-extensions <PORT>`, `--inspect-brk-extensions <PORT>`, `--locate-shell-integration-path <bash|pwsh|zsh|fish>`.
- **Remote, URLs, Migration & Runtime:** `--remote <AUTHORITY>` (`ssh-remote+`, `dev-container+`, `attached-container+`, `wsl+`, `tcp+`, `tls+`, `local-server`), `--folder-uri <URI>`, `--open-url <URI>` (`rustcode://` / `rustcode-insiders://`), `--headless`, `--gui`, `--import-vscode [--from <SOURCE>] [--dry-run]`, `--smoke-screenshot <PNG>`, `--smoke-frames <N>`, `--test-driver <SCRIPT.json>`.
- **Subcommands & Portable Mode:** `rustcode serve-web` (`--host`, `--port`, `--connection-token`, `--connection-token-file`, `--without-connection-token`, `--accept-server-license-terms`, `--server-base-path`); portable mode via `RUSTCODE_PORTABLE`, sibling `data/` (Windows/Linux), or `rustcode-portable-data` (macOS `.app`).

> **Linux Desktop & Headless GUI Dependencies (Ubuntu/Debian):** Building with `--features desktop` on Linux requires `pkg-config`, `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `libxdo-dev`, `libasound2-dev`, `libxkbcommon-dev`, `libxkbcommon-x11-dev`, and `libssl-dev`. Headless GPU/GUI tests (`render_smoke`, `--smoke-screenshot`, and `scripts/gui-test.js`) additionally require `xvfb`, `mesa-vulkan-drivers`, `libgl1-mesa-dri`, `fonts-dejavu-core`, and `fonts-noto-cjk`. JS tests and the extension host require **Node.js ≥ 22**.

---

## 🧪 Building, Testing, CI & Packaging

RustCode uses **4 canonical verification commands** across a single Cargo workspace (see [.cargo/config.toml](.cargo/config.toml) for thin Cargo aliases and [.agents/rules/testing.md](.agents/rules/testing.md) for test layout conventions):

```bash
# 1. Fast inner loop: unit + consolidated crate integration tests (9 default-member crates)
cargo test

# 2. Full Rust suite including tests/e2e (add --features desktop for GPU/desktop + render_smoke)
cargo test --workspace
cargo test-all                           # alias: cargo test --workspace --features desktop

# 3. All JavaScript tests (Node 22 built-in runner: ext-host, keymap parity, color tokens)
node --test "tests/js/**/*.test.js"      # or: npm test

# 4. Live desktop GUI driver E2E + Rust golden PNG assertions (<= 0.1% diff; auto-wraps xvfb-run on Linux)
node scripts/gui-test.js                 # or: npm run test:gui (--syntax-check | --strict-goldens | --update-goldens)

# Strict lints (warnings as errors via .cargo/config.toml aliases)
cargo lint                               # clippy --workspace --all-targets --features desktop -- -D warnings
cargo lint-headless                      # clippy --workspace --all-targets -- -D warnings

# Top-50 live-network Open VSX real .vsix gate (tests/vsix-gate/catalog.json, >= 95% pass gate)
RUSTCODE_LIVE_VSIX=1 cargo test -j 2 -p rustcode-ext-host --test integration vsix_gate:: -- --ignored --nocapture

# Canonical performance & soak benchmarks (add -- --check with RUSTCODE_ENFORCE_BUDGETS=1)
cargo bench -j 2 -p rustcode-app --bench perf_budgets
cargo bench -j 2 -p rustcode-app --bench soak
cargo bench -j 2 -p rustcode-editor --bench editor_perf

# Distribution bundles & native installers
./scripts/package.sh --build --desktop --jobs 2
pwsh -File ./scripts/package.ps1 -Build -Desktop -Jobs 2
./scripts/package-installers.sh
pwsh -File ./scripts/package-installers.ps1
```

> **CI Workflows:** `.github/workflows/ci.yml` defines **7 jobs** on pushes/PRs to `main` and `workflow_dispatch` (with `update_goldens` input for refreshing per-OS baselines): `check` (headless `clippy`, `node --test "tests/js/**/*.test.js"`, `gui-test.js --syntax-check`, offline VSIX catalog validation), 3-OS `test` (desktop `clippy`, `cargo test --workspace --features desktop`, and live `scripts/gui-test.js` auto-enforcing `RUSTCODE_STRICT_GOLDENS=1` once `tests/goldens/<os>/*.png` exist), 3-OS `vsix-matrix` (cached live Top-50 unmodified `.vsix` gate at `≥ 95%`), `perf-budgets` (release `perf_budgets`, `soak`, and `editor_perf` with `--check` + `RUSTCODE_BINARY_BUDGET_MB=80`), plus `linux-build`, `windows-build`, and `macos-build` (universal `arm64`+`x86_64` DMG) with `< 80 MB` binary budgets and `--smoke-screenshot` checks. Nightly/manual verification runs in `.github/workflows/full-tests.yml`, and tagged releases run via `.github/workflows/release.yml`. *(Note: the first full 3-OS CI run for Phases 7–9 and Linux/macOS golden capture are pending the upcoming `git push origin main`.)*

---

## 📄 License

MIT OR Apache-2.0
