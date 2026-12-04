# Writing Extensions for RustCode

RustCode aims to run unmodified VS Code extensions using the same `package.json` manifest, `require('vscode')` module, and Node.js extension host model. This page describes what currently works at the **v1.0 baseline**, known gaps being closed in **v2.0 Phases 1–2**, and how to test and publish extensions.

See [extension-compat-matrix.md](extension-compat-matrix.md) for the exact per-API and per-contribution status table and [rustcode-implementation-plan.md](../rustcode-implementation-plan.md) for the v2.0 milestones.

## The Extension Host

- Extensions run in a separate **Node.js** process (Node 18 or newer discovered on `PATH`), so the Node.js standard library runs natively. The host entry is `ext-host-js/rpc-bridge.js`, and `require('vscode')` is intercepted to load `ext-host-js/vscode-api/`.
- The host communicates with Rust over framed stdio (`Content-Length` JSON or MessagePack). **Developer: Show Running Extensions** reports per-extension activation times; an unresponsive-host watchdog warns when heartbeats time out (automatic kill/restart is tracked in v2.0 Phase 2 `M2.1`).
- `vscode.version` currently reports `'1.95.0'`.
- **Current v1.0 Baseline Limits (Tracked in v2.0 Phases 1–2):**
  - Only CommonJS (`package.json` `"main"`) is currently loaded; ESM (`"type": "module"` / `.mjs`) and `deactivate()` lifecycle calls are tracked in Phase 2 `M2.1`.
  - Only explicit `"*"`, `"onLanguage:<id>"`, and `"onCommand:<cmd>"` activation events currently fire; VS Code 1.74+ implicit activation and `onStartupFinished` / `workspaceContains` / `onView` / `onUri` / etc. are tracked in Phase 2 `M2.1`.
  - Several host APIs are still being wired into the live desktop workbench (see below and [extension-compat-matrix.md](extension-compat-matrix.md)).

## Current API Coverage & Known Gaps

| Namespace | Current v1.0 Baseline | Known Gaps Tracked in v2.0 Phase 2 |
|---|---|---|
| `commands` | `registerCommand`, `executeCommand`, `getCommands` | Missing `registerTextEditorCommand`; builtin commands currently drop arguments and JS commands don't await return values (`M2.2`–`M2.3`). |
| `window` | Messages, `showQuickPick`, `showInputBox`, status bar items, output/log channels, terminals, tree views, webview panels/views, custom editors | Production `await_responses` currently defaults to `false`; missing `withProgress`, `showOpenDialog`/`showSaveDialog`, `createQuickPick`/`createInputBox`, `createTextEditorDecorationType` (`setDecorations` is currently a no-op), `Pseudoterminal`, `tabGroups`, `activeColorTheme`, `registerUriHandler`, `registerFileDecorationProvider` (`M2.2`–`M2.3`). |
| `workspace` | Folders, `getConfiguration`, text documents, `openTextDocument`, `saveAll`, `applyEdit`, `findFiles`, `fs`, `isTrusted` / `onDidGrantWorkspaceTrust`, custom `FileSystemProvider` / `TextDocumentContentProvider` RPC | `ExtHostVfsManager` not yet wired into workbench Explorer/editors; missing `createFileSystemWatcher`, `onWillSaveTextDocument`, `on*Files`, `workspaceFile`, incremental `onDidChangeTextDocument` ranges (`M2.2`–`M2.3`). |
| `languages` | Diagnostic collections + provider registration for completion, hover, definition, references, implementation, type definition, rename, formatting, code actions, code lens, document links, semantic tokens, inlay hints, signature help, call & type hierarchy | `rpc-bridge.js` currently passes a raw URI string instead of `TextDocument` and omits `CancellationToken` (`M2.2`); missing `registerDocumentSymbolProvider`, `registerWorkspaceSymbolProvider`, `registerFoldingRangeProvider`, `registerColorProvider`, `getDiagnostics`, `onDidChangeDiagnostics`, `setLanguageConfiguration` (`M2.3`). |
| `notebooks`, `tests` | Basic notebook controller/serializer & test controller RPCs | Misplaced notebook events, binary MIME output rendering, `TestItem` post-add sync, coverage APIs (`M2.3`, Phase 7). |
| `scm`, `debug`, `tasks`, `authentication` | JS shims + Rust managers exist in `rustcode-ext-host` | Rust managers are not yet wired to workbench UI / DAP / TaskRunner (`M2.2`, Phases 6–7). |
| `env`, `extensions`, `l10n` | `appName`, `uriScheme`, `clipboard`, `openExternal`, `remoteName`, `secrets` (OS keyring/DPAPI), `extensions.all`/`getExtension`, `l10n.t` | `globalState`/`workspaceState`/`environmentVariableCollection` are currently ephemeral in-memory JS `Map`s; `RUSTCODE_L10N_BUNDLE` is not yet set by Rust (`M2.1`–`M2.2`). |
| `comments` | Not yet implemented | Tracked in Phase 2 `M2.3`. |

