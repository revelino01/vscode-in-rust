---
trigger: always_on
description: "Testing architecture rules for RustCode: organize tests by domain (never by phase), extend the unified Rust/JS/GUI test layout, and avoid standalone harnesses or bespoke runners."
---

# RustCode Testing Architecture Rules

All new and modified tests MUST follow the unified, domain-organized testing format rather than grouping tests by development phase or milestone.

## 1. Organize by Domain — Never by Phase

- **Never** create phase- or milestone-named test directories, crates, files, modules, or test prefixes (no `tests/phase*`, `phase*_*.rs`, `tier*` harnesses, `f17_*`, `t3_*`, etc.).
- Name and group every test by **feature domain** (for example: `workbench`, `editor_features`, `ext_host`, `remote`, `crash_recovery`, `keymap_parity`, `color_tokens`).
- When touching legacy `tests/phase*` files during migration or cleanup, move coverage into the domain layout below instead of expanding phase-grouped harnesses.

## 2. Rust Unit, Integration & E2E Layout (Single Workspace)

- **Unit tests**: Place inline `#[cfg(test)]` modules inside `crates/<crate>/src/`.
- **Crate integration tests**: Add modules under the crate's single consolidated `tests/main.rs` (`autotests = false`, `[[test]] name = "integration"`) rather than creating new standalone integration test binaries. Set `test = false` on `[[bin]]` targets that contain no unit tests.
- **Cross-crate E2E tests**: Add tests to the single root-workspace E2E crate `tests/e2e/` (`default = []`, opt-in `desktop` feature) inside its domain `[[test]]` binaries:
  - `workbench` — editor, LSP/DAP/Git, snippets, DnD, tasks, accessibility/i18n, migration.
  - `ext_host` — RPC APIs, Node compat, profiler/watchdog, marketplace/profiles, compat workflows.
  - `remote` — isolated binary for tests mutating `RUSTCODE_SSH_BIN` / `FAKE_SSH_*` env vars.
  - `crash_recovery` — isolated binary for tests installing a process-global `std::panic::set_hook`.
- **No standalone Cargo workspaces under `tests/`**: Never add extra `[workspace]` manifests or `Cargo.lock` files under `tests/`, and never set `default = ["desktop"]` on `tests/e2e` (which forces workspace-wide desktop feature unification).
- **CLI smoke tests**: Tests invoking `env!("CARGO_BIN_EXE_rustcode")` belong in `crates/rustcode-app/tests/cli_smoke.rs` and MUST pass `--headless` (gating zero-arg headless stdout assertions behind `#[cfg(not(feature = "desktop"))]`) so `--features desktop` runs never hang opening an OS window.
- **Shared test utilities**: Reuse `tempfile::tempdir()` instead of adding new hand-rolled `TempDirGuard` / `TempTestDir` structs, and keep shared external dependency versions in root `[workspace.dependencies]`.

## 3. JavaScript Tests (`tests/js/` + Node 22 `node:test`)

- **Never place tests inside `ext-host-js/`**: `ext-host-js/` is runtime-only code shipped in release bundles. Put all JS tests under `tests/js/` (for example `tests/js/ext-host/*.test.js` and `tests/js/<domain>.test.js`).
- **Use Node 22's built-in test runner**: Write all JS tests with `node:test` (`describe`, `test`, hooks) and `node:assert/strict`, sharing helpers from `tests/js/helpers.js`, so every JS test runs via `node --test "tests/js/**/*.test.js"`.
- **No bespoke runners or npm test frameworks**: Do not add custom `runner.js` wrappers, custom TAP suites, `--filter` parsers, or external JS test dependencies (`jest`, `vitest`, etc.).

## 4. GUI, Golden Screenshots & Benchmarks

- **Live GUI E2E**: Add interactive window/input/text/frame-pacing scenarios as JSON scripts in `tests/gui/scripts/` executed via `--test-driver` and `scripts/gui-test.js`. Keep parity fixtures in `tests/gui/fixtures/` and gitignored outputs in `tests/gui/output/`.
- **Golden screenshots**: Use Rust's shared PNG codec/differ (`rustcode-platform` + `DriverStep::AssertGolden`) against the single canonical baseline directory `tests/goldens/<linux|macos|windows>/`. Do not introduce parallel JS PNG differs or alternate OS directory naming (`win32`/`darwin`).
- **Headless render smoke**: Keep fast headless WGPU render checks in `crates/rustcode-app/tests/render_smoke.rs`; they must assert non-flat rendering without writing files during `cargo test`.
- **Benchmarks**: Extend the 3 canonical benchmarks (`perf_budgets`, `soak`, `editor_perf`) instead of adding overlapping benchmark binaries. Pass isolated temp `--user-data-dir` and `--disable-extensions` when spawning `rustcode --headless` in benchmarks.

## 5. Behavioral Testing Only

- **No doc- or CI-scraping tests**: Do not write tests that grep `README.md`, `docs/*.md`, `rustcode-implementation-plan.md`, or `.github/workflows/*.yml` for historical headings, checkboxes, or runner paths.
- **No cross-language source-string scraping**: Do not read `.js` source files from Rust tests with `.contains(...)`; test JS exports and behavior directly in `tests/js/` via `node --test`.
