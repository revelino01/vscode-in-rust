# Releasing RustCode

This is the maintainer guide for cutting a release, the secrets the release workflow uses, and
the update feed the built-in updater reads.

## Cutting a release

1. Bump `version` in every `crates/*/Cargo.toml` (they share one version) and update
   `CHANGELOG.md`.
2. Commit, then tag and push: `git tag -a v1.2.3 -m "RustCode 1.2.3" && git push origin v1.2.3`.
   Tags with a pre-release suffix (`v1.3.0-beta.1`) publish to the **insiders** channel and are
   marked as pre-releases; plain versions publish to **stable**.
3. `.github/workflows/release.yml` then builds `win32-x64`, `linux-x64`, and universal macOS
   (`aarch64-apple-darwin` + `x86_64-apple-darwin`):
   - builds `rustcode` and `rustcode-server` with `--features rustcode-app/desktop`;
   - packages portable bundles with `scripts/package.sh` / `scripts/package.ps1`
     (`.zip` on Windows, `.tar.gz` on Linux and per-arch `darwin-arm64` / `darwin-x64` for the
     self-update feed) and runs a `--version` + `--smoke-screenshot` sanity check;
   - builds installers with `scripts/package-installers.sh` / `scripts/package-installers.ps1`:
     Inno Setup `.exe`, WiX `.msi` and `winget` manifests on Windows; `.deb`, `.rpm` and
     `.AppImage` on Linux; universal (`arm64` + `x86_64` via `lipo`) `RustCode.app.zip` and
     `RustCode-<version>-macos-universal.dmg` on macOS; plus a merged `SHA256SUMS`.
4. The `publish` job builds `rustcode-update-tool`, creates deltas from the previous release's
   packages, writes `manifest-<channel>.json`, signs it, and publishes everything as a GitHub
   Release.

To rebuild an existing tag, run the workflow manually with the `tag` input.

## Secrets

All are optional; without them the build succeeds and the logs say what is unsigned.

| Secret | Used for |
|---|---|
| `UPDATE_SIGNING_KEY` | Base64 Ed25519 seed that signs the update manifest. Without it clients see the update but will not install it. |
| `WINDOWS_SIGNING_CERT_BASE64`, `WINDOWS_SIGNING_CERT_PASSWORD` | Authenticode `.pfx` for `signtool` (binaries, `.exe`, `.msi`). |
| `MACOS_SIGNING_IDENTITY` | e.g. `Developer ID Application: Example (TEAMID)`; hardened-runtime `codesign` with `packaging/macos/entitlements.plist`. Without it the app is ad-hoc signed. |
| `MACOS_CERT_BASE64`, `MACOS_CERT_PASSWORD` | `.p12` imported into a temporary keychain on the runner. |
| `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD` | `notarytool` notarization and stapling of the `.dmg`. |
| `LINUX_GPG_KEY`, `LINUX_GPG_PASSPHRASE` | Detached ASCII-armored signatures (`.asc`) for `.deb`, `.rpm` and `.AppImage`. |

## Update signing key

The updater trusts exactly one Ed25519 public key, compiled in from
`resources/update-public-key.txt` (base64, 32 bytes). Builds with an empty file can check for
updates but never install them.

Generate a key pair once:

```bash
cargo run --release -p rustcode-app --bin rustcode-update-tool -- keygen --private-out update-signing-key.txt
```

The command prints the public key: put it in `resources/update-public-key.txt` and commit it.
Store the contents of `update-signing-key.txt` as the `UPDATE_SIGNING_KEY` repository secret, then
delete the file. Rotating the key means shipping a release signed with the old key that embeds the
new public key, so existing installs can follow.

## Update feed

Clients read `<update.feedUrl>/manifest-<update.channel>.json` and its detached signature
`manifest-<channel>.json.sig` (base64 of the 64-byte Ed25519 signature over the exact file bytes).
The default feed URL is `https://github.com/revelino01/vscode-in-rust/releases/latest/download`,
so the latest non-prerelease GitHub Release serves the stable manifest.

```json
{
  "version": "1.2.3",
  "pub_date": "2026-12-02",
  "notes": "Release notes (Markdown)",
  "platforms": {
    "linux-x64": {
      "url": "https://github.com/.../rustcode-1.2.3-linux-x86_64.tar.gz",
      "sha256": "<hex>",
      "size": 12345678,
      "deltas": {
        "1.2.2": { "url": "https://github.com/.../linux-x64-1.2.2-to-1.2.3.delta", "sha256": "<hex>", "size": 123456 }
      }
    }
  }
}
```

Deltas use the `RCDELTA1` format (`crates/rustcode-app/src/updater/delta.rs`): source and
target SHA-256 in the header, then a deflate-compressed list of COPY/INSERT operations. A client
uses a delta only when it still has the package of its current version cached under
`<user data>/updates/cache/`; otherwise, or if the delta fails verification, it downloads the full
package.

Manual tooling:

```bash
rustcode-update-tool make-delta old.tar.gz new.tar.gz old-to-new.delta
rustcode-update-tool apply-delta old.tar.gz old-to-new.delta check.tar.gz
rustcode-update-tool manifest --version 1.2.3 --base-url <url> --out manifest-stable.json \
    --platform linux-x64=rustcode-1.2.3-linux-x86_64.tar.gz \
    --delta linux-x64:1.2.2=linux-x64-1.2.2-to-1.2.3.delta
rustcode-update-tool sign manifest-stable.json            # reads UPDATE_SIGNING_KEY
rustcode-update-tool verify manifest-stable.json --public-key <base64>
```

## How clients update

- `update.mode`: `none`, `manual` (only **Check for Updates...**), `start` (once at startup),
  `default` (startup and every 6 hours). Development (debug) builds never check automatically,
  and `RUSTCODE_DISABLE_UPDATES=1` turns automatic checks off.
- `update.channel`: `stable` or `insiders`; `update.feedUrl` overrides the feed. These settings
  are application-scoped: workspace settings cannot change them.
- Self-updates are only attempted for archive or per-user installs the user can write to.
  Package-manager installs (deb/rpm under `/usr` or `/opt`, Flatpak, AppImage) and read-only
  installs show "update available" instead.
- A verified update is extracted to `<user data>/updates/<version>/`. **Restart to Update**
  flushes hot-exit backups, starts the new binary with `RUSTCODE_APPLY_UPDATE_FROM/_TO`, and exits;
  that helper moves the old install to `<root>.old`, moves the new one into place (copying when the
  staging dir is on another volume), restores the old install if anything fails, and relaunches
  RustCode.
