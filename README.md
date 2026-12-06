# RustCode (vscode-in-rust)

> [!NOTE]
> ⚡ **Vibe Coded Repository**: This repository and its entire codebase are **100% vibe coded** with autonomous AI agent workflows. Pure vibes, modern Rust, and blazing-fast performance.

A ground-up, high-performance Rust rewrite of Visual Studio Code. **RustCode** aims to deliver a **1:1 Visual Studio Code experience in Rust with original, unmodified VS Code extension compatibility**, while avoiding Electron/Chromium overhead through a native GPU scene-graph architecture.

**Current release: `v2.0.0`** — see [CHANGELOG.md](CHANGELOG.md) for release notes (including archived v1.0 history). Start with the [User Guide](docs/user-guide.md); extension authors should read [Writing Extensions for RustCode](docs/extension-authors.md). See also [Architecture](docs/architecture.md), the [Extension Compatibility Matrix](docs/extension-compat-matrix.md), the [UX Parity Audit](docs/ux-audit.md), [Security](docs/security.md), and the [Release Process](docs/release.md).

---

## 🎯 Vision & Performance Budgets

- **1:1 VS Code Experience**: VS Code-compatible settings (`settings.json` JSONC + visual Settings UI), keybindings (`keybindings.json` + multi-chord + `when` clauses), 17 built-in themes, SVG/PNG file icons, command palette, editor/Monaco workflows, LSP/DAP/Git/Terminal/Remote workflows, and flexible workbench layout.
- **Original Extension Compatibility**: Run unmodified JS/TS VS Code `.vsix` extensions in a Node.js extension host (`NodeExtHostProcess` + `ext-host-js/vscode-api/`, `vscode 1.100.0`) with Open VSX as the default registry, full local `.vsix` support, and **48/50 (96.0%) live Top-50 Open VSX `.vsix` compatibility** across Linux, macOS, and Windows.
- **Lightweight & Fast** (**24/24 release budgets PASS at `scale = 1.0`** via `perf_budgets.rs`, `soak.rs`, `editor_perf.rs`, and `scripts/package.{sh,ps1}`):

| Metric | Electron VS Code | RustCode Target Budget | Verified `v2.0.0` Release | Notes |
|---|---|---|---|---|
| **Cold Start** | 2–5 s | **< 500 ms** p95 | **`14.73 ms`** pipeline · **`60.37 ms`** binary | Headless pipeline & real binary `--headless` (`perf_budgets.rs`) |
| **Idle RAM (empty window)** | 300–400 MB | **< 120 MB** RSS | **`25.55 MB`** RSS | Real OS RSS via `current_rss_bytes()` |
| **Active RAM & Soak Stability** | 600–1200 MB | **< 350 MB** RSS · soak **≤ 32 MB** | **`73.91 MB`** (20 files) · **`73.03 MB`** (100K-line) · **`0.0` leaks / `0.16 MB`** | 20 open files (50–200 KB), 100K-line stress & `soak.rs` Q1 → Q4 |
| **Keystroke Latency** | 5–20 ms | **< 3 ms** p95 | **`2.36 ms`** edit+frame · **`0.060 µs`** seq typing | Full workbench edit+frame (`perf_budgets.rs`) & buffer (`editor_perf.rs`) |
| **Open 1 MB File** | 100–300 ms | **< 50 ms** p95 | **`34.39 ms`** p95 | Disk read → ready → first render (`perf_budgets.rs`) |
| **Workspace Search (100K files)** | 2–10 s | **< 1 s** p95 | **`299.20 ms`** p95 | Parallel `ignore::WalkBuilder::build_parallel()` + `grep-searcher` |
| **Frame Pacing / 100 MiB Scroll** | 60 FPS | **< 8.33 ms** p95 (120 FPS) | **`1.40 ms`** 1080p · **`1.65 ms`** 200 KB · **`4.49 ms`** large-file · **`4.50 ms`** 100 MiB | Enforced in CI `perf-budgets` (`perf_budgets.rs` + `editor_perf.rs`) |
| **Release Binary Size (`rustcode`)** | ~300 MB | **< 80 MB** (`RUSTCODE_BINARY_BUDGET_MB`) | **`28.17 MB`** | Enforced in `perf-budgets` and `scripts/package.{sh,ps1}` |

