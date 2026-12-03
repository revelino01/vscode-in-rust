//! Single integration-test binary for `rustcode-app` (one link instead of one per file).

#[cfg(feature = "desktop")]
mod goldens;
mod integration_tests;
mod remote_window;
