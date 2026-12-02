# Writing Extensions for RustCode

RustCode runs VS Code extensions unmodified: the same `package.json` manifest, the same
`vscode` module, the same activation model. This page lists what is supported, how RustCode's host
differs from VS Code's, and how to test and publish.

## The extension host

- Extensions run in a separate **Node.js** process (Node 18 or newer from `PATH`), exactly like VS
  Code's local extension host, so the Node standard library, native modules and `child_process`
  work. The host entry is `ext-host-js/rpc-bridge.js`; `require('vscode')` resolves to
  `ext-host-js/vscode-api/`.
- The host talks to the Rust core over framed stdio (JSON or MessagePack). A watchdog restarts an
  unresponsive host; **Developer: Show Running Extensions** shows per-extension activation time.
- In remote windows the host runs on the remote machine next to the workspace, as in VS Code.
- `vscode.version` reports the VS Code API level RustCode implements (`1.95.0`); use it in
  `engines.vscode` checks.

## Supported API

The full matrix, with per-function notes, is in
[extension-compat-matrix.md](extension-compat-matrix.md). In short:

| Namespace | Coverage |
|---|---|
| `commands` | Full: register, execute, `getCommands`, text-editor commands |
| `window` | Messages, quick picks, input boxes, status bar, output and log channels, terminals (incl. `Pseudoterminal`, shell integration), tree views (drag and drop, checkboxes), webview panels and views, custom editors, progress, file dialogs |
| `workspace` | Folders, text documents and edits, `fs` (incl. `registerFileSystemProvider`), file watchers, configuration, `TextDocumentContentProvider`, `isTrusted` / `onDidGrantWorkspaceTrust` |
| `languages` | Completion, hover, definition/implementation/type definition, references, rename, formatting, code actions & lenses, document links and symbols, semantic tokens, inlay hints, signature help, call and type hierarchy, diagnostics |
| `debug`, `tasks`, `tests`, `scm`, `notebooks`, `authentication`, `env`, `l10n`, `extensions` | Supported; see the matrix for gaps |

Contribution points (`contributes.*`): `commands`, `menus`, `submenus`, `keybindings`, `configuration`
(including `"restricted": true`), `languages`, `grammars`, `themes`, `iconThemes`,
`productIconThemes`, `snippets`, `views`, `viewsContainers`, `viewsWelcome`, `debuggers`,
`taskDefinitions`, `problemMatchers`, `jsonValidation`, `authentication`, `customEditors` and
`localizations`. Other contribution points are ignored.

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

- `true`: always activated. `false` (the default when a `main` entry exists): not activated in
  Restricted Mode, shown as disabled in the Extensions view, activated without reload when the
  user grants trust. Extensions without `main` (themes, grammars) are always allowed.
- `"limited"`: activated; settings listed in `restrictedConfigurations` (or marked
  `"restricted": true` in `contributes.configuration`) only take their workspace values once the
  folder is trusted.
- Check `vscode.workspace.isTrusted` and listen to `vscode.workspace.onDidGrantWorkspaceTrust`.

## Webviews

Webviews use the operating system's web engine (WebView2, WebKitGTK, WKWebView) rather than
Chromium. Load local assets through `webview.asWebviewUri(...)`; RustCode serves them over the
`rustcode-webview:` scheme and only from `localResourceRoots`. Use `webview.cspSource` in your
Content Security Policy instead of hard-coding VS Code's CDN host. Test layout in all three
engines if you rely on recent CSS or JavaScript features.

## Differences from VS Code

- No Chromium renderer process: there is no DOM access to the workbench and no
  `vscode.env.uiKind === Web`.
- Proposed APIs (`enabledApiProposals`) are not available.
- The marketplace is Open VSX; extensions published only to the Visual Studio Marketplace cannot be
  installed from inside RustCode (a `.vsix` can still be installed manually).

## Testing against RustCode

1. Package with `npx @vscode/vsce package` (or `ovsx`), then install the `.vsix` from the
   Extensions view or drop the unpacked folder into the extensions directory
   (`--extensions-dir <dir>` to use a scratch directory).
2. Start RustCode with `--extensions-dir <dir> <test-workspace>`; open **Output → Extension Host**
   for logs and errors.
3. For automated checks, RustCode's own harness shows the pattern: `tests/phase10-ext-compat/`
   loads real `.vsix` files and drives them through the Rust host bridge, and
   `ext-host-js/test.js` exercises the `vscode` module directly in Node.

## Publishing

Publish to [Open VSX](https://open-vsx.org) with `npx ovsx publish <file>.vsix -p <token>` (create
a namespace first). Include a `repository` and `license` in `package.json`; RustCode shows the
README and CHANGELOG from the package in its extension details view.
