# RustCode (vscode-in-rust)

> [!NOTE]
> ⚡ **Vibe Coded Repository**: This repository and its entire codebase are **100% vibe coded** with autonomous AI agent workflows. Pure vibes, modern Rust, and blazing-fast performance.

A ground-up, high-performance Rust rewrite of Visual Studio Code. **RustCode** aims to deliver a **1:1 Visual Studio Code experience in Rust with original, unmodified VS Code extension compatibility**, while avoiding Electron/Chromium overhead through a native GPU scene-graph architecture.

RustCode's **v1.0 foundation** is complete (see [CHANGELOG.md](CHANGELOG.md) for historical v1.0 release notes) and now serves as the baseline for the **v2.0 1:1 VS Code Parity & Original Extension Compatibility** roadmap below. Start with the [User Guide](docs/user-guide.md); extension authors should read [Writing Extensions for RustCode](docs/extension-authors.md). See also the [Master Implementation Plan](rustcode-implementation-plan.md), [Extension Compatibility Matrix](docs/extension-compat-matrix.md), [Side-by-Side UX Parity Tracker](docs/ux-audit.md), [Architecture](docs/architecture.md), [Security](docs/security.md), and [Release Process](docs/release.md).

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
| **Frame Pacing / 100 MiB Scroll** | 60 FPS | **< 8.33 ms** p95 (120 FPS) | 1920×1080 & virtualized 100 MiB (`editor_perf.rs`, real GPU gate in Phase 9) |
| **Release Binary Size (`rustcode`)** | ~300 MB | **< 80 MB** (`RUSTCODE_BINARY_BUDGET_MB`) | Enforced in `scripts/package.sh` & `scripts/package.ps1` |

---

## 🏗️ Architecture

