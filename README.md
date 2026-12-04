# RustCode (vscode-in-rust)

> [!NOTE]
> ⚡ **Vibe Coded Repository**: This repository and its entire codebase are **100% vibe coded** with autonomous AI agent workflows. Pure vibes, modern Rust, and blazing-fast performance.

A ground-up, high-performance Rust rewrite of Visual Studio Code. **RustCode** aims to deliver a **1:1 Visual Studio Code experience in Rust with original, unmodified VS Code extension compatibility**, while avoiding Electron/Chromium overhead through a native GPU scene-graph architecture.

RustCode's **v1.0 foundation** is complete (see [CHANGELOG.md](CHANGELOG.md) for historical v1.0 release notes) and now serves as the baseline for the **v2.0 1:1 VS Code Parity & Original Extension Compatibility** roadmap below. Start with the [User Guide](docs/user-guide.md); extension authors should read [Writing Extensions for RustCode](docs/extension-authors.md). See also the [Master Implementation Plan](rustcode-implementation-plan.md), [Extension Compatibility Matrix](docs/extension-compat-matrix.md), [Side-by-Side UX Parity Tracker](docs/ux-audit.md), [Architecture](docs/architecture.md), [Security](docs/security.md), and [Release Process](docs/release.md).

---

## 🎯 Vision & Performance Budgets

- **1:1 VS Code Experience**: VS Code-compatible settings (`settings.json` JSONC + visual Settings UI), keybindings (`keybindings.json` + multi-chord + `when` clauses), themes, icons, command palette, editor/Monaco workflows, LSP/DAP/Git/Terminal/Remote workflows, and workbench layout.
- **Original Extension Compatibility**: Run unmodified JS/TS VS Code `.vsix` extensions in a Node.js extension host (`NodeExtHostProcess` + `ext-host-js/vscode-api/`) with Open VSX as the default registry and full local `.vsix` support.
- **Lightweight & Fast** (performance budgets targeted and tracked via `perf_budgets.rs`, `soak.rs`, `editor_latency.rs`, `large_file.rs`, and `scripts/package.{sh,ps1}`):

| Metric | Electron VS Code | RustCode Target Budget | Notes |
|---|---|---|---|
| **Cold Start** | 2–5 s | **< 500 ms** p95 | Headless pipeline + desktop startup (`perf_budgets.rs`) |
| **Idle RAM (empty window)** | 300–400 MB | **< 120 MB** RSS | Real OS RSS via `current_rss_bytes()` |
| **Active RAM & Soak Stability** | 600–1200 MB | **< 350 MB** RSS (20 mixed files) · soak growth **≤ max(32 MB, 15%)** | 20 open files (50–200 KB) & 2,000-cycle `soak.rs` |
| **Keystroke Latency** | 5–20 ms | **< 3 ms** p95 | Edit + full workbench frame (`editor_latency.rs`) |
| **Open 1 MB File** | 100–300 ms | **< 50 ms** p95 | Disk read → ready → first render (`perf_budgets.rs`) |
| **Workspace Search (100K files)** | 2–10 s | **< 1 s** p95 | Parallel `ignore::WalkBuilder::build_parallel()` + `grep-searcher` |
| **Frame Pacing / 100 MiB Scroll** | 60 FPS | **< 8.33 ms** p95 (120 FPS) | 1920×1080 & virtualized 100 MiB (`large_file.rs`, real GPU gate in Phase 9) |
| **Release Binary Size (`rustcode`)** | ~300 MB | **< 80 MB** (`RUSTCODE_BINARY_BUDGET_MB`) | Enforced in `scripts/package.sh` & `scripts/package.ps1` |

---

## 🏗️ Architecture

