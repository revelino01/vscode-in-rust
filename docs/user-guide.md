# RustCode User Guide

RustCode is a native rewrite of Visual Studio Code: the same layout, keybindings, settings and
extension model, running on a Rust core. If you know VS Code you already know most of RustCode;
this guide covers installation, the first run, and where RustCode differs.

## Install

Download an installer from the GitHub Releases page.

| Platform | Choose |
|---|---|
| Windows | `RustCodeSetup-x64-<version>.exe` installs per user without admin rights (choose "Install for all users" to install system-wide). It can add RustCode to `PATH`, register "Open with RustCode" in Explorer for files and folders, and associate common source file types. `RustCode-<version>-x64.msi` is a per-machine install for managed environments. With winget: `winget install RustCode.RustCode` once the manifest is published. |
| Linux | `.deb` (`sudo apt install ./rustcode_<version>_amd64.deb`), `.rpm` (`sudo dnf install ./rustcode-<version>-1.x86_64.rpm`), or the portable `RustCode-<version>-x86_64.AppImage` (`chmod +x` and run). A Flatpak manifest lives in `packaging/linux/`. |
| macOS | Open the universal `RustCode-<version>-macos-universal.dmg` (Apple Silicon + Intel) and drag RustCode to Applications. To get the `rustcode` command: `ln -s /Applications/RustCode.app/Contents/Resources/bin/rustcode /usr/local/bin/rustcode`. |
| Any | The portable `.zip` / `.tar.gz` contains `bin/`, `resources/` and `ext-host-js/`; unpack it anywhere and run `bin/rustcode`. |

Extensions run in Node.js: install Node.js 18 or newer and keep `node` on `PATH`.

## First run and importing from VS Code

When VS Code, VS Code Insiders or VSCodium is installed and RustCode has no settings yet, RustCode
offers to import them. You can also run **Preferences: Import Settings from VS Code...** at any
time, or from a terminal:

```bash
rustcode --import-vscode                    # first installation found
rustcode --import-vscode --from insiders    # or: code, vscodium, portable, a path to a User dir
rustcode --import-vscode --dry-run          # show what would change
```

The import merges `settings.json` (VS Code values win), appends keybindings you do not already
have, copies user snippets and user `tasks.json`, and installs your extensions from Open VSX.
Existing RustCode files are copied to `<file>.bak-<timestamp>` first. Extensions that are only on
the Visual Studio Marketplace are listed as not installed.

## The workbench

Everything is where VS Code puts it: activity bar, sidebar (Explorer, Search, Source Control, Run
and Debug, Testing, Extensions), editor groups, panel (Problems, Output, Terminal) and status bar.
The command palette (Ctrl+Shift+P, Cmd+Shift+P on macOS) lists every command. On macOS the default
keybindings use Cmd like VS Code; the Ctrl forms also work.

The defaults follow VS Code 1.151: the Dark 2026 / Light 2026 themes and the Modern UI, which draws
the side bar, editor and panel as rounded cards with gaps.

| Setting | What it does |
|---|---|
| `workbench.experimental.modernUI` | `false` brings back the flat layout with square edges |
| `window.density.layout` | `compact` drops the gaps between the cards |
| `workbench.experimental.modernUIEditorTabStyle` | `connected` or `pill` editor tabs |
| `workbench.experimental.modernUIUppercaseViewHeaders` | `true` for uppercase section headers |
| `workbench.colorTheme` | `Default Dark Modern` is the previous default theme |

## Settings and keybindings

- User settings: `settings.json` in the user data directory (`%APPDATA%\rustcode` on Windows,
  `~/Library/Application Support/rustcode` on macOS, `~/.config/rustcode` on Linux), or
  **Preferences: Open Settings** (Ctrl+,).
- Workspace settings: `.vscode/settings.json`; per-language blocks such as `"[rust]": { ... }`.
- Keybindings: `keybindings.json` next to `settings.json`, with chords and `when` clauses. There
  is no keybindings editor UI in 1.0.
- Run `rustcode --user-data-dir <dir>` to use a separate profile directory.

## Extensions

