//! `rustcode-server`: headless RustCode remote server (see `rustcode_remote::cli`).

fn main() {
    std::process::exit(rustcode_remote::cli::run_from_env());
}
