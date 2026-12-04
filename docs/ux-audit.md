# RustCode v2.0 — Side-by-Side VS Code Parity Tracker

> **Code-Verified Parity Baseline** comparing RustCode at the start of **v2.0** (`HEAD` after v1.0) against Microsoft VS Code (`1.149.0` / `1.95+`). Legacy v1.0 audit tables have been cleared.
>
> **Status Legend:** `parity` = behaves like VS Code in live desktop use · `partial` = works with documented gaps · `broken/unwired` = implemented in crates/tests but broken or disconnected in the live desktop app · `missing` = not implemented · `out of scope` = explicitly excluded from v2.0.

---

## 1. Workbench Layout & Chrome

| Area | Current Status | Code-Verified Reality | Target v2.0 Phase |
|---|---|---|---|
| Activity Bar | partial | Fixed 48px left bar (7 built-in views); `workbench.sideBar.location` is a dead setting; no `top`/`bottom`/`hidden` mode, drag-reorder, overflow `...`, or hover states; Manage directly opens Settings (no popup menu); Accounts shows a stub toast. | Phase 5 (`M5.1`) |
| Title Bar, Command Center & Menus | broken/unwired | Custom 32px title bar + Command Center modal launcher exist, but **8 default menu items are dead** (`Edit > Undo/Redo`, `Selection > Copy/Move Line`, `Go > References`, `Run > Continue/Step Over`); `titleBarStyle: "native"` removes all menus on Win/Linux; macOS `muda` menu never refreshes and exits app on last window close; no Win11 Snap Layouts. | Phase 1 (`M1.3`), Phase 5 (`M5.1`) |
| Secondary Sidebar | partial | Hardcoded strictly to flat regex `OUTLINE` (no scroll, omitted from a11y tree) & `HIERARCHY`; cannot host arbitrary views. | Phase 5 (`M5.1`) |
| Panel (Bottom / Left / Right) | partial | Supports Bottom/Left/Right; missing Top position, alignment, **Maximize Panel**, and drag-moving views. | Phase 5 (`M5.1`) |
| Status Bar | partial | 7 built-in items (Remote, Trust, Git Branch, Problems, Tasks, Git Blame, Update). **Missing:** Cursor `Ln, Col` + selection count, Spaces/Tabs picker, Encoding picker, EOL picker, Language Mode picker, Notifications Bell, Git Sync ahead/behind. | Phase 5 (`M5.1`) |
| Editor Groups & Tabs | partial | Recursive split grid, preview tabs, dirty dots, tab drag-and-drop. Missing pinned tabs, multi-select, wrap tabs, middle-click close, double-click preview keep, manual tab-bar scroll, group locking, split-in-group, hover states. | Phase 5 (`M5.1`) |
| Breadcrumbs | partial | Clicking Symbol jumps to line, but clicking Workspace/Folder/File segments is ignored (no sibling dropdowns or keyboard nav); 4-language regex symbols only. | Phase 5 (`M5.1`) |
| Zen Mode, Zoom, Full Screen & Modes | partial | Zoom & F11 Full Screen exist; Zen Mode ignores all `zenMode.*` settings (no fullscreen/center/hide-tabs/double-`Esc`); missing Centered Layout, Floating Editor Windows, Screencast Mode. | Phase 5 (`M5.1`) |
| Multiple Windows & IPC | broken/unwired | Multi-window exists, **but executing any command broadcasts to ALL windows** (`dispatch_to_sinks`), secondary windows don't persist settings/keybindings/crash backups, shared `RuntimeLoop` drains FS events to first window only, and `SingleInstanceIpc` resolves relative paths against leader CWD. | Phase 1 (`M1.2`) |
| Notifications | partial | Transient bottom-right toasts + modal dialogs; **no Notification Center drawer**, no history, no Do Not Disturb, no progress bars, no expandable detail. | Phase 5 (`M5.3`) |
| Context Menus | broken/unwired | Only 3 right-click locations wired (`explorer/context`, `editor/title/context`, `editor/context`); 2 dead editor items (`goToReferences`, `peekDefinition`), broken `explorer/context` "Open to the Side", and broken `submenu:<id>` entries. | Phase 1 (`M1.3`), Phase 5 (`M5.3`) |
| Welcome Page | partial | Minimal 3-link Start + Help + 8 Recent folders; missing Clone Repo, Open Workspace, Walkthroughs, startup toggle. | Phase 5 (`M5.3`) |

