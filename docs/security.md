# RustCode Security Architecture & Policy

This document describes RustCode's threat model, defense-in-depth controls across Workspace Trust, extension packaging, path sandboxing, secret storage, and how to report vulnerabilities.

---

## 1. Threat Model

Opening an unknown folder, installing a third-party extension, or connecting to a remote environment exposes a code editor to several distinct classes of untrusted input:

1. **Untrusted repositories / workspaces**: `.vscode/settings.json`, `.vscode/tasks.json`, `.vscode/launch.json`, `.vscode/extensions.json`, or workspace-local tool paths committed to a repository cloned from an untrusted source.
2. **Malicious extension archives (`.vsix`) & marketplace payloads**: Zip-slip traversal entries, symlink entries escaping the install directory, NTFS alternate data streams (ADS), zip bombs exhausting disk/memory, spoofed manifest identifiers (`publisher`/`name`/`version`), or tampered downloads.
3. **Untrusted Webview DOM & asset requests**: Extension webviews attempting to read arbitrary local files outside declared `localResourceRoots` via `..`, percent-encoded traversal (`%2e%2e`), or symlinks/junctions.
4. **Remote server / extension-host filesystem RPCs**: Malformed paths containing NUL bytes, path traversal escaping configured sandboxes, or deleting/copying symlink targets recursively.
5. **Local secret storage**: Persisted credentials (`vscode.SecretStorage` / auth tokens) at rest on Windows, macOS, and Linux.

---

## 2. Workspace Trust & Restricted Mode

`rustcode_platform::trust::WorkspaceTrustService` tracks trusted local folders and `vscode-remote://` authority+path URIs in `<user-data-dir>/trusted-folders.json`, with parent-folder inheritance (trusting `/code` trusts `/code/app`), case-insensitive comparison on Windows, and lexical normalization that does not require paths to exist on disk.

When `security.workspace.trust.enabled` is `true` (default) and the current workspace is **untrusted** (Restricted Mode):

- **Restricted settings**: Workspace (`.vscode/settings.json`) and folder settings matching RustCode's restricted settings list (e.g. `terminal.integrated.shell*`, `terminal.integrated.profiles.*`, `terminal.integrated.env.*`, `git.path`, `npm.*`, `*.executablePath`, `*.serverPath`, `rust-analyzer.server.path`, `python.defaultInterpreterPath`, `debug.javascript.*`) or declared `"restricted": true` in an extension's `contributes.configuration` schema are ignored. Safe settings such as `files.associations` remain active.
- **Tasks**: Workspace tasks from `.vscode/tasks.json` and automatic folder-open tasks (`runOn: "folderOpen"`) do not execute; attempting to run one prompts the user to trust the workspace.
- **Debugging**: Launch configurations from `.vscode/launch.json` are blocked until the workspace is trusted.
- **Extensions**: Extension manifests (`package.json`) declare `capabilities.untrustedWorkspaces.supported` (`true`, `false`, or `"limited"` with `restrictedConfigurations`). Extensions with `supported: false` are withheld from activation in Restricted Mode, appear as disabled-by-trust in the Extensions view, and activate automatically without reload once trust is granted.
- **Language servers & workspace tool paths**: Auto-starting language servers or spawning helpers configured via workspace paths is suppressed in Restricted Mode.
- **Settings**: Controlled via `security.workspace.trust.enabled`, `security.workspace.trust.startupPrompt` (`once` | `always` | `never`), `security.workspace.trust.untrustedFiles` (`prompt` | `open` | `newWindow`), and `security.workspace.trust.emptyWindow`.
- **Where it is enforced**: the desktop app (`rustcode_app::runtime::bootstrap_app`) installs the enforcing service backed by `trusted-folders.json`. A `WorkbenchWindow` built directly (headless tools, embedders, tests) starts with `WorkspaceTrustService::assume_trusted()`, which trusts every folder; call `WorkbenchWindow::set_trust_service` with an enforcing service to opt in.

---

## 3. Archive (`.vsix`) & Marketplace Security

`rustcode_ext_host::marketplace` (`ExtensionDownloader`, `ExtensionInstaller`) enforces the following checks before and during `.vsix` extraction:

- **Zip-slip & entry validation**:
  - Uses `ZipFile::enclosed_name()` and explicitly **rejects** (fails installation) any entry rejected by `enclosed_name()` rather than skipping it.
  - Rejects raw entry names containing NUL bytes, ASCII control characters, backslashes (`\`), leading `/`, `.` / `..` components, Windows drive prefixes, UNC paths, or `:` (blocking NTFS Alternate Data Streams such as `file.txt:ads:$DATA`).
  - Rejects ZIP symlink entries (`ZipFile::is_symlink()` or Unix `S_IFLNK` mode `0o120000`).
- **Zip-bomb limits (`VsixUnpackLimits`)**:
  - `VSIX_DEFAULT_MAX_ENTRIES`: **10,000** entries maximum.
  - `VSIX_DEFAULT_MAX_UNCOMPRESSED_BYTES`: **512 MiB** total decompressed payload cap, enforced via bounded `Read::take(remaining + 1)` during extraction so spoofed central-directory headers cannot cause unbounded writes.
  - `VSIX_DEFAULT_MAX_COMPRESSION_RATIO`: **100x** compression ratio cap for entries larger than **64 KiB** (`VSIX_DEFAULT_RATIO_EXEMPT_BYTES`), plus rejection of non-empty payloads claiming zero compressed bytes.
- **Identifier sanitization & atomic install**:
  - Manifest `publisher`, `name`, and `version` are validated against `[A-Za-z0-9._-]` (`+` allowed in `version`), disallowing leading/trailing `.`, `..`, traversal characters, `:`, whitespace, and Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`).
  - Extraction runs inside a unique sibling staging directory (`.staging-...`) with cleanup-on-failure, validates `package.json`, and atomically swaps into the final extension directory. Existing target symlinks/junctions are rejected.