| Component | Stack | Role |
|---|---|---|
| **GUI / Presentation** | **`winit` + `wgpu` + `cosmic-text` + `resvg`/`tiny-skia` + `unicode-bidi`** (`RenderSurface`, `desktop` feature) | Native GPU scene-graph rendering (raster `Image`, SVG, SDF wavy/dashed paths, 2D transforms, subpixel/linear AA, split-pass atlas safety, BiDi/RTL, 17 built-in themes, SVG/PNG `IconThemeRenderer`, shared rich Markdown surface) with `MockRenderSurface` preserved for deterministic headless CI/tests |
| **Extension Host** | **`NodeExtHostProcess` + `RpcBridge` + `ext-host-js/`** | Per-window isolated framed stdio (`Content-Length` JSON/MsgPack & newline-JSON) Rust ↔ Node.js subprocess transport + `vscode.*` (`1.100.0`, 14 namespaces incl. `comments`) CommonJS & ESM shims, VS Code 1.74+ implicit activation, auto-restarting watchdog, SQLite Memento, and 10/10 live Open VSX `.vsix` gate |
| **IPC Protocol** | **`rustcode_protocols::codec`** | Bounded O(N) `Content-Length` framing (`64 KiB` header / `64 MiB` frame limits) shared across LSP, DAP, and Extension Host RPC |
| **Text Buffer & Unicode** | **AVL `PieceTable` + `unicode-segmentation` / `unicode-width` / `encoding_rs`** | Monotonic-revision piece table (zero per-keystroke/per-frame `to_string()` copies, cached `VisualLayout` Word Wrap & `max_line_width_cache` — 3,000× `long.rs` layout fix), CRLF split guard, typing undo coalescing, saved-version `is_dirty`, cross-file `WorkspaceUndoStack`, **43 `encoding_rs` encodings** + BOM-less UTF-16 & CJK `autoGuessEncoding`, and read-only binary/hex viewer fallback |
| **Syntax, Snippets & Diff** | **58 Core Languages (47 `.tmLanguage.json` Grammars + 14 Fast Lexers) + Incremental `tree-sitter` + 5 `/rust-anything` Editor Engines** | `/rust-anything`-verified `#![forbid(unsafe_code)]` engines (`tm_engine.rs` `1,390/1,390` vs `vscode-textmate@9.4.0`, `scope_matcher.rs` `3,233/3,233`, `language_config.rs` `2,303/2,303`, `snippets/engine.rs` `684/684`, `diff/engine.rs` `1,195/1,195`, `merge.rs` `601/601`) + live-wired `contributes.grammars`, filename detection, interactive `SnippetSession`, full Monaco multi-cursor/decorations/character Minimap/LSP Sticky Scroll, and editable word-level Diff Editor |
| **Search & Fuzzy** | **`ripgrep` (`ignore` + `grep-regex` + `grep-searcher`) + `nucleo-matcher`** | `.gitignore`-aware workspace search/replace with deep-merged `search.exclude`/`files.exclude`, multiline, Open Editors & dirty/untitled buffers, live `.code-search` Search Editor, LSP `workspace/symbol`, and scrollable multi-prefix QuickInput |
| **Language, Debug & Git** | **Spec-Compliant LSP 3.17, Full DAP + `js-debug`/CDP↔DAP Bridge & Full `GitCliBackend`** | Full LSP 3.17 (Server→Client requests, `didSave`/incremental `didChange`, auto-discovered servers + built-in offline TS/JS/HTML/CSS/JSON/Markdown/Emmet, Hierarchy/Refactor Preview/Problems), full DAP (`runInTerminal`/`startDebugging`, `compounds`/`inputs`, `ms-vscode.js-debug` + built-in Node Inspector CDP↔DAP bridge, Watch/all Breakpoints/Variables/Console/Disassembly/Memory), full Git (`push`/`pull`/`fetch`/`sync`/`clone`/rebase/hunk staging/multi-repo/Commit Graph/`GIT_ASKPASS`/Gutter Diff Peek), and editable 3-Way Merge Editor |
| **Terminal & WebViews** | **`portable-pty` + `alacritty_terminal` & `wry` (`desktop`)** | Live PTY + VT100/xterm emulation (with `environmentVariableCollection` & `Pseudoterminal` support) and OS system WebViews (`WebView2` / `WebKitGTK` / `WKWebView`), with headless test fallbacks *(full shell integration, TTY tasks, Jupyter Notebooks & hardened Webviews tracked in Phase 7)* |
| **Persistence & OS UX** | **`rusqlite` + 9 `/rust-anything` Gated Engines + `rfd` + `arboard` + `dirs`** | SQLite state/Memento (`state.db`), **9 `/rust-anything`-verified `#![forbid(unsafe_code)]` engines (`13,251/13,251` exact diff)** incl. `jsonc_edit.rs` (`1,373/1,373`), `context_key.rs` (`1,159/1,159`, 8.0× faster) & `keybindings/mod.rs` (`1,313/1,313`, 3.8× faster), multi-root `.code-workspace`, `ConfigurationFileWatcher` hot-reload, Enterprise Policies, OS Trash, dynamic native menus (macOS/Win/Linux), floating auxiliary OS windows, Windows 11 Snap Layouts, and OS config path resolution (`dirs::config_dir()/rustcode`) |
| **Remote Development** | **`rustcode-remote` + headless `rustcode-server`** | Multiplexed `Content-Length` + MessagePack tunnel over OpenSSH stdio, `docker exec`, TCP, or local `--stdio` |
| **Accessibility & I18n** | **`accesskit` + `accesskit_winit` (`desktop`), `sys-locale`** | `AccessibilityTree` → OS accessibility bridge (UIA / AT-SPI / NSAccessibility), IME composition, High Contrast themes, and `Localizer` |

---

## 📦 Workspace Crates & Structure