---

## 2. Editing, Buffer, Syntax, Themes & Rendering

| Area | Current Status | Code-Verified Reality | Target v2.0 Phase |
|---|---|---|---|
| Piece Table & Large Files | partial | AVL `PieceTable` exists, **but severe O(N) bugs copy the entire buffer** on every keystroke (`refresh_merge_conflicts`), every render frame (`matching_bracket_pair` up to 4 MB), and every tree-sitter edit; no `maxTokenizationLineLength`. | Phase 4 (`M4.1`) |
| Undo / Redo & Dirty State | partial | Unbounded stack with no typing coalescing (every char is a separate undo step); **undoing back to saved state never clears `is_dirty`**; no cross-file workspace undo. | Phase 4 (`M4.1`) |
| Encodings & EOL | broken/unwired | Only 6 encodings (vs. 50+); **`EditorView::save_async` ignores encoding and always saves UTF-8**; pressing Enter in CRLF files inserts `\n` (mixed EOL); no CRLF split guard; no hex viewer. | Phase 4 (`M4.1`) |
| Navigation & Core Editing | partial | Basic typing/arrows/clipboard work, **but missing `Ctrl+Left/Right` word nav, `Ctrl+Backspace/Delete`, `PageUp/Down`, `Ctrl+Home/End`, smart `Home`, `Ctrl+L`, `Ctrl+Enter`, `Ctrl+Shift+\`, arrow selection collapse**, drag-drop text, linked editing, trim whitespace, Join/Sort/Transform Case, Emmet, `cursorRedo`. **AltGr/Option broken on desktop.** | Phase 1 (`M1.2`), Phase 4 (`M4.2`) |
| Multi-Cursor & Column Select | partial | `Ctrl+D`, `Ctrl+Alt+Up/Down`, `Ctrl+Shift+L`, `Shift+Alt+drag` exist, but comments, move/dup lines, indent/outdent, copy/cut, Enter, brackets, and `delete_lines` operate on primary cursor only; paste doesn't distribute lines; no `Alt+Click`. | Phase 4 (`M4.2`) |
| Comments | broken/unwired | `Ctrl+/` works (single cursor); **`editor.action.addCommentLine` (`Ctrl+K Ctrl+C`) is dead**; block comment bound to `Ctrl+Shift+/` instead of `Shift+Alt+A`. | Phase 1 (`M1.3`), Phase 4 (`M4.2`) |
| Snippets & Language Config | broken/unwired | **`SnippetRegistry` is never instantiated** and `insert_snippet` is test-only (autocomplete uses naive expansion); `language-configuration.json` ignores `notIn`/`decreaseIndentPattern`/`folding`/`wordPattern` and has a broken JSDoc lookahead regex. | Phase 4 (`M4.3`) |
| Syntax Highlighting | broken/unwired | 14 built-in lexers + 5 desktop `tree-sitter` parsers; **`contributes.grammars` TextMate loader has 0 production callers**; TextMate engine has 11 incompatibilities (dead capture sub-patterns, no external includes/injections, strips `\n`, no `fontStyle`); semantic tokens ignore `semanticTokenColors`. | Phase 2 (`M2.4`), Phase 3 (`M3.2`), Phase 4 (`M4.3`) |
| Find & Replace in File | partial | `Ctrl+F`/`Ctrl+H` match/replace work, but input boxes swallow Left/Right/Home/End/Delete with no caret/paste; missing Find in Selection, Preserve Case, Multiline, `\n`/`\t` replace escapes, history, `Alt+Enter`, minimap markers. | Phase 4 (`M4.4`) |
| Folding, Word Wrap, Minimap, Sticky Scroll, Brackets | partial | All present as heuristics, but lack LSP `foldingRange`/Fold Levels, visual-row wrapped navigation/`wrappingIndent`/cached `VisualLayout`, character Minimap + git/find markers, LSP Sticky Scroll, and lifetime-safe Brackets + horizontal/active/indent guides. | Phase 4 (`M4.4`) |
| Editor Gutter & Visual Decorations | missing / partial | Draws breakpoints, line numbers, fold chevrons only; **no Git gutter diff bars, no Quick Fix lightbulbs, no Overview Ruler, no occurrence highlights, no whitespace/rulers/relative line numbers, no `TextEditorDecorationType`**. | Phase 4 (`M4.2`) |
| Diff Editor | partial | Line-only Myers diff with O((N+M)²) memory; **strictly read-only**, unhighlighted, no word diff, no horizontal scroll, no unchanged-region collapse, no hunk revert/stage. | Phase 4 (`M4.4`) |
| GPU Renderer, Fonts, Themes & Icons | partial | 5 scene primitives only (no Image/SVG/wavy paths/strikethrough/`~spin`); mid-frame glyph atlas corruption bug; no LCD subpixel AA; broken CSS font fallback & BiDi/RTL caret/hit-testing; 6 themes (`dark_plus`/`light_plus` stubs, no `include`, ≤ 104/175 Modern tokens drawn); **`FileIcons` locked to `vs-seti` only (0 SVG/PNG/folder icons)**; Markdown rendered plain. | Phase 3 (`M3.1`–`M3.3`) |

---

## 3. Navigation, Explorer, Workspaces, Search, Settings & Keybindings

| Area | Current Status | Code-Verified Reality | Target v2.0 Phase |
|---|---|---|---|
| Multi-Root `.code-workspace` | missing | **Zero `.code-workspace` JSON loading or saving** (`configuration_file` never read/written); no Add/Remove Folder or workspace-file settings. | Phase 5 (`M5.2`) |
| File Explorer & FS | partial | CRUD, copy/paste, drag-drop, compact folders, file nesting, sticky scroll, git badges exist. **`files.exclude` completely ignored**, **permanent delete (no OS Trash)**, `FileSystemWatcher` lacks `files.watcherExclude`, atomic save clobbers symlinks/perms; missing diagnostic badges, `Ctrl+F` filter, `autoReveal`, `sortOrder`, symlink icons, Explorer Outline, Local History Timeline. | Phase 5 (`M5.2`) |
| Workspace Search & Replace | partial | Live debounced `ripgrep` search + inline diff replace work; **`search.exclude`/`files.exclude` not merged**, multiline disabled, dirty/untitled buffers not searched, no Open Editors toggle or history, `.code-search` Search Editor is a plain-text dump, symbol search is 4-lang regex (ignores LSP). | Phase 5 (`M5.3`) |
| QuickInput / Command Palette | partial | 5 prefixes (`>`, `:`, `@`, `#`, files) work, **but result list never scrolls past ~10 rows**, dynamic prefix switching drops unloaded modes, naive input (no caret/paste), no match highlights/separators/buttons/steps/`?`/`edt `/`ext `/`term ` prefixes. | Phase 5 (`M5.3`) |
| Configuration & Settings UI | broken/unwired | 71 defaults / 50 UI items; **Settings UI edits are never persisted to `settings.json` on disk**; refuses to save if `settings.json` has comments; no `[lang]` overrides, no schema validation, no disk hot-reload, no extension settings in UI, no User/Workspace/Folder tabs or `@modified`/`@ext:` filters, no Policy/ADMX. | Phase 1 (`M1.3`), Phase 5 (`M5.3`) |
| Keybindings & Context Keys | broken/unwired | 84–90 bindings; **4 shadowed/dead macOS bindings**, close-only `Ctrl+Shift+U`, no `-command` unbind, **`args` dropped on dispatch**, no scan-code dispatch, 2-key chord cap, fail-open `when` parse; Keybindings UI has no Record Keys and strips `when`; `ContextKeyExpr` lacks `not in`/`<`/`<=`/`>`/`>=`/object `in` and hardcodes 8 keys `true`. | Phase 1 (`M1.3`), Phase 5 (`M5.3`) |
| Profiles & Storage | broken/unwired | **Switching profile wipes all default keybindings**, extensions/`globalState` are inert, edited profile files ignored on load; `state.db` lacks SQLite WAL/`busy_timeout` and split layout persistence. | Phase 8 (`M8.1`) |

