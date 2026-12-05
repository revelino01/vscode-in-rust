//! Loopback `rustcode-server` binary built from `rustcode-remote` for the E2E remote suite.
//!
//! Named `e2e-rustcode-server` to avoid colliding with `crates/rustcode-remote`'s
//! `rustcode-server` binary inside the shared root workspace.

fn main() {
    std::process::exit(rustcode_remote::cli::run_from_env());
}