```text
vscode-in-rust/
├── crates/                     # 9 workspace crates (Cargo resolver = "2")
│   ├── rustcode-base/          # Layer 0: Disposables, Emitter/Event, CancellationToken, `/rust-anything` `context_key.rs` (1,159/1,159, 8.0× faster), 58-language `map_ext_to_lang_id`/`map_path_to_lang_id`
│   ├── rustcode-platform/      # Layer 1: Configuration (`/rust-anything` `jsonc_edit`, `[lang]` overrides, schema, Enterprise Policies, `ConfigurationFileWatcher`), Keybindings (`/rust-anything` resolver 1,313/1,313, 3.8× faster, `-command` unbind, scan codes, N-key chords), Commands, Themes (`/rust-anything` `scope_matcher`, 17 themes, 400+ tokens), SVG/PNG `IconThemeRenderer`, Rich Markdown, BiDi/RTL, FS/Watcher (`files.watcherExclude`, OS Trash, RFC 8089 URIs), Scene + WgpuRenderSurface, SQLite, Trust, Backups, Profiles, AccessKit, I18n
│   ├── rustcode-editor/        # Layer 2: Monotonic-revision AVL PieceTable, Coalesced Undo + WorkspaceUndoStack, Full Multi-Cursor/Selection, 43 Encodings + Hex Viewer, 5 `/rust-anything` Engines (`tm_engine`, `snippets/engine`, `language_config`, `diff/engine`, `merge`), 58 Core Languages / 47 TextMate Grammars, Incremental Tree-Sitter, LSP Folding, Cached Word Wrap, Character Minimap, LSP Sticky Scroll, Find/Replace, Editable Word-Level Diff, Decorations/Comments, EditorView
│   ├── rustcode-terminal/      # Terminal: PtyBackend (PortablePty / Headless), Local/Remote PTY spawners, alacritty_terminal VT grid, OSC 633 parser, split/tab manager
│   ├── rustcode-protocols/     # Layer 5: Bounded Content-Length codec, Spec-compliant LSP 3.17 + `BuiltinLanguageService` (TS/JS/HTML/CSS/JSON/Markdown/Emmet), Full DAP + `js-debug`/Node Inspector CDP↔DAP bridge, Full Git (`ops.rs`, `patch.rs`, remote/rebase/hunk/multi-repo)
│   ├── rustcode-remote/        # Layer 5: Multiplexed tunnel, headless `rustcode-server`, SSH/Dev-Container/TCP transports, RemoteClient, port forwarding
│   ├── rustcode-ext-host/      # Layer 4: Manifest loader (40 contribution points + `ExtensionContributionRegistry`), implicit 1.74+ activation, RpcBridge, NodeExtHostProcess + ExtHostSupervisor, 53 ProviderTypes, 21 domain managers, Open VSX marketplace & VSIX installer
│   ├── rustcode-workbench/     # Layer 3: Flexible `ViewPlacementRegistry` Chrome (Primary/Secondary Sidebar, Panel Top/Maximize, Centered/Zen/Auxiliary Windows), ActivityBar popups, Full Status Bar pickers, Multi-Root `.code-workspace` Explorer + Outline/Local History, Live `.code-search` Search, Scrollable QuickInput, Settings/Keybindings/Welcome/Notification Center, Hierarchy/RefactorPreview/Problems, Full Debug UI (Watch/Breakpoints/Console/Disassembly/Memory), Full Git/Commit Graph/Gutter Diff Peek, Editable 3-Way Merge Editor, Notebook/MarkdownPreview/Webview views
│   └── rustcode-app/           # Layer 6: CLI, multi-window `winit` desktop host (live Tokio UI runtime, AccessKit, physical scan codes, Zen fullscreen, floating auxiliary OS windows, Windows 11 Snap Layouts, dynamic native menus, `.code-workspace`/config hot-reload/AutoSave wiring), hardened SingleInstanceIpc, Tokio RuntimeLoop, CrashRecovery, Updater, VS Code Migration, benches & tests
├── ext-host-js/                # Runtime-only Node.js extension host (`rpc-bridge.js`, ESM + CJS), `vscode-api/` (14 namespaces incl. `comments`, `vscode 1.100.0`), `node-compat/` (9 compat modules)
├── resources/                  # 17 built-in themes, 47 `.tmLanguage.json` default grammars + `language-configurations.json`, per-OS keymaps, Codicon & Seti fonts, `vs-seti`/`vs-minimal` + SVG/PNG icon theme support, `de` lang pack, sample extension
├── packaging/                  # Windows (Inno Setup, WiX MSI), Linux (deb, rpm, AppImage, Flatpak), macOS (Info.plist, entitlements, CLI launcher)
├── scripts/                    # Live GUI test runner (`gui-test.js`), packaging (`package.{sh,ps1}`, `package-installers.{sh,ps1}`), build-size budget, keymap generation
├── tests/                      # Domain-organized test suites: `e2e/` (workspace Rust E2E crate), `js/` (Node 22 `node:test` suites), `gui/` (driver scripts & parity fixtures), `goldens/` (per-OS golden PNGs), `vsix-gate/` (Open VSX `.vsix` catalog)
├── docs/                       # Architecture, Extension Compatibility Matrix, Side-by-Side UX Parity Tracker, User/Author/Security/Release guides
└── rustcode-implementation-plan.md # Master v2.0 1:1 VS Code Parity & Extension Compatibility Plan & Tracker
```