| Component | Stack | Role |
|---|---|---|
| **GUI / Presentation** | **`winit` + `wgpu` + `cosmic-text` + `resvg`/`tiny-skia` + `unicode-bidi`** (`RenderSurface`, `desktop` feature) | Native GPU scene-graph rendering (raster `Image`, SVG, SDF wavy/dashed paths, 2D transforms, subpixel/linear AA, split-pass atlas safety, BiDi/RTL, 17 built-in themes, SVG/PNG `IconThemeRenderer`, shared rich Markdown surface) with `MockRenderSurface` preserved for deterministic headless CI/tests |
| **Extension Host** | **`NodeExtHostProcess` + `RpcBridge` + `ext-host-js/`** | Per-window isolated framed stdio (`Content-Length` JSON/MsgPack & newline-JSON) Rust ↔ Node.js subprocess transport + `vscode.*` (`1.100.0`, 14 namespaces incl. `comments`) CommonJS & ESM shims, VS Code 1.74+ implicit activation, auto-restarting watchdog, SQLite Memento, and 10/10 live Open VSX `.vsix` gate |
| **IPC Protocol** | **`rustcode_protocols::codec`** | Bounded O(N) `Content-Length` framing (`64 KiB` header / `64 MiB` frame limits) shared across LSP, DAP, and Extension Host RPC |
| **Text Buffer & Unicode** | **AVL `PieceTable` + `unicode-segmentation` / `unicode-width` / `encoding_rs`** | Piece table with undo/redo, grapheme cursoring, display column widths, and multi-encoding support |
| **Syntax Highlighting** | **TextMate `.tmLanguage` + `scope_matcher.rs` + `tree-sitter` (`desktop`) + 14 Built-in Lexers** | Pure-Rust tokenizers + `tree-sitter` incremental parsers + live-wired `contributes.grammars` & `/rust-anything`-verified TextMate/semantic scope matcher (`3233/3233` vs `vscode-textmate`; full TextMate grammar engine & 45+ core grammars tracked in v2.0 Phase 4) |
| **Search & Fuzzy** | **`ripgrep` (`ignore` + `grep-regex` + `grep-searcher`) + `nucleo-matcher`** | `.gitignore`-aware workspace search/replace and fuzzy matching |
| **Language, Debug & Git** | **LSP 3.17, DAP (`launch.json`) & `GitCliBackend`** | Language server client, debug adapter client, `git` CLI SCM backend, and Myers diff / 3-way merge models |
| **Terminal & WebViews** | **`portable-pty` + `alacritty_terminal` & `wry` (`desktop`)** | Live PTY + VT100/xterm emulation (with `environmentVariableCollection` & `Pseudoterminal` support) and OS system WebViews (`WebView2` / `WebKitGTK` / `WKWebView`), with headless test fallbacks |
| **Persistence & OS UX** | **`rusqlite` + `jsonc_edit.rs` + `rfd` + `arboard` + `dirs`** | SQLite state/Memento persistence (`state.db`), `/rust-anything`-verified comment-preserving JSONC editing (`1373/1373` vs `jsonc-parser@3.3.1`), native dialogs, OS clipboard, and OS config path resolution (`dirs::config_dir()/rustcode`) |
| **Remote Development** | **`rustcode-remote` + headless `rustcode-server`** | Multiplexed `Content-Length` + MessagePack tunnel over OpenSSH stdio, `docker exec`, TCP, or local `--stdio` |
| **Accessibility & I18n** | **`accesskit` + `accesskit_winit` (`desktop`), `sys-locale`** | `AccessibilityTree` → OS accessibility bridge (UIA / AT-SPI / NSAccessibility), IME composition, High Contrast themes, and `Localizer` |

---

## 📦 Workspace Crates & Structure