---

## 4. Language Intelligence, Debugging, Git, Terminal, Tasks, Testing, Notebooks & Webviews

| Area | Current Status | Code-Verified Reality | Target v2.0 Phase |
|---|---|---|---|
| LSP & Code Navigation | broken/unwired | **Silent no-op on desktop UI thread (missing Tokio runtime)**; Server→Client `id` collision bug; `LocationLink` double-alias serde bug; string `CodeActionTriggerKind`; missing `didSave`/incremental `didChange`/server requests/most LSP 3.17 methods; 5 hardcoded external binaries; Inlay Hints overlap code; dead Signature Help overload cycling; read-only Peek View; 1-level Hierarchy; dead Problems filter; dead `quickFix`. | Phase 1 (`M1.1`, `M1.3`), Phase 4 (`M4.4`), Phase 6 (`M6.1`) |
| Debugging (DAP) | broken/unwired | **Desktop toolbar/sync blocked by Tokio runtime bug**; spawns bare `"node"` (no `js-debug`); drops `runInTerminal`/`startDebugging` reverse requests; ignores `preLaunchTask`; no Watch, no conditional/logpoint/exception breakpoints, 1-level uneditable Variables, single-thread Call Stack, unscrollable Debug Console. | Phase 1 (`M1.1`), Phase 6 (`M6.2`) |
| Source Control (Git) | partial | Local `status`/`diff`/`stage`/`unstage`/`commit`/branches/tags/stash/blame/timeline work; **zero remote ops** (`push`/`pull`/`fetch`/`sync`/`clone`, stub `"Publish to GitHub"` toast), single-line commit box, no amend/signoff/merge/rebase/hunk staging/multi-repo/gutter diff bars. | Phase 6 (`M6.3`) |
| 3-Way Merge Editor | partial | Conflict parser & CodeLens work; **Result pane is strictly read-only** (`Manual` uneditable), Base pane never rendered, no checkboxes/handled counter/reset/syntax highlighting. | Phase 6 (`M6.3`) |
| Integrated Terminal | broken/unwired | **Production UI never spawns real PTYs (`pty: None`)**; even with PTY, OSC 633 has no shell script injection and isn't read by UI, no copy/paste (`Ctrl+Shift+C` sends SIGINT!), no Find/hyperlinks/profiles/TUI keys (`Alt`/F-keys/mouse)/env var collection. | Phase 1 (`M1.1`), Phase 7 (`M7.1`) |
| Tasks & Output Panel | partial | **`tasks.json` runs in Output Panel (no TTY/stdin/ANSI)** instead of Terminal; no `inputs`/auto-detect, broken compound & transitive `dependsOn`; Output lacks ANSI/filter/wrap/copy/links. | Phase 7 (`M7.2`) |
| Testing Sidebar | partial | Basic controller listing & `"Run All"`; discards `RunOutputAppended`, cannot collapse/expand tree, no per-test run/debug/coverage/continuous run/peek diff. | Phase 7 (`M7.2`) |
| Notebooks | partial | `.ipynb` loads/saves (drops `attachments`), but built-in `NotebookKernel` is a toy single-line expression evaluator, Markdown cells never render, binary MIME outputs (`image/png`) are destroyed to placeholder text, and cells are append-only (`source.push`). | Phase 7 (`M7.3`) |
| Webviews | partial | `wry` OS child webviews work, but `rustcode-webview://` omits `Content-Type`, no `--vscode-*` CSS vars or CSP, early `postMessage` race, native child window occludes non-modal GPU overlays, headless parser has UTF-8 panic. | Phase 7 (`M7.3`) |

