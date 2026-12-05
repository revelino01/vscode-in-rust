//! Cross-crate Extension Host E2E test binary (`ext_host`).
//!
//! Organized by feature domain:
//! - `rpc_and_node`: RPC transport/errors, commands/window/workspace/env/fs/process APIs,
//!   Node compat polyfills (all 9 modules), VFS/SecretStorage/WebviewView/LogOutput/TreeView
//!   DnD, contribution points, and OSC 633 shell integration.
//! - `runtime_and_profiler`: `ExtHostProfiler`, watchdog, live Node heartbeat, `RuntimeLoop`
//!   restart/crash recovery, file watcher reload, and auto-save.
//! - `marketplace_and_compat`: Marketplace detail HTML, VSIX install/packs/prerelease/profiles,
//!   synthetic top-14 VSIX + Prettier/ESLint/GitLens live workflows, VSIX archive/SHA-256
//!   security, and adversarial VFS/profile/ReDoS/XSS boundaries.

mod ext_host {
    mod marketplace_and_compat;
    mod rpc_and_node;
    mod runtime_and_profiler;
}