---

## 🚦 v2.0 Roadmap — 1:1 VS Code Parity & Original Extension Compatibility

> **Current v2.0 Status: Phases 1–6 Complete (`M1.1`–`M6.3`); Phases 7–9 Remaining.**
> - **9 `/rust-anything` Gated `#![forbid(unsafe_code)]` Core Engines (`13,251/13,251` Exact Diff, 0 Dropped, 0 Loosened Flags):** Phase 1 `jsonc_edit.rs` (`1,373`), Phase 3 `scope_matcher.rs` (`3,233`), Phase 4 `tm_engine.rs` (`1,390`, 5/5 vs `vscode-textmate@9.4.0` + `vscode-oniguruma`), `snippets/engine.rs` (`684`), `language_config.rs` (`2,303`), `diff/engine.rs` (`1,195`), `merge.rs` (`601`), Phase 5 `context_key.rs` (`1,159`, 8.0× faster), and `keybindings/mod.rs` (`1,313`, 3.8× faster) — **8,645/8,645** across the 7 new Phase 4–6 engines.
> - **Final Certification (`main` @ `b6915d0`):** `cargo test --workspace` **1,221 passed, 0 failed, 2 ignored**; `--features desktop` **1,253 passed, 0 failed, 2 ignored**; `cargo clippy --all-targets -- -D warnings` **0 warnings** (default, `--features desktop`, and Linux `x86_64-unknown-linux-gnu`); JS extension host suite **PASS**; offline Open VSX `.vsix` gate **PASS** (`5 passed, 0 failed, 1 live ignored`); live GUI driver E2E **PASS** (incl. 2,000-line `long.rs` layout `192 ms` / drawing `130 ms`); live desktop `--smoke-screenshot` **PASS** (`1280×800`, `107,740` B, `107` distinct colors). *(Test suites were subsequently unified under `tests/{e2e,js,gui,goldens,vsix-gate}` and `scripts/gui-test.js`.)*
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
| **Phase 7** | **Integrated Terminal, Tasks, Testing, Notebooks & Webviews** | `M7.1` Automatic shell integration script injection (`bash`/`zsh`/`pwsh`/`fish`) + UI command decorations/sticky scroll/command nav/quick fixes/suggest; selection/copy/paste (`Ctrl+Shift+C`/`V`), Find (`Ctrl+F`), URL/`file:line`/OSC 8 hyperlinks, full Alt/F-key/DECCKM/mouse reporting (`vim`/`tmux`/`htop`), terminal profiles, tabs sidebar, resizable splits, editor-area terminals, theme ANSI palette, configurable scrollback, extension env vars, persistent sessions · `M7.2` Terminal-backed `tasks.json` (TTY/stdin/ANSI), `inputs`, auto-detected npm/cargo/tsc/gulp/grunt/jake tasks, pure compound & transitive `dependsOn`, `runOptions`, expanded problem matchers; Output Panel ANSI/log highlight/filter/wrap/copy/links; Testing tree collapse, per-test Run/Debug/Cancel, Continuous Run, Test Results panel, Test Peek diff, Code Coverage (`FileCoverage` + gutters) · `M7.3` Embedded `EditorView` cells in Notebooks, rendered Markdown/LaTeX/Mermaid, rich MIME outputs (`text/html`/PNG/SVG/JSON/ANSI/Jupyter + Renderer API), `attachments`, cell toolbar/D&D/outline/diff/debug; hardened `wry` Webviews (`Content-Type`, `--vscode-*` CSS vars, CSP, `retainContextWhenHidden`, `WebviewPanelSerializer`, `post_message` ready queue, fix Z-order overlay occlusion, fix headless UTF-8 panic) + Simple Browser & PDF Preview | `[ ]` Not Started |
| **Phase 8** | **Marketplace, Profiles, Remote Dev, CLI, Security, A11y & Packaging** | `M8.1` Native Rust HTTP/TLS client (`reqwest` + proxy), fix broken `cpptools` catalog entry, pagination, `RECOMMENDED` section, missing `@` tags, version rollback, workspace enable/disable, UI pack/dep installs, automatic `apply_updates`, Extension Bisect, live CPU profiler, PNG icons, VSIX signature verification; fix `ProfileManager` (preserve defaults, wire extensions/`globalState`, reload edited files, snippets/tasks/per-window profiles, `.code-profile` parity); SQLite WAL + `busy_timeout` · `M8.2` **Remote - WSL** (`wsl+`), interactive SSH auth, cross-OS/arch `rustcode-server` download + Windows SSH remotes + `ControlMaster` + `Match`; Dev Containers `dockerComposeFile`, Features, `customizations.vscode.{extensions,settings}`, dotfiles, `portsAttributes`, Rebuild Container; TLS + CSPRNG tokens on `--listen`, JSON-aware LSP URI translation, async `RemoteWorkspaceFs`, cross-platform port auto-detection, dual UI+Workspace ext host + remote extension install · `M8.3` Full `code` CLI (`-d`/`--diff`, `-m`/`--merge`, `-a`/`--add`, `--remove`, `-w`/`--wait`, `-` stdin, `-v`, `--profile`, `--transient`, extension CLI flags, `--verbose`/`--log`/`-s`, `--locate-shell-integration-path`, `serve-web`); real portable `data/` mode; OS URL protocol handlers (`rustcode://`); symbolicated out-of-process crash dumps; fix macOS `.app` self-update, per-file deltas, `insiders` feed, Windows cleanup, Flatpak manifest; hardened Workspace Trust & native Keychain/Secret-Service secrets; full Accessibility (ARIA, per-char `TextRun` bounds, Audio Cues, Accessible View, Screen Reader mode) & VS Code Marketplace language-pack I18n | `[ ]` Not Started |
| **Phase 9** | **v2.0 1:1 Parity Certification, Top-50 `.vsix` & Golden Suite** | `M9.1` Automated CI harness running **50 real unmodified `.vsix` extensions** across all categories in the live desktop app + Node ext host on Windows, Linux, and macOS · `M9.2` Committed per-OS live-swapchain golden screenshots (`≤ 0.1%` pixel tolerance), 100% keymap & `when`-clause parity against full VS Code defaults, and real GPU 120 FPS / cold-start / RSS / 100 MiB / `< 80 MB` binary budgets enforced on every push | `[ ]` Not Started |

