# Contributing to RustCode

Welcome! RustCode is a community-driven project to build the fastest, lightest VS Code compatible editor in Rust.

## Development Setup

1. **Prerequisites**:
   - Rust toolchain (`rustc`, `cargo` 1.80+, `rustfmt`, `clippy`)
   - Node.js **22+** (built-in `node:test` runner and extension host runtime)
   - `git`
   - **Linux desktop / headless GUI dependencies (Ubuntu/Debian)**:
     ```bash
     sudo apt-get install -y --no-install-recommends \
       pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
       librsvg2-dev libxdo-dev libasound2-dev libxkbcommon-dev libxkbcommon-x11-dev \
       libssl-dev xvfb mesa-vulkan-drivers libgl1-mesa-dri fonts-dejavu-core fonts-noto-cjk
     ```

2. **Clone & Run**:
   ```bash
   git clone https://github.com/revelino01/vscode-in-rust.git
   cd vscode-in-rust
   cargo test
   cargo run -p rustcode-app
   ```

3. **Crate Guidelines**:
   - `rustcode-base`: Zero external heavy dependencies. Keep primitives clean.
   - `rustcode-editor`: Piece Table algorithms must maintain O(log n) complexity and full unit test coverage.
   - `rustcode-ext-host`: Ensure MessagePack and JSON serialization remain binary-compatible with `ext-host-js/`.

## Testing & Verification

All tests are organized by feature domain across a single Cargo workspace and Node 22's built-in test runner. Follow [.agents/rules/testing.md](../.agents/rules/testing.md) when adding or updating tests (no phase-named harnesses, no tests inside `ext-host-js/`, behavioral tests only).

Use the **4 canonical commands**:

```bash
# 1. Fast inner loop (9 default-member crates: unit + consolidated crate integration tests)
cargo test

# 2. Full Rust workspace including cross-crate E2E in tests/e2e/
cargo test --workspace
cargo test-all                           # alias in .cargo/config.toml: --workspace --features desktop

# 3. All JavaScript tests (ext-host APIs, node-compat, keymap parity, color tokens)
node --test "tests/js/**/*.test.js"      # or: npm test

# 4. Live desktop GUI driver E2E + Rust golden PNG assertions (auto-wraps xvfb-run on Linux)
node scripts/gui-test.js                 # or: npm run test:gui
node scripts/gui-test.js --syntax-check  # fast check without building
```

Remote loopback tests live in `tests/e2e` (`--test remote`) and build their own `e2e-rustcode-server` and `fake-ssh` stand-ins, so Remote-SSH, TCP-tunnel, and stdio loopback tests need neither `sshd` nor Docker.

## Code Style

- Format new or modified Rust code with `cargo fmt` and run strict Clippy aliases (`cargo lint` and `cargo lint-headless` from `.cargo/config.toml`).
- Keep diffs focused and cleanly documented.