### Explicitly Out of Scope

- **AI, Chat, Agents & MCP:** GitHub Copilot, Inline Completions / Ghost Text, Chat Panel, Inline Chat (`Ctrl+I`), Agent Mode, Agent Sessions (`--agents`, `chat`, `agent` CLI subcommands), `vscode.lm` *(only a documented inert `lm.registerTool` no-op `Disposable` shim is exposed so non-AI extensions such as `vadimcn.vscode-lldb` do not crash on startup)*, `vscode.chat`, and Model Context Protocol (`mcp.json`, `--add-mcp`, `contributes.mcpServerDefinitionProviders`).
- **Proprietary Microsoft Services:** Direct Visual Studio Marketplace API integration (Open VSX is the default legal registry alongside local `.vsix` and configurable `extensions.gallery.serviceUrl`), Microsoft telemetry (`telemetry-core.json`), Microsoft/GitHub cloud Settings Sync, GitHub Codespaces, and Microsoft's proprietary VS Code Tunnels relay (`code tunnel`).

---

## 🏗️ Architecture

| Component | Stack | Role |
|---|---|---|
| **GUI / Presentation** | **`winit` + `wgpu` + `cosmic-text` + `resvg`/`tiny-skia` + `unicode-bidi`** (`RenderSurface`, `desktop` feature) | Native GPU scene-graph rendering (raster `Image`, SVG, SDF wavy/dashed paths, 2D transforms, subpixel/linear AA, split-pass atlas safety, BiDi/RTL, 17 built-in themes, SVG/PNG `IconThemeRenderer`, shared rich Markdown surface) with `MockRenderSurface` preserved for deterministic headless CI/tests |
| **Extension Host** | **`NodeExtHostProcess` + `RpcBridge` + `ext-host-js/`** | Per-window isolated framed stdio (`Content-Length` JSON/MsgPack & newline-JSON) Rust ↔ Node.js subprocess transport + `vscode.*` (`1.100.0`, 14 namespaces incl. `comments`, disabled-by-default `createTelemetryLogger`, `workspace.registerNotebookSerializer`, inert `lm.registerTool` shim, bound `EventEmitter.{fire,dispose}`) CommonJS & ESM shims, VS Code 1.74+ implicit activation, auto-restarting watchdog, dual local-UI + remote-Workspace split, SQLite WAL Memento, and **3-OS 48/50 (96.0%) live Top-50 Open VSX `.vsix` gate** |
| **IPC Protocol** | **`rustcode_protocols::codec`** | Bounded O(N) `Content-Length` framing (`64 KiB` header / `64 MiB` frame limits) shared across LSP, DAP, and Extension Host RPC |
| **Text Buffer & Unicode** | **AVL `PieceTable` + `unicode-segmentation` / `unicode-width` / `encoding_rs`** | Monotonic-revision piece table (zero per-keystroke/per-frame `to_string()` copies, cached `VisualLayout` word wrap & `max_line_width_cache`), CRLF split guard, typing undo coalescing, saved-version `is_dirty`, cross-file `WorkspaceUndoStack`, 43 `encoding_rs` encodings + BOM-less UTF-16 & CJK `autoGuessEncoding`, and read-only binary/hex viewer fallback |
| **Syntax, Snippets & Diff** | **58 Core Languages (47 `.tmLanguage.json` Grammars + 14 Fast Lexers) + Incremental `tree-sitter`** | Verified `#![forbid(unsafe_code)]` pure-Rust engines (`tm_engine.rs`, `scope_matcher.rs`, `language_config.rs`, `snippets/engine.rs`, `diff/engine.rs`, `merge.rs`), live-wired `contributes.grammars`, filename detection, interactive `SnippetSession`, full Monaco multi-cursor/decorations/character Minimap/LSP Sticky Scroll, and editable word-level Diff Editor |
| **Search & Fuzzy** | **`ripgrep` (`ignore` + `grep-regex` + `grep-searcher`) + `nucleo-matcher`** | `.gitignore`-aware workspace search/replace with deep-merged `search.exclude`/`files.exclude`, multiline, Open Editors & dirty/untitled buffers, live `.code-search` Search Editor, LSP `workspace/symbol`, and scrollable multi-prefix QuickInput |
| **Language, Debug & Git** | **Spec-Compliant LSP 3.17, Full DAP + `js-debug`/CDP↔DAP Bridge & Full `GitCliBackend`** | Full LSP 3.17 (Server→Client requests, `didSave`/incremental `didChange`, auto-discovered servers + built-in offline TS/JS/HTML/CSS/JSON/Markdown/Emmet, Hierarchy/Refactor Preview/Problems), full DAP (`runInTerminal`/`startDebugging`, `compounds`/`inputs`, `ms-vscode.js-debug` + built-in Node Inspector CDP↔DAP bridge, Watch/all Breakpoints/Variables/Console/Disassembly/Memory), full Git (`push`/`pull`/`fetch`/`sync`/`clone`/rebase/hunk staging/multi-repo/Commit Graph/`GIT_ASKPASS`/Gutter Diff Peek), and editable 3-Way Merge Editor |
| **Terminal, Tasks, Testing, Notebooks & WebViews** | **`portable-pty` + `alacritty_terminal` & `wry` (`desktop`)** | Live PTY + VT100/xterm emulation with automatic OSC 633 shell integration (`bash`/`zsh`/`pwsh`/`fish`), command decorations/sticky scroll/quick fix/suggest, copy/paste, Find, OSC 8 & file links, TUI keys & mouse reporting, profiles, tabs sidebar, resizable splits, editor-area terminals, persistent sessions; terminal-backed TTY `tasks.json`, ANSI/highlighted Output, full Testing/Coverage/Peek diff; embedded-`EditorView` Notebooks (LaTeX/Mermaid, rich MIME, Jupyter kernels); hardened `wry` Webviews (`--vscode-*` CSS vars, CSP, `OverlayOcclusionCoordinator`) + Simple Browser & PDF Preview |
| **Persistence, Marketplace & OS UX** | **`rusqlite` (WAL) + `reqwest` (`rustls`) + `rfd` + `arboard` + `dirs`** | SQLite WAL + `busy_timeout = 5000` (`state.db`), recursive split-layout persistence, 15 `#![forbid(unsafe_code)]` verified pure-Rust core engines (incl. comment-preserving `jsonc_edit.rs`, `context_key.rs`, `keybindings/mod.rs`, `marketplace_query.rs`); native `reqwest` Open VSX marketplace (pagination, `RECOMMENDED`, rollback, Bisect, CPU profiler, PNG/SVG icon cache, Ed25519 VSIX verification); `ProfileManager` (`.code-profile`); portable `data/` mode, `rustcode://` URLs, hardened Trust & native OS Keychain/DPAPI/Secret Service secrets, per-file delta updater, dynamic native menus, floating auxiliary OS windows, Windows 11 Snap Layouts |
| **Remote Development** | **`rustcode-remote` + headless `rustcode-server`** | Multiplexed `Content-Length` + MessagePack tunnel with **Remote - WSL** (`wsl+`), interactive SSH auth (`SSH_ASKPASS` broker, `ControlMaster`, `ssh_config.rs`, 8-target bootstrap incl. Windows SSH), Dev Containers (Compose, Features, `customizations.vscode`, dotfiles, GPU/Podman, `portsAttributes`, Rebuild), TLS (`rustls`/`ring`) + 256-bit `getrandom` CSPRNG tokens (refusing plaintext non-loopback `--listen`), JSON-aware LSP URI translation, async `RemoteWorkspaceFs`, cross-platform port detection, and dual UI+Workspace ext host |
| **Accessibility & I18n** | **`accesskit` + `accesskit_winit` (`desktop`), `sys-locale`** | `AccessibilityTree` → OS accessibility bridge (UIA / AT-SPI / NSAccessibility) with full ARIA roles/states/actions, per-char `TextRun` bounds, Audio Cues / `AccessibilitySignalService`, `Alt+F2` Accessible View, Screen Reader mode, IME composition, High Contrast themes, and VS Code Marketplace language packs with ICU message formatting (`i18n/icu.rs`) |

