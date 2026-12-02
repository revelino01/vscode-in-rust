# Security Policy

## Supported versions

Security fixes are released for the latest `1.x` release. Update through the built-in updater or
your package manager.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub's
[private vulnerability reporting](https://github.com/revelino01/vscode-in-rust/security/advisories/new)
rather than in public issues. Include the RustCode version, operating system, steps to reproduce,
and the impact you observed.

## How RustCode protects you

[docs/security.md](docs/security.md) describes the threat model and the controls: Workspace Trust
and Restricted Mode, `.vsix` archive validation, webview and remote file-system sandboxes,
encrypted secret storage, and signed updates ([docs/release.md](docs/release.md)).
