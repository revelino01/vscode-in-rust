//! Single integration-test binary for `rustcode-app` (one link instead of one per file).

#[cfg(feature = "desktop")]
mod goldens;
mod integration_tests;
mod phase2_live_wiring;
mod phase4_to_6_live_wiring;
mod remote_window;
