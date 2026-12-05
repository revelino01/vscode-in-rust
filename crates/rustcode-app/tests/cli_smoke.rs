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

fn build_minimal_vsix_file(path: &Path, publisher: &str, name: &str, version: &str) {
    use std::io::Write;
    let file = std::fs::File::create(path).expect("create vsix file");
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored);
    zip.start_file("extension/package.json", opts)
        .expect("start package.json");
    let manifest = format!(
        r#"{{"name":"{name}","publisher":"{publisher}","version":"{version}","categories":["Other"]}}"#
    );
    zip.write_all(manifest.as_bytes()).expect("write manifest");
    zip.finish().expect("finish vsix zip");
}

/// Verifies one-shot CLI parity flags: `-v`, `--status`, `--locate-shell-integration-path`,
/// `--install-extension` / `--list-extensions` / `--uninstall-extension`, `--transient`,
/// `-` stdin capture, and `serve-web` safety refusals.
#[test]
fn cli_extended_commands_smoke() {
    use std::io::Write;
    use std::process::Stdio;

    let tmp = tempfile::tempdir().expect("create temp dir");
    let user_data = tmp.path().join("user-data");
    let ext_dir = tmp.path().join("extensions");

    // Lowercase `-v` prints version.
    let v_short = run_rustcode(["-v"], tmp.path());
    assert!(v_short.status.success());
    assert!(String::from_utf8_lossy(&v_short.stdout).starts_with("rustcode "));

    // `--status` prints version, OS, CPUs, PID, and resolved directories.
    let status = run_rustcode(
        [
            OsStr::new("--status"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
            OsStr::new("--extensions-dir"),
            ext_dir.as_os_str(),
        ],
        tmp.path(),
    );
    assert!(
        status.status.success(),
        "--status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(status_out.contains("Version:"));
    assert!(status_out.contains("Process PID:"));
    assert!(status_out.contains("Portable Mode:"));

    // `--locate-shell-integration-path` creates and returns a real script path.
    let shell_ok = run_rustcode(
        [
            OsStr::new("--locate-shell-integration-path"),
            OsStr::new("pwsh"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
        ],
        tmp.path(),
    );
    assert!(
        shell_ok.status.success(),
        "--locate-shell-integration-path failed: {}",
        String::from_utf8_lossy(&shell_ok.stderr)
    );
    let script_path = Path::new(std::str::from_utf8(&shell_ok.stdout).unwrap().trim());
    assert!(
        script_path.is_file(),
        "expected shell integration script on disk at {}",
        script_path.display()
    );
    let shell_bad = run_rustcode(["--locate-shell-integration-path", "nosuchshell"], tmp.path());
    assert!(!shell_bad.status.success());

    // Extension lifecycle via CLI: install local .vsix -> list w/ versions -> uninstall.
    let vsix_path = tmp.path().join("smoke-ext.vsix");
    build_minimal_vsix_file(&vsix_path, "smokepub", "smoke-ext", "1.2.3");
    let install = run_rustcode(
        [
            OsStr::new("--install-extension"),
            vsix_path.as_os_str(),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
            OsStr::new("--extensions-dir"),
            ext_dir.as_os_str(),
        ],
        tmp.path(),
    );
    assert!(
        install.status.success(),
        "--install-extension failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let list = run_rustcode(
        [
            OsStr::new("--list-extensions"),
            OsStr::new("--show-versions"),
            OsStr::new("--category"),
            OsStr::new("Other"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
            OsStr::new("--extensions-dir"),
            ext_dir.as_os_str(),
        ],
        tmp.path(),
    );
    assert!(list.status.success());
    assert!(
        String::from_utf8_lossy(&list.stdout).contains("smokepub.smoke-ext@1.2.3"),
        "expected installed extension in list output: {}",
        String::from_utf8_lossy(&list.stdout)
    );
    let uninstall = run_rustcode(
        [
            OsStr::new("--uninstall-extension"),
            OsStr::new("smokepub.smoke-ext"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
            OsStr::new("--extensions-dir"),
            ext_dir.as_os_str(),
        ],
        tmp.path(),
    );
    assert!(uninstall.status.success());

    // `--transient` headless run exits 0 cleanly without using caller user-data.
    let transient = run_rustcode(
        ["--headless", "--disable-extensions", "--transient"],
        tmp.path(),
    );
    assert!(
        transient.status.success(),
        "--transient failed: {}",
        String::from_utf8_lossy(&transient.stderr)
    );

    // `-` reads piped stdin into a temporary file and exits 0 in headless mode.
    let mut child = Command::new(rustcode_bin())
        .args([
            OsStr::new("--headless"),
            OsStr::new("--disable-extensions"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
            OsStr::new("-"),
        ])
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rustcode -");
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(b"hello from piped stdin\n").unwrap();
    }
    let stdin_out = child.wait_with_output().expect("wait rustcode -");
    assert!(
        stdin_out.status.success(),
        "rustcode - failed: {}",
        String::from_utf8_lossy(&stdin_out.stderr)
    );

    // `serve-web` requires `--accept-server-license-terms` and refuses insecure non-loopback.
    let no_license = run_rustcode(
        [
            OsStr::new("serve-web"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
        ],
        tmp.path(),
    );
    assert_eq!(no_license.status.code(), Some(2));
    let insecure_bind = run_rustcode(
        [
            OsStr::new("serve-web"),
            OsStr::new("--accept-server-license-terms"),
            OsStr::new("--host"),
            OsStr::new("0.0.0.0"),
            OsStr::new("--without-connection-token"),
            OsStr::new("--user-data-dir"),
            user_data.as_os_str(),
        ],
        tmp.path(),
    );
    assert_eq!(insecure_bind.status.code(), Some(2));
}