```text
vscode-in-rust/
├── crates/                     # 9 workspace crates (Cargo resolver = "2")
│   ├── rustcode-base/          # Layer 0: Disposables, Emitter/Event, CancellationToken, `when`-clause parser, `map_ext_to_lang_id`
│   ├── rustcode-platform/      # Layer 1: Configuration (`/rust-anything` `jsonc_edit`), Keybindings, Commands, Themes (`/rust-anything` `scope_matcher`, 17 themes, 400+ tokens), SVG/PNG `IconThemeRenderer`, Rich Markdown, BiDi/RTL, FS/Watcher, Scene + WgpuRenderSurface, SQLite, Trust, Backups, Profiles, AccessKit, I18n
│   ├── rustcode-editor/        # Layer 2: AVL PieceTable, Undo/Redo, Cursor/Selection, Encodings, Snippets, LanguageConfig, Syntax, Folding, Find/Replace, Diff, Merge, Decorations/Comments, EditorView
│   ├── rustcode-terminal/      # Terminal: PtyBackend (PortablePty / Headless), Local/Remote PTY spawners, alacritty_terminal VT grid, OSC 633 parser, split/tab manager
│   ├── rustcode-protocols/     # Layer 5: Bounded Content-Length codec, LSP 3.17 client/manager, DAP client + launch.json, GitBackend / GitCliBackend
│   ├── rustcode-remote/        # Layer 5: Multiplexed tunnel, headless `rustcode-server`, SSH/Dev-Container/TCP transports, RemoteClient, port forwarding
│   ├── rustcode-ext-host/      # Layer 4: Manifest loader (40 contribution points + `ExtensionContributionRegistry`), implicit 1.74+ activation, RpcBridge, NodeExtHostProcess + ExtHostSupervisor, 53 ProviderTypes, 21 domain managers, Open VSX marketplace & VSIX installer
│   ├── rustcode-workbench/     # Layer 3: Chrome, ActivityBar, Explorer, Search, SCM, Debug, Extensions, Testing, Remote, EditorGrid, Panels, Settings/Keybindings/Welcome/Trust/Merge/Notebook/MarkdownPreview/Webview views
│   └── rustcode-app/           # Layer 6: CLI, multi-window `winit` desktop host (live Tokio UI runtime + AccessKit), hardened SingleInstanceIpc, Tokio RuntimeLoop, CrashRecovery, Updater, VS Code Migration, benches & tests
├── ext-host-js/                # Node.js extension host entry (`rpc-bridge.js`, ESM + CJS), `vscode-api/` (14 namespaces incl. `comments`, `vscode 1.100.0`), `node-compat/` (9 test/compat modules), `test.js`
├── resources/                  # 17 built-in themes (Dark/Light Modern, Dark/Light+, Dark/Light VS, Monokai/Dimmed, Solarized Dark/Light, Abyss, Kimbie Dark, Quiet Light, Red, Tomorrow Night Blue, HC Black/Light), per-OS keymaps, Codicon & Seti fonts, `vs-seti` + SVG/PNG icon theme support, `de` lang pack, sample extension
├── packaging/                  # Windows (Inno Setup, WiX MSI), Linux (deb, rpm, AppImage, Flatpak), macOS (Info.plist, entitlements, CLI launcher)
├── scripts/                    # Packaging (`package.{sh,ps1}`, `package-installers.{sh,ps1}`), build-size budget, keymap generation
├── tests/                      # Phase 2 real unmodified Open VSX `.vsix` gate (`phase2-vsix-gate/`) + standalone E2E harnesses (`phase7-e2e` .. `phase13-e2e`, `phase10-ext-compat`)
├── docs/                       # Architecture, Extension Compatibility Matrix, Side-by-Side UX Parity Tracker, User/Author/Security/Release guides
└── rustcode-implementation-plan.md # Master v2.0 1:1 VS Code Parity & Extension Compatibility Plan & Tracker
```

---

## 🚦 v2.0 Roadmap — 1:1 VS Code Parity & Original Extension Compatibility

> **v1.0 Baseline:** Historical v1.0 milestones (original scaffold through Phase 13) are archived in [CHANGELOG.md](CHANGELOG.md). All v1.0 trackers have been cleared and replaced by the code-verified **v2.0 Phases 1–9** below.
>
> **Porting Strategy (`/rust-anything` Recommended):** When porting standalone pure-logic TypeScript algorithms from upstream VS Code (such as TextMate scope specificity, `when`-clause evaluation, comment-preserving JSONC edits, snippet transforms, keybinding precedence/scan-code resolution, or diff/merge logic), using **`/rust-anything`** is recommended to record upstream VS Code behavior and verify the Rust port with `record`, `diff`, and `gate`.
>
> **Master Tracker:** See [rustcode-implementation-plan.md](rustcode-implementation-plan.md) for full milestone checklists, file-level scope, and exit criteria; see [docs/extension-compat-matrix.md](docs/extension-compat-matrix.md) and [docs/ux-audit.md](docs/ux-audit.md) for API and UX parity tracking.