---

## 5. Extensions, Marketplace, Remote, CLI, Security, Accessibility & I18n

| Area | Current Status | Code-Verified Reality | Target v2.0 Phase |
|---|---|---|---|
| Extension Host & `vscode.*` API | broken/unwired | 5 Rust managers unwired; `await_responses = false`; raw URI string passed to language providers; only 3 activation events (no 1.74+ implicit); missing core APIs (`withProgress`, `createFileSystemWatcher`, `createTextEditorDecorationType`, `createQuickPick`, `vscode.comments`, etc.); ephemeral `globalState`/`workspaceState`. | Phase 2 (`M2.1`–`M2.4`), Phase 9 (`M9.1`) |
| Marketplace & Extensions View | partial | Live Open VSX search + native Detail view work (`curl` subprocess); broken `cpptools` entry, no pagination past 25, `RECOMMENDED` section unrendered, no version rollback/workspace enable-disable/pack UI install/auto-update apply/Bisect/PNG icons/VSIX signatures. | Phase 8 (`M8.1`) |
| Remote Development | partial | Custom `rustcode-server` SSH/Dev-Container/TCP works in tests; **no Remote-WSL**, SSH `BatchMode=yes` & same-OS/arch auto-install only, Dev Containers reject `dockerComposeFile` & ignore Features/customizations, plaintext `--listen` TCP, Linux-only `/proc/net/tcp` port detect, no dual UI+Workspace ext host. | Phase 8 (`M8.2`) |
| CLI, Portable Mode, Packaging & Updater | partial | Basic CLI & installers exist; missing 30+ `code` flags & stdin `-`, no portable `data/` mode, 0 OS URI scheme registrations, stripped `panic=abort` crash backtraces, macOS self-updater corrupts `.app` bundles, `release.yml` macOS `.dmg` collision, `ci.yml` runs 0 tests. | Phase 1 (`M1.4`), Phase 8 (`M8.3`) |
| Workspace Trust & Secrets | partial | Trust banner/modal/manager & DPAPI/Keychain/`secret-tool` exist; `untrustedFiles`/`is_resource_trusted` uncalled stubs, 10 restricted setting rules only, lexical symlink escape; macOS `security -w` exposes secret in `argv`, Linux `RCSEC0` XOR fallback. | Phase 8 (`M8.3`) |
| Accessibility & I18n | broken/unwired | **Desktop `accesskit` freezes after initial tree**; 19 roles/5 states/7 actions, flat editor-box `TextRun` bounds, 0 Audio Cues / Accessible View / Screen Reader mode; only 1 partial `de` pack (27 strings), incompatible with VS Code Marketplace language packs. | Phase 1 (`M1.4`), Phase 8 (`M8.3`) |

---

## 6. Explicitly Out of Scope (v2.0)

| Area | Status | Rationale |
|---|---|---|
| GitHub Copilot, Inline Completions / Ghost Text, Chat Panel, Inline Chat, Agent Mode, `vscode.lm`, `vscode.chat` | out of scope | Excluded from v2.0 core 1:1 VS Code IDE scope. |
| Model Context Protocol (`mcp.json`, `--add-mcp`, `contributes.mcpServerDefinitionProviders`) | out of scope | Excluded from v2.0 core 1:1 VS Code IDE scope. |
| Proprietary Microsoft Services (VS Marketplace API lock-in, Microsoft telemetry, Cloud Settings Sync, GitHub Codespaces, `code tunnel` relay) | out of scope | RustCode uses Open VSX + local `.vsix`, zero telemetry, and open/self-hosted remotes. |