### Explicitly Out of Scope (v2.0)

- **AI, Chat, Agents & MCP:** GitHub Copilot, Inline Completions / Ghost Text, Chat Panel, Inline Chat (`Ctrl+I`), Agent Mode, Agent Sessions (`--agents`, `chat`, `agent` CLI subcommands), `vscode.lm`, `vscode.chat`, and Model Context Protocol (`mcp.json`, `--add-mcp`, `contributes.mcpServerDefinitionProviders`).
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

# Custom user-data/extensions directories & extension isolation
rustcode --user-data-dir /path/to/data --extensions-dir /path/to/exts --disable-extensions ./workspace

# Remote development (SSH host, dev container, direct TCP server, display language)
rustcode --remote ssh-remote+build-box /home/me/project
rustcode --folder-uri vscode-remote://ssh-remote+me@build-box:2222/srv/app
rustcode --remote tcp+127.0.0.1:8000
rustcode --locale de ./workspace

# Headless remote server
rustcode-server --stdio
rustcode-server --listen 0.0.0.0:8000 --connection-token-file ~/.rustcode-server/token
```

**Currently Supported CLI Options ([cli.rs](crates/rustcode-app/src/cli.rs)):**
- `[PATH...]`: Open workspace folders, `.code-workspace` files, or source files (launches Desktop GUI when built with `--features desktop`, unless `--headless` is set).
- `--headless` / `--gui`: Force headless bootstrap or explicit desktop GUI launch.
- `-n, --new-window` / `-r, --reuse-window`: Force new desktop window or reuse active window via `SingleInstanceIpc`.
- `-g, --goto <FILE:LINE[:COL]>`: Open a file at a 1-based line and optional column.
- `--user-data-dir <DIR>` / `--extensions-dir <DIR>`: Override `dirs::config_dir()/rustcode` user data or extensions paths.
- `--disable-extensions`: Disable extension scanning and activation.
- `--remote <AUTHORITY>` / `--folder-uri <URI>`: Open a remote authority (`ssh-remote+`, `dev-container+`, `attached-container+`, `tcp+`, `local-server`) or `vscode-remote://` folder URI.
- `--locale <LOCALE>`: Display language override.
- `--smoke-screenshot <PNG>` / `--smoke-frames <N>` / `--test-driver <SCRIPT.json>`: Automated GUI smoke and scripted driver options.
- `--import-vscode [--from <SOURCE>] [--dry-run]`: Import settings, keybindings, snippets, and extension lists from VS Code, Insiders, VSCodium, or portable installs.
- `-V, --version` / `-h, --help`: Print version or usage. *(Additional VS Code CLI flags such as `-d`/`--diff`, `-m`/`--merge`, `-w`/`--wait`, `-` stdin, `--profile`, and extension management flags are tracked in v2.0 Phase 8 M8.3.)*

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