---

## 📦 Workspace Crates & Structure

```text
vscode-in-rust/
├── crates/                     # 9 workspace crates (Cargo resolver = "2")
│   ├── rustcode-base/          # Layer 0: Disposables, Emitter/Event, CancellationToken, context keys, 58-language ID mapping
│   ├── rustcode-platform/      # Layer 1: Configuration (JSONC, `[lang]` overrides, schema, Enterprise Policies, file watcher), Keybindings (resolver, `-command` unbind, scan codes, N-key chords), Commands, Themes (17 themes, 400+ tokens), SVG/PNG `IconThemeRenderer`, Rich Markdown, BiDi/RTL, FS/Watcher, Scene + WgpuRenderSurface, SQLite WAL + layout persistence, Workspace Trust & OS secrets, portable mode & `rustcode://`, Backups, Profiles, AccessKit + A11y signals, ICU I18n
│   ├── rustcode-editor/        # Layer 2: Monotonic-revision AVL PieceTable, Coalesced Undo + WorkspaceUndoStack, Multi-Cursor/Selection, 43 Encodings + Hex Viewer, pure-Rust TextMate/Snippets/LangConfig/Diff/Merge engines, 58 Core Languages / 47 TextMate Grammars, Incremental Tree-Sitter, LSP Folding, Cached Word Wrap, Character Minimap, LSP Sticky Scroll, Find/Replace, Editable Word-Level Diff, Decorations/Comments, EditorView
│   ├── rustcode-terminal/      # Terminal: PtyBackend (PortablePty / Headless), Local/Remote PTY spawners w/ auto OSC 633 shell integration (`bash`/`zsh`/`pwsh`/`fish`), alacritty_terminal VT grid, selection/links/TUI/mouse, profiles, quick fixes, suggest, split/tab manager, persistent session store
│   ├── rustcode-protocols/     # Layer 5: Bounded Content-Length codec, Spec-compliant LSP 3.17 + `BuiltinLanguageService` (TS/JS/HTML/CSS/JSON/Markdown/Emmet), Full DAP + `js-debug`/Node Inspector CDP↔DAP bridge, Full Git (`ops.rs`, `patch.rs`, remote/rebase/hunk/multi-repo)
│   ├── rustcode-remote/        # Layer 5: Multiplexed tunnel, headless `rustcode-server`, Remote-WSL (`wsl+`), interactive SSH (`SSH_ASKPASS`, `ControlMaster`, `ssh_config.rs`), Dev Containers (Compose/Features/Podman/Rebuild), TLS (`rustls`) + CSPRNG tokens, JSON-aware LSP URIs, async `RemoteWorkspaceFs`, cross-platform port detection, dual ext-host split
│   ├── rustcode-ext-host/      # Layer 4: Manifest loader (40 contribution points + `ExtensionContributionRegistry`), implicit 1.74+ activation, RpcBridge, NodeExtHostProcess + ExtHostSupervisor, 53 ProviderTypes, 21 domain managers, native `reqwest` Open VSX marketplace, Ed25519 VSIX verification, Bisect & CPU profiler
│   ├── rustcode-workbench/     # Layer 3: Flexible `ViewPlacementRegistry` Chrome, ActivityBar popups, Status Bar pickers, Multi-Root `.code-workspace` Explorer + Outline/Local History, `.code-search` Search, QuickInput, Settings/Keybindings/Welcome/Notification Center, Hierarchy/RefactorPreview/Problems, Full Debug UI, Full Git/Commit Graph/Gutter Diff Peek, Editable 3-Way Merge Editor, full Terminal panel, TTY Tasks, rich Output, Testing/Coverage/Peek diff, embedded-editor Notebooks (LaTeX/Mermaid/MIME/Jupyter), hardened Webviews + Simple Browser & PDF Preview
│   └── rustcode-app/           # Layer 6: Full `code`-compatible CLI + `serve-web`, multi-window `winit` desktop host (live Tokio UI runtime, AccessKit + `Alt+F2` Accessible View, scan codes, Zen fullscreen, floating auxiliary OS windows, Win11 Snap Layouts, dynamic native menus, config hot-reload/AutoSave wiring), hardened SingleInstanceIpc, Tokio RuntimeLoop, structured redacted CrashRecovery, per-file delta Updater (`rustcode-update-tool`), VS Code Migration, test driver (`<= 0.1%` goldens), benches & tests
├── ext-host-js/                # Runtime-only Node.js extension host (`rpc-bridge.js`, ESM + CJS), `vscode-api/` (14 namespaces incl. `comments`, `vscode 1.100.0`, inert `lm.registerTool` shim), `node-compat/` (9 test-only compat modules)
├── resources/                  # 17 built-in themes, 47 `.tmLanguage.json` default grammars + `language-configurations.json`, per-OS keymaps, Codicon & Seti fonts, `vs-seti`/`vs-minimal` + SVG/PNG icon theme support, `de` lang pack, `rustcode.desktop` (`rustcode://`), sample extension
├── packaging/                  # Windows (Inno Setup, WiX MSI, URL protocol `.reg`), Linux (deb, rpm, AppImage, Flatpak, `.desktop`), macOS (Info.plist w/ URL scheme, entitlements, CLI launcher)
├── scripts/                    # Live GUI test runner (`gui-test.js`, `--update-goldens`/`--strict-goldens`), packaging (`package.{sh,ps1}`, `package-installers.{sh,ps1}`), build-size budget, keymap generation
├── tests/                      # Domain-organized test suites: `e2e/` (workspace Rust E2E crate), `js/` (Node 22 `node:test` suites), `gui/` (6 driver scripts & parity fixtures), `goldens/` (per-OS live-swapchain PNGs; 9 Windows baselines committed), `vsix-gate/` (pinned Top-50 Open VSX `.vsix` catalog v2)
├── docs/                       # Architecture, Extension Compatibility Matrix, UX Parity Audit, User/Author/Security/Release guides
└── rustcode-implementation-plan.md # Archived v2.0 implementation plan
```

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

> **CI Workflows:** `.github/workflows/ci.yml` defines **7 jobs (11 matrix runs)** on pushes/PRs to `main` and `workflow_dispatch` (with `update_goldens` input for refreshing per-OS baselines): `check` (headless `clippy`, `node --test "tests/js/**/*.test.js"`, `gui-test.js --syntax-check`, offline VSIX catalog validation), 3-OS `test` (desktop `clippy`, `cargo test --workspace --features desktop`, and live `scripts/gui-test.js` auto-enforcing `RUSTCODE_STRICT_GOLDENS=1` once `tests/goldens/<os>/*.png` exist), 3-OS `vsix-matrix` (cached live Top-50 unmodified `.vsix` gate at `≥ 95%`), `perf-budgets` (release `perf_budgets`, `soak`, and `editor_perf` with `--check` + `RUSTCODE_BINARY_BUDGET_MB=80`), plus `linux-build`, `windows-build`, and `macos-build` (universal `arm64`+`x86_64` DMG) with `< 80 MB` binary budgets and `--smoke-screenshot` checks. Nightly/manual verification runs in `.github/workflows/full-tests.yml`, and tagged releases publish via `.github/workflows/release.yml`.

---

## 📄 License

MIT OR Apache-2.0
