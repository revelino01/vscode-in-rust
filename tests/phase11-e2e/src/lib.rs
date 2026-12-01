//! Shared helpers for the Phase 11 E2E harness.
#![allow(dead_code)]

use rustcode_app::runtime::{RuntimeLoop, RuntimeLoopConfig};
use rustcode_app::{RustCodeContext, WorkbenchWindow};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Repository root (`.../vscode-in-rust`).
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("tests/phase11-e2e must sit two levels below repo root")
        .to_path_buf()
}

/// RAII temporary directory.
pub struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    pub fn new(prefix: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "{prefix}_{}_{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn write_file(&self, rel: impl AsRef<Path>, content: &str) -> PathBuf {
        let target = self.root.join(rel.as_ref());
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("create parent dirs");
        }
        std::fs::write(&target, content).expect("write temp file");
        target
    }

    pub fn read_file(&self, rel: impl AsRef<Path>) -> String {
        std::fs::read_to_string(self.root.join(rel.as_ref())).expect("read temp file")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A headless window + runtime loop (extensions disabled).
pub fn headless_window() -> (RustCodeContext, WorkbenchWindow, RuntimeLoop) {
    let ctx = RustCodeContext::new();
    let window = ctx.create_window();
    let rt_loop = RuntimeLoop::new(RuntimeLoopConfig {
        disable_extensions: true,
        spawn_ext_host_on_startup: false,
        ..Default::default()
    })
    .expect("runtime loop");
    (ctx, window, rt_loop)
}

/// Tick `rt_loop` until `done` or `timeout`.
pub fn tick_until(
    rt_loop: &mut RuntimeLoop,
    window: &mut WorkbenchWindow,
    timeout: Duration,
    mut done: impl FnMut(&RuntimeLoop, &WorkbenchWindow) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        rt_loop.tick(window);
        if done(rt_loop, window) {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn tool_available(program: &str, arg: &str) -> bool {
    Command::new(program)
        .arg(arg)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn node_available() -> bool {
    tool_available("node", "--version")
}

pub fn git_available() -> bool {
    tool_available("git", "--version")
}

/// Run git in `dir`, panicking with stderr on failure.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Phase11 E2E")
        .env("GIT_AUTHOR_EMAIL", "e2e@rustcode.invalid")
        .env("GIT_COMMITTER_NAME", "Phase11 E2E")
        .env("GIT_COMMITTER_EMAIL", "e2e@rustcode.invalid")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// Initialize a repository with a deterministic identity and `main` branch.
pub fn init_repo(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Phase11 E2E"]);
    git(dir, &["config", "user.email", "e2e@rustcode.invalid"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
}

/// Shell command line that prints `text` on its own line (cross-platform).
pub fn echo_command(text: &str) -> String {
    if cfg!(windows) {
        format!("echo {text}")
    } else {
        format!("printf '%s\\n' '{text}'")
    }
}