# 4. Live desktop GUI driver E2E + Rust golden PNG assertions (auto-wraps xvfb-run on Linux)
node scripts/gui-test.js                 # or: npm run test:gui (--syntax-check for fast check)

# Strict lints (warnings as errors via .cargo/config.toml aliases)
cargo lint                               # clippy --workspace --all-targets --features desktop -- -D warnings
cargo lint-headless                      # clippy --workspace --all-targets -- -D warnings

# Optional live-network Open VSX real .vsix gate (catalog in tests/vsix-gate/catalog.json)
cargo test -p rustcode-ext-host --test integration vsix_gate:: -- --ignored --nocapture

# Canonical performance & soak benchmarks
cargo bench -j 2 -p rustcode-app --bench perf_budgets
cargo bench -j 2 -p rustcode-app --bench soak
cargo bench -j 2 -p rustcode-editor --bench editor_perf

# Distribution bundles & native installers
./scripts/package.sh --build --desktop --jobs 2
pwsh -File ./scripts/package.ps1 -Build -Desktop -Jobs 2
./scripts/package-installers.sh
pwsh -File ./scripts/package-installers.ps1
```

> **CI Workflows:** `.github/workflows/ci.yml` runs fast Linux checks (headless `clippy`, `node --test "tests/js/**/*.test.js"`, `gui-test.js --syntax-check`) and 3-OS desktop `clippy`, `cargo test --workspace --features desktop`, and `node scripts/gui-test.js` on every push/PR to `main`, plus 3-OS release desktop packaging (including the universal `arm64`+`x86_64` macOS DMG) and `--smoke-screenshot` checks on `main` pushes, manual dispatch, and PRs labeled `release-build`. Nightly and manual full verification (including headless Linux tests, Intel macOS cross-clippy, benchmarks, native installers, build-size gate, and full GUI goldens) runs in `.github/workflows/full-tests.yml`, and tagged releases run via `.github/workflows/release.yml`.

---

## 📄 License

MIT OR Apache-2.0