| Phase | Goal | Milestones | Status |
|---|---|---|---|
| **Phase 1** | **Production Wiring, Critical Fixes & Automated CI Gate** | `M1.1` Enter Tokio runtime on desktop UI thread (unblocking 30 LSP/DAP/TreeView sites) + wire real `PortablePtyBackend`/`RemotePtySpawner` into live terminals · `M1.2` Fix AltGr/Option typing, normal-launch `opts.gui` restore/trust/migration gate, multi-window command isolation & secondary-window persistence, IPC CWD · `M1.3` Flush Settings UI to disk, comment-preserving JSONC writes (`/rust-anything` `jsonc_edit.rs`, 1373/1373), fix 9 dead menu/keymap commands, 19 unregistered commands, 4 shadowed macOS bindings, close-only `Ctrl+Shift+U` & canonical command IDs · `M1.4` Live desktop `accesskit` updates, automated push/PR tests + clippy + Linux CI in `ci.yml`, fix `full-tests.yml` headless installers & `release.yml` macOS artifact collision | `[x]` Complete |
| **Phase 2** | **Original VS Code Extension Host & Core `vscode.*` API** | `M2.1` VS Code 1.74+ implicit activation + all `on*` activation events, first-run `onCommand` re-execution, ESM `import()`, `deactivate()`, per-window host isolation, `inspect_node_runtime`, auto-restarting watchdog, `RUSTCODE_L10N_BUNDLE` · `M2.2` Wire 5 disconnected Rust managers (`scm`, `debug`, `tasks`, `auth`, `vfs`), enable prod `await_responses`, pass real `TextDocumentProxy` + `CancellationToken` to providers, real `Uri` objects, `executeCommand` args/returns, persisted `globalState`/`workspaceState`, proper `storageUri` dirs, `environmentVariableCollection` -> PTY · `M2.3` Implement missing core `vscode.*` APIs (`vscode 1.100.0`, `withProgress`, file dialogs, `createQuickPick`/`InputBox`, `createTextEditorDecorationType`/`setDecorations`, `createFileSystemWatcher`, `onWillSaveTextDocument`, `on*Files`, `registerTextEditorCommand`, `tabGroups`, `activeColorTheme`, missing `languages.*` providers & `getDiagnostics`, `vscode.comments`, `Uri.{joinPath,with,isUri}`, `WorkspaceEdit` file ops) · `M2.4` Wire parsed-only contributions (`grammars`, `keybindings`, `debuggers`, `taskDefinitions`, `authentication`, `jsonValidation`, full `configuration` schemas, `languages` extensions/aliases) + 19 new core contributions + real unmodified `.vsix` gate (10/10 Open VSX PASS) | `[x]` Complete |
| **Phase 3** | **GPU Renderer, Full Themes, SVG File Icons & Rich Markdown** | `M3.1` `Scene` raster `Image` + SVG rasterizer (`resvg`/`tiny-skia`) + vector wavy/dashed paths + `strikethrough`/`overline` + 2D transforms (`~spin` Codicons) + dynamic clear color; fix mid-frame glyph atlas overflow, CSS font-family fallback chain, shaping `line_height`/`tab_size`, BiDi/RTL caret & hit-testing, linear/LCD AA · `M3.2` Theme `include` inheritance, full `dark_plus`/`light_plus` + 17 VS Code built-in themes, `semanticTokenColors`, `editor.tokenColorCustomizations`, spec-compliant TextMate scope specificity (`/rust-anything` `scope_matcher.rs`, 3233/3233) + `fontStyle`, expand `theme_style.rs` (137 → 400+ workbench/editor/terminal ANSI/diff/git/bracket/hover tokens), Linux HC detection · `M3.3` Full `IconThemeRenderer` (SVG/PNG icons for Material Icon Theme / VSCode Icons, folder/open/light/HC icons) + `ProductIconTheme` fonts + shared rich formatted Markdown renderer | `[x]` Complete |
| **Phase 4** | **Monaco 1:1 Text Buffer, Syntax, Snippets & Diff Editor** | `M4.1` Eliminate per-keystroke/per-frame full-buffer `to_string()` copies & incremental `tree-sitter` edits; `maxTokenizationLineLength` + 20 MB/300k thresholds; CRLF split guard, majority EOL, converting `set_eol`, CRLF Enter; typing undo coalescing, saved-version `is_dirty` reset, workspace undo; 40+ `encoding_rs` encodings + `save_async` encoding fix + hex view; `AutoSave` default `off` & `unregister` · `M4.2` Word/subword nav & delete (`Ctrl+Left/Right/Backspace/Delete`), `PageUp/Down`, `Ctrl+Home/End`, smart `Home`, `Ctrl+L`, `Ctrl+Enter`, `Ctrl+Shift+\`, arrow selection collapse, drag-drop text, linked editing, auto-indent/outdent, `trimTrailingWhitespace`/`insertFinalNewline`, Join/Sort/Case/Transpose/Overtype, `cursorRedo`, full multi-cursor & visual-column select, Git gutter bars, Quick Fix lightbulbs, Overview Ruler, indent guides, occurrence highlights, whitespace/rulers/relative line numbers · `M4.3` Spec-compliant TextMate engine (capture `patterns`, external includes, injections, trailing `\n`, `\G`, Oniguruma parity, scope stack, `fontStyle`, scanner cache) + 45+ core grammars & filename detection (`Dockerfile`/`Makefile`/`.env`, `jsx`/`tsx`/`jsonc`/`scss`/`less`); wire `SnippetRegistry`/`SnippetSession` + full `language-configuration.json` · `M4.4` Full Find/Replace, LSP `foldingRange`/Fold Levels, visual-row Word Wrap + `wrappingIndent` + cached layout, character Minimap, LSP/AST Sticky Scroll, lifetime-safe Brackets, fixed Inlay Hints/CodeLens/Signature Help/Autocomplete/Peek/Rename, and **editable** word-level Diff Editor | `[ ]` Not Started |
| **Phase 5** | **Workbench Chrome, Multi-Root, Search, Settings & Keymaps** | `M5.1` `sideBar.location`, `activityBar.location`, draggable views across Primary/Secondary Sidebar (removing Outline/Hierarchy hardcode) & Panel, Panel Top + Maximize, Manage & Accounts menus, full Status Bar (`Ln, Col`, Spaces/Tabs, Encoding, EOL, Language Mode, Bell, Git Sync), pinned/multi-select/wrap/middle-click/scrollable tabs, clickable Breadcrumb pickers, Centered Layout, full `zenMode.*`, floating windows, full menus & Win11 Snap Layouts · `M5.2` Multi-root `.code-workspace` load/save/folders/settings; `files.exclude` & `files.watcherExclude` (debounced + polling); OS Trash (`files.enableTrash`); symlink/perm-preserving atomic writes; RFC 8089 `path_to_file_uri`; Explorer filter, diagnostic decorations, `autoReveal`, `sortOrder`, symlinks, multi-select, inline row CRUD, Explorer Outline, Local History Timeline, TreeView checkboxes/welcome views · `M5.3` Search (`search.exclude`, multiline, Open Editors + dirty buffers, context lines, history, live `.code-search`, LSP `workspace/symbol`); scrollable QuickInput + full prefixes/highlights/groups/steps; Config/Settings UI (`[lang]` overrides, schema validation, disk hot-reload, key-level merge, Policy/ADMX, extension settings, scope tabs, `@` filters); Keybindings (`-command` unbind, `args` dispatch, scan codes, N-key chords, fail-closed `when`, full `ContextKeyExpr`, Record-Keys UI); full Context Menus + submenus; Notification Center drawer; Welcome Walkthroughs | `[ ]` Not Started |
| **Phase 6** | **Spec-Compliant LSP 3.17, Full DAP/`js-debug`, Git & Merge** | `M6.1` Fix LSP Server→Client request `id` collision & handle server requests (`workspace/configuration`, `client/registerCapability`, `workDoneProgress`, `applyEdit`, `*/refresh`), fix `LocationLink` & integer `CodeActionTriggerKind`, implement `didSave`/incremental `didChange`/`$/cancelRequest`/`$/progress`/remaining LSP 3.17 methods + stderr Output logs + bundled TS/JS/HTML/CSS/JSON/Markdown/Emmet features; multi-level Hierarchy, diff Refactor Preview, interactive Problems panel · `M6.2` DAP reverse requests (`runInTerminal`, `startDebugging`), `preLaunchTask`/`postDebugTask`, `compounds`, `inputs`, full `${...}` vars, bundled/integrated `js-debug`, Watch expressions, conditional/logpoint/function/exception/data/inline breakpoints, lazy editable Variables, multi-thread Call Stack, scrollable/interactive Debug Console, hover/inline debug values, Disassembly/Memory · `M6.3` Full Git (`push`, `pull`, `fetch`, `sync`, `publish`, `clone`, remotes, `GIT_ASKPASS`, `--amend`/`--signoff`/GPG/Undo, `merge`/`rebase`/`cherry-pick`/`revert`/`reset`, hunk/line staging, confirmed discard, multi-repo, submodules/worktrees, Commit Graph, multi-line commit box, gutter diff peek) & **editable** 3-Way Merge Editor (Result `EditorView`, Base pane toggle, combination checkboxes, handled counter) | `[ ]` Not Started |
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
node tests/phase13-e2e/runner.js --tier all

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
- `[PATH...]`: Open workspace folders or files (launches Desktop GUI when built with `--features desktop`, unless `--headless` is set).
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

> **Linux Desktop System Dependencies (Ubuntu/Debian):** Building with `--features desktop` on Linux requires `pkg-config`, `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `libxdo-dev`, `libasound2-dev`, `libxkbcommon-dev`, `libxkbcommon-x11-dev`, and `libssl-dev`.

