//! CLI binary smoke tests for the `rustcode` executable.
//!
//! Invokes `env!("CARGO_BIN_EXE_rustcode")` directly with `--headless`, isolated temporary
//! `--user-data-dir`, and `--disable-extensions` so `--features desktop` test runs never hang
//! opening a live OS window.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output};

fn rustcode_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rustcode")
}

fn run_rustcode<I, S>(args: I, cwd: &Path) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(rustcode_bin())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("failed to execute rustcode binary")
}

/// Verifies `rustcode --headless` bootstraps, renders a scene, and exits with status 0.
#[test]
fn cli_bootstrap_exits_zero() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let user_data = tmp.path().join("user-data");

    let output = run_rustcode(
        [
            OsStr::new("--headless"),
            OsStr::new("--disable-extensions"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
        ],
        tmp.path(),
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "rustcode CLI exited with {:?}, stderr={stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("Rendered GPUI Scene:"),
        "expected rendered scene summary in stdout, got: {stdout}"
    );
    assert!(
        stdout.contains("Bootstrap completed successfully."),
        "expected bootstrap completion in stdout, got: {stdout}"
    );
}

/// Verifies CLI behavior across `--headless`, `--version`, `--help`, invalid flags, and
/// (in headless-only builds) zero-argument startup.
#[test]
fn cli_smoke_all_flags() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let user_data = tmp.path().join("user-data");

    // In desktop builds, zero arguments launch the live OS window (`StartupMode::Desktop`)
    // and block until closed; only assert zero-arg headless bootstrap when `desktop` is off.
    #[cfg(not(feature = "desktop"))]
    {
        let zero = run_rustcode(Vec::<&str>::new(), tmp.path());
        assert!(
            zero.status.success(),
            "zero-arg CLI failed: {}",
            String::from_utf8_lossy(&zero.stderr)
        );
        let zero_out = String::from_utf8_lossy(&zero.stdout);
        assert!(
            zero_out.contains("Rendered GPUI Scene:")
                && zero_out.contains("Bootstrap completed successfully."),
            "zero-arg headless contract broken: {zero_out}"
        );
    }

    let headless = run_rustcode(
        [
            OsStr::new("--headless"),
            OsStr::new("--disable-extensions"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
        ],
        tmp.path(),
    );
    assert!(
        headless.status.success(),
        "--headless failed: {}",
        String::from_utf8_lossy(&headless.stderr)
    );
    let headless_out = String::from_utf8_lossy(&headless.stdout);
    assert!(
        headless_out.contains("Rendered GPUI Scene:")
            && headless_out.contains("Bootstrap completed successfully."),
        "unexpected --headless stdout: {headless_out}"
    );

    let version = run_rustcode(["--version"], tmp.path());
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("rustcode "));

    let help = run_rustcode(["--help"], tmp.path());
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: rustcode"));

    let bogus = run_rustcode(["--bogus-flag"], tmp.path());
    assert!(!bogus.status.success());
    assert!(!String::from_utf8_lossy(&bogus.stderr).trim().is_empty());

    let missing_goto = run_rustcode(["--goto"], tmp.path());
    assert!(!missing_goto.status.success());
}

/// Verifies `rustcode --headless` opens a workspace/file path cleanly and exits 0.
#[test]
fn cli_binary_headless_smoke() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let user_data = tmp.path().join("user-data");
    let sample_file = tmp.path().join("hello.rs");
    std::fs::write(&sample_file, "fn main() {}\n").expect("write sample file");

    let output = run_rustcode(
        [
            OsStr::new("--headless"),
            OsStr::new("--disable-extensions"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
            sample_file.as_os_str(),
        ],
        tmp.path(),
    );
    assert!(
        output.status.success(),
        "rustcode CLI headless smoke failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Rendered GPUI Scene:")
            && stdout.contains("Bootstrap completed successfully."),
        "unexpected CLI stdout: {stdout}"
    );
}