The Extensions view searches [Open VSX](https://open-vsx.org). You can also install a `.vsix`
file. Themes, grammars, snippets, language servers and most `vscode.*` APIs work; see
`docs/extension-compat-matrix.md` for the details. Workspace recommendations in
`.vscode/extensions.json` are shown in the view.

## Workspace Trust

Opening a folder you have not trusted starts it in **Restricted Mode**: tasks, debugging, Dev
Container reopen and extensions that do not declare support for untrusted workspaces are disabled,
and settings that point at programs (shells, interpreters, language server paths) are ignored.
Use the banner or **Workspaces: Manage Workspace Trust** to trust a folder; trusting a parent
folder trusts everything below it.

## Remote development

```bash
rustcode --remote ssh-remote+user@host /home/user/project   # OpenSSH, honours ~/.ssh/config
rustcode --remote dev-container+<hex-encoded folder>         # or "Reopen in Container"
rustcode --remote tcp+host:8000                              # rustcode-server --listen host:8000
```

RustCode installs `rustcode-server` on SSH hosts with a matching platform. Language servers,
debuggers, terminals and the extension host run on the remote side.

The Remote Explorer in the activity bar lists SSH hosts and running containers. To reach a
service running on the remote, open the **Ports** panel and choose **Forward a Port**; it is then
available on `localhost`. Dev container `forwardPorts` are forwarded automatically, and so are
ports that start listening on a Linux remote (`remote.autoForwardPorts`, on by default).

## Tasks, debugging, terminal

- Tasks come from `.vscode/tasks.json` (Ctrl+Shift+B runs the default build task). Problem
  matchers such as `$tsc` and `$rustc` feed the Problems panel.
- Debugging uses `.vscode/launch.json` and debug adapters contributed by extensions.
- The integrated terminal (Ctrl+`) is a real PTY with splits and shell integration.

## Keys and pickers added after 1.0

| Action | Windows / Linux | macOS |
|---|---|---|
| Delete line | Ctrl+Shift+K | Cmd+Shift+K |
| Select all occurrences | Ctrl+Shift+L | Cmd+Shift+L |
| Reopen closed editor | Ctrl+Shift+T | Cmd+Shift+T |
| Go back | Alt+Left (Linux: Ctrl+Alt+-) | Ctrl+- |
| Open recent folder | Ctrl+R | Ctrl+R |
| Color theme | Ctrl+K Ctrl+T | Cmd+K Cmd+T |
| Keyboard shortcuts | Ctrl+K Ctrl+S | Cmd+K Cmd+S |

Keyboard Shortcuts opens a table: type to search, Enter rebinds the selected command, Delete
resets it. In a notebook, click the kernel name to run cells on a kernel from an extension.
While an extension kernel runs a cell, **Interrupt** stops it.
`explorer.fileNesting.enabled` groups related files, and `editor.smoothScrolling` animates
wheel scrolling.

Theme picks and rebinding write `settings.json` / `keybindings.json`; a file that contains
comments is left untouched and you are asked to edit it by hand.

## Editing and files

- Unsaved changes survive restarts (`files.hotExit`, default `onExit`). If RustCode crashes, the
  next start restores unsaved editors and offers the crash report.
- Encodings: UTF-8 (with or without BOM), UTF-16, Windows-1252 and Shift JIS; line endings are
  preserved.
- Large files (100 MB+) open with virtualized rendering.

## Accessibility and languages

RustCode exposes its UI to screen readers (Windows Narrator/NVDA/JAWS, macOS VoiceOver, Orca on
Linux); press Alt+F1 in the editor for accessibility help. High Contrast themes follow the OS
setting on Windows and macOS (`window.autoDetectHighContrast`). Change the display language with
**Configure Display Language** or `--locale`.

## Updates

Installs from the `.zip`/`.tar.gz`, the per-user Windows installer and the macOS app update
themselves: RustCode checks at startup and every 6 hours, downloads a verified (signed) update in
the background, and shows **Restart to Update**. `.deb`, `.rpm`, Flatpak, AppImage and per-machine
installs only notify you. Control this with `update.mode` (`none`, `manual`, `start`, `default`)
and `update.channel` (`stable`, `insiders`), or run **Check for Updates...**.

## Troubleshooting

| Symptom | Try |
|---|---|
| Extensions do not start | Check `node --version` (18+); **Developer: Show Running Extensions**; **Developer: Restart Extension Host** |
| A misbehaving extension | Start with `--disable-extensions` |
| Settings seem ignored in a folder | The folder may be in Restricted Mode; see the status bar |
| A crash | Reports are written to `<user data>/crashes/`; include one when filing an issue |
| Broken profile | Start with `--user-data-dir <empty dir>` to rule out settings |

Report bugs at https://github.com/revelino01/vscode-in-rust/issues and security issues as
described in `SECURITY.md`.