---

## 🧪 Building, Testing, CI & Packaging

```bash
# Share root target dir across standalone E2E harnesses to minimize build size
export CARGO_TARGET_DIR="$PWD/target"   # PowerShell: $env:CARGO_TARGET_DIR = "$PWD\target"
cargo check -j 2 --workspace --all-targets

# Run all workspace unit & integration tests (default headless & desktop feature)
cargo test -j 2 --workspace
cargo test -j 2 --workspace --features desktop

# Extension host Rust compatibility suites, JavaScript suite & real unmodified .vsix gate
cargo test -j 2 -p rustcode-ext-host --test compat_suite
cargo test -j 2 -p rustcode-ext-host --test phase2_exthost_suite
cargo test -j 2 -p rustcode-ext-host --features desktop --test phase2_exthost_suite
cargo test -j 2 -p rustcode-ext-host --test real_vsix_gate
node ext-host-js/test.js
node tests/phase2-vsix-gate/runner.js --offline
node tests/phase2-vsix-gate/runner.js --live

# Standalone E2E suites
node tests/phase7-e2e/runner.js --tier all
node tests/phase8-e2e/runner.js --tier all
node tests/phase9-e2e/runner.js --tier all
node tests/phase10-ext-compat/runner.js --tier all
node tests/phase11-e2e/runner.js --tier all
node tests/phase12-e2e/runner.js --tier all
node tests/phase13-e2e/runner.js --tier 1

# Lint (warnings as errors)
cargo clippy -j 2 --workspace --all-targets -- -D warnings
cargo clippy -j 2 --workspace --all-targets --features desktop -- -D warnings
cargo clippy -j 2 --target x86_64-unknown-linux-gnu --workspace --all-targets -- -D warnings

# Performance & soak benchmarks
cargo bench -j 2 -p rustcode-app --bench perf_budgets
cargo bench -j 2 -p rustcode-app --bench soak
cargo bench -j 2 -p rustcode-editor --bench editor_latency
cargo bench -j 2 -p rustcode-editor --bench large_file

# Distribution bundles & native installers
./scripts/package.sh --build --desktop --jobs 2
pwsh -File ./scripts/package.ps1 -Build -Desktop -Jobs 2
./scripts/package-installers.sh
pwsh -File ./scripts/package-installers.ps1
```

> **CI Workflows:** `.github/workflows/ci.yml` automatically runs workspace tests (default + `--features desktop`), `node ext-host-js/test.js`, keymap parity (`tier1_keymap_parity.test.js`), `cargo clippy -D warnings` (default + desktop), and Linux/Windows/macOS desktop builds + GUI smoke screenshots on every push/PR to `main`. Extended E2E suites, benchmarks, and native installers run in `.github/workflows/full-tests.yml`, and tagged releases run via `.github/workflows/release.yml`.

---

## 📄 License

MIT OR Apache-2.0