### Contribution Points (`contributes.*`)
Manifests currently parse 21 fields (`commands`, `menus`, `submenus`, `keybindings`, `configuration`, `languages`, `grammars`, `themes`, `iconThemes`, `productIconThemes`, `snippets`, `views`, `viewsContainers`, `viewsWelcome`, `debuggers`, `taskDefinitions`, `problemMatchers`, `jsonValidation`, `authentication`, `customEditors`, `localizations`). Note that `grammars`, `keybindings`, `debuggers`, `taskDefinitions`, `authentication`, `jsonValidation`, and full `configuration` schemas are currently parsed-only or partially wired; full runtime wiring plus remaining VS Code contribution points are tracked in **v2.0 Phase 2 `M2.4`**.

## Workspace Trust

Declare how your extension behaves in Restricted Mode, as in VS Code:

```json
"capabilities": {
  "untrustedWorkspaces": {
    "supported": "limited",
    "description": "Formatting is disabled until the folder is trusted.",
    "restrictedConfigurations": ["myExt.toolPath"]
  }
}
```

- `true`: always activated. `false` (default when a `main` entry exists): withheld in Restricted Mode and activated without reload when trust is granted. Extensions without `main` (themes, grammars) are always allowed.
- `"limited"`: activated; settings listed in `restrictedConfigurations` (or marked `"restricted": true` in `contributes.configuration`) ignore workspace values until trusted.
- Check `vscode.workspace.isTrusted` and listen to `vscode.workspace.onDidGrantWorkspaceTrust`.

## Webviews

Webviews use the operating system's web engine (WebView2, WebKitGTK, WKWebView) rather than Chromium. Load local assets through `webview.asWebviewUri(...)`; RustCode serves them over `rustcode-webview:` from `localResourceRoots`. Use `webview.cspSource` in your Content Security Policy instead of hard-coding VS Code's CDN host. *(Injecting `--vscode-*` CSS theme variables, `Content-Type` headers, CSP enforcement, and `WebviewPanelSerializer` persistence are tracked in v2.0 Phase 7 `M7.3`.)*

## Permanent Design Differences & Out-of-Scope APIs

- **No Chromium workbench DOM:** There is no DOM access to workbench internals and no Web Extension Worker host (`vscode.env.uiKind === Web`).
- **No Proposed APIs (`enabledApiProposals`):** Only stable VS Code APIs are targeted.
- **No AI / Chat / MCP APIs in v2.0:** `vscode.lm`, `vscode.chat`, Inline Completions (`registerInlineCompletionItemProvider`), and MCP contribution points are explicitly out of scope for v2.0.
- **Open VSX Default Registry:** RustCode defaults to Open VSX rather than Microsoft's proprietary Visual Studio Marketplace (any `.vsix` can still be installed locally, and `extensions.gallery.serviceUrl` is configurable).

## Testing & Publishing

1. Package with `npx @vscode/vsce package` (or `ovsx`), then install the `.vsix` from the Extensions view (`More Actions → Install from VSIX...`) or pass `--extensions-dir <dir>` with an unpacked folder.
2. Start RustCode with `--extensions-dir <dir> <test-workspace>`; check **Output → Extension Host** for logs and errors.
3. Publish to [Open VSX](https://open-vsx.org) with `npx ovsx publish <file>.vsix -p <token>`.
