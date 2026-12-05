//! Single integration-test binary for `rustcode-app` (one link instead of one per file).

mod cli_smoke;
mod desktop_wiring;
mod editor_features;
mod ext_host_wiring;
mod remote_window;
#[cfg(feature = "desktop")]
mod render_smoke;
mod terminal_tasks_notebooks_webviews;
mod workbench;