- **Checksum verification**:
  - When marketplace metadata supplies a SHA-256 hash (`sha256`, `hashes.sha256`, or `files.sha256`), `ExtensionDownloader::verify_sha256` verifies the full `.vsix` byte stream before extraction begins.

---

## 4. Path Sandboxing

- **Webview `localResourceRoots`**:
  - `rustcode_ext_host::webview::resolve_webview_local_resource` and `rustcode_workbench::webview::WebviewEditorView` (including the desktop `wry` custom protocol `rustcode-webview://`) enforce `WebviewOptions::local_resource_roots`.
  - Empty `localResourceRoots` blocks all local resource access.
  - Raw and percent-decoded `%2e%2e` / `..` traversal segments, NUL bytes, ADS colons, non-local URI schemes, broken symlinks, and symlinks/junctions canonicalizing outside allowed roots are rejected with `EACCES`.
- **Extension Host FS RPCs (`LanguageFeatureBridge::handle_fs_rpc`)**:
  - Extension-host processes run with unrestricted absolute-path filesystem access when `fs_root` is `None` (matching VS Code's standard node extension host model). When `with_fs_root` is active, path resolution walks and canonicalizes every intermediate step, blocks `..` / drive-relative / ADS escapes, refuses symlink writes (`Value::String` and byte-array writes), and verifies rename source and destination link parents stay within `fs_root`.
- **Remote Server (`rustcode-server`)**:
  - `ServerConfig::fs_roots` (configurable via repeatable `--fs-root <path>`) restricts `fs.*` RPCs (`fs.stat`, `fs.readFile`, `fs.writeFile`, `fs.readDir`, `fs.mkdir`, `fs.delete`, `fs.rename`, `fs.copy`, `fs.realpath`, `fs.watch`) using canonicalized prefixes and symlink validation.
  - `fs.delete` inspects `symlink_metadata` so deleting a symlink/junction unlinks the link itself rather than traversing into the target tree, and `fs.copy` refuses escaping symlinks.

---

## 5. Secret Storage Design (`OsKeyringSecretStorageBackend`)

Secrets stored by `rustcode_platform::os_ux::OsKeyringSecretStorageBackend` follow platform-native storage with versioned fallback envelopes in `<user-data-dir>/secrets/`:

- **Windows**: Encrypted with per-user Windows **DPAPI** (`CryptProtectData` / `CryptUnprotectData` with `CRYPTPROTECT_UI_FORBIDDEN`) and stored in `RCSEC1:<base64>` envelope files. Never written in plaintext, even in `file_backed_only` mode.
- **macOS**: Stored in the login Keychain via `/usr/bin/security add-generic-password -U -s <service> -a <account> -w` / `find-generic-password -w` / `delete-generic-password`.
  - *Documented trade-off*: Falling back to `/usr/bin/security -w <value>` briefly exposes non-NUL secrets in child-process `argv` while `security` executes (matching VS Code's keytar CLI fallback); values with NUL bytes or environments without Keychain access use the `RCSEC0` fallback below.
- **Linux**: Stored via `secret-tool store/lookup/clear` (stdin-piped, avoiding argv exposure) into the desktop Secret Service / GNOME Keyring.
- **Unix headless / `file_backed_only` fallback (`RCSEC0:`)**:
  - When no keyring daemon is active (e.g., CI containers) or in `file_backed_only` mode on Unix, secrets are written with `0600` file permissions in `RCSEC0:<base64>` envelope format (XOR-obfuscated to avoid accidental shoulder-surfing / raw grep exposure). **`RCSEC0` is obfuscation, not cryptographic encryption**; filesystem permissions (`0600`) protect the file on disk.
- **Legacy migration**: Reading a legacy plaintext `.sec` file transparently migrates it on disk to the native keyring or `RCSEC1`/`RCSEC0` envelope on read.

---

## 6. Crash Recovery & Hot Exit

- Dirty buffers and untitled documents are periodically snapshotted (per `files.hotExit`) into `<user-data-dir>/Backups/<workspace-hash>/`. Backups are deleted once buffers are saved or reverted.
- Unhandled Rust panics capture diagnostic crash logs in `<user-data-dir>/crashes/<timestamp>.txt` (version, OS, thread, panic location/message, captured backtrace; note release builds compile with `panic = "abort"` so the hook runs prior to abort) and flush pending editor backups where accessible.

---

## 7. Reporting Vulnerabilities

If you discover a security vulnerability in RustCode:

1. **Do not** open a public GitHub issue with exploit details or proof-of-concept payloads against unreleased fixes.
2. Open a private security advisory in the repository's GitHub **Security -> Advisories** tab (or contact the repository maintainers directly with reproduction steps, affected crate/module, and impact assessment).
3. Include a minimal reproduction case (for example, a crafted `.vsix` generator or path sequence) without sensitive private data.
4. Maintainers will acknowledge receipt, assess severity, coordinate a fix across supported platforms (Windows, Linux, macOS), and credit reporters upon release if desired.
