//! `rustcode-server` built from the `rustcode-remote` library for the Phase 11 harness.

fn main() {
    std::process::exit(rustcode_remote::cli::run_from_env());
}
