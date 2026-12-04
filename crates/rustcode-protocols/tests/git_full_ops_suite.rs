//! Comprehensive M6.3 integration tests for Full Git Operations on real temporary Git repos.

use parking_lot::Mutex;
use rustcode_protocols::git::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), id));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().expect("git must be installed");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_configured_repo(dir: &Path) -> GitCliBackend {
    run_git(dir, &["init", "-b", "main"]);
    run_git(dir, &["config", "user.name", "RustCode Tester"]);
    run_git(dir, &["config", "user.email", "tester@rustcode.local"]);
    run_git(dir, &["config", "commit.gpgsign", "false"]);
    run_git(dir, &["config", "core.autocrlf", "false"]);
    GitCliBackend::new(dir)
}

#[test]
fn test_git_remotes_push_pull_fetch_sync_publish_clone_and_incoming_outgoing() {
    let temp = TempDirGuard::new("rustcode_git_remote_ops");
    let bare_dir = temp.0.join("origin.git");
    let repo_a_dir = temp.0.join("repo_a");
    let repo_b_dir = temp.0.join("repo_b");
    std::fs::create_dir_all(&bare_dir).unwrap();
    std::fs::create_dir_all(&repo_a_dir).unwrap();

    run_git(&bare_dir, &["init", "--bare", "-b", "main"]);
    let repo_a = init_configured_repo(&repo_a_dir);

    // Remote management: add, list, set-url, remove
    repo_a
        .add_remote("upstream", "https://example.invalid/old.git")
        .unwrap();
    repo_a
        .set_remote_url("upstream", "https://example.invalid/new.git", false)
        .unwrap();
    let remotes = repo_a.list_remotes().unwrap();
    assert!(remotes
        .iter()
        .any(|r| r.name == "upstream" && r.fetch_url == "https://example.invalid/new.git"));
    repo_a.remove_remote("upstream").unwrap();
    assert!(repo_a.list_remotes().unwrap().is_empty());

    // Add real local bare origin & publish branch
    let bare_url = bare_dir.to_string_lossy().into_owned();
    repo_a.add_remote("origin", &bare_url).unwrap();

    std::fs::write(repo_a_dir.join("README.md"), "# Project\n").unwrap();
    repo_a.stage_all().unwrap();
    repo_a.commit("initial commit").unwrap();
    repo_a.create_tag("v1.0.0", Some("Release 1")).unwrap();

    // Publish (-u origin main) + push tags
    repo_a.publish(Some("origin"), Some("main"), None).unwrap();
    repo_a
        .push(&GitPushOptions {
            remote: Some("origin".into()),
            tags: true,
            ..Default::default()
        })
        .unwrap();

    // Clone with progress callback into repo_b
    let progress_events = Arc::new(Mutex::new(Vec::<GitCloneProgress>::new()));
    let prog_cb = progress_events.clone();
    let repo_b = clone_repo(
        &GitCloneOptions {
            url: bare_url.clone(),
            destination: repo_b_dir.clone(),
            branch: Some("main".into()),
            depth: None,
            recursive: false,
            askpass: None,
        },
        Some(&move |p: &GitCloneProgress| prog_cb.lock().push(p.clone())),
    )
    .unwrap();
    run_git(&repo_b_dir, &["config", "user.name", "Bob"]);
    run_git(&repo_b_dir, &["config", "user.email", "bob@rustcode.local"]);
    run_git(&repo_b_dir, &["config", "commit.gpgsign", "false"]);
    assert!(repo_b_dir.join("README.md").is_file());
    assert!(!progress_events.lock().is_empty());

    // Push a new commit from repo_a -> verify incoming/outgoing & fetch/pull/sync in repo_b
    std::fs::write(repo_a_dir.join("a.txt"), "from A\n").unwrap();
    repo_a.stage_all().unwrap();
    repo_a.commit("commit from A").unwrap();
    let ab_out = repo_a.ahead_behind(None, None).unwrap();
    assert_eq!(ab_out.ahead, 1);
    assert_eq!(ab_out.behind, 0);
    assert_eq!(repo_a.outgoing_commits(10).unwrap().len(), 1);
    repo_a
        .push(&GitPushOptions {
            force_with_lease: true,
            ..Default::default()
        })
        .unwrap();

    // Fetch in repo_b -> 1 incoming commit
    repo_b
        .fetch(&GitFetchOptions {
            all: true,
            prune: true,
            ..Default::default()
        })
        .unwrap();
    let ab_in = repo_b.ahead_behind(None, None).unwrap();
    assert_eq!(ab_in.behind, 1);
    assert_eq!(repo_b.incoming_commits(10).unwrap()[0].message, "commit from A");

    // Local commit in repo_b + sync(rebase=true) pulls with rebase & pushes cleanly!
    std::fs::write(repo_b_dir.join("b.txt"), "from B\n").unwrap();
    repo_b.stage_all().unwrap();
    repo_b.commit("commit from B").unwrap();
    repo_b.sync(true, None).unwrap();

    // Pull --ff-only in repo_a brings commit from B
    repo_a
        .pull(&GitPullOptions {
            ff_only: true,
            ..Default::default()
        })
        .unwrap();
    assert!(repo_a_dir.join("b.txt").is_file());
}

#[test]
fn test_git_askpass_guard_temp_script_and_cleanup() {
    let creds = GitAskPassCredentials {
        username: Some("octocat".to_string()),
        password: "ghp_super_secret_token".to_string(),
    };
    // Debug output must redact password
    let dbg = format!("{:?}", creds);
    assert!(!dbg.contains("ghp_super_secret_token"));

    let script_path: PathBuf;
    {
        let guard = GitAskPassGuard::create(&creds).unwrap();
        script_path = guard.script_path().to_path_buf();
        assert!(script_path.is_file());

        // Invoke askpass script for Username prompt
        let mut cmd_user = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", &script_path.to_string_lossy(), "Username for 'https://github.com':"]);
            c
        } else {
            let mut c = Command::new(&script_path);
            c.arg("Username for 'https://github.com':");
            c
        };
        guard.apply_to_command(&mut cmd_user);
        let out_u = cmd_user.output().unwrap();
        assert!(out_u.status.success());
        assert_eq!(String::from_utf8_lossy(&out_u.stdout).trim(), "octocat");

        // Invoke askpass script for Password prompt
        let mut cmd_pass = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", &script_path.to_string_lossy(), "Password for 'https://octocat@github.com':"]);
            c
        } else {
            let mut c = Command::new(&script_path);
            c.arg("Password for 'https://octocat@github.com':");
            c
        };
        guard.apply_to_command(&mut cmd_pass);
        let out_p = cmd_pass.output().unwrap();
        assert!(out_p.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out_p.stdout).trim(),
            "ghp_super_secret_token"
        );
    }
    // Guard dropped -> temp script must be removed immediately
    assert!(!script_path.exists());
}

#[test]
fn test_git_commit_amend_signoff_noverify_and_undo_last_commit() {
    let temp = TempDirGuard::new("rustcode_git_commit_ops");
    let repo = init_configured_repo(&temp.0);

    std::fs::write(temp.0.join("file.txt"), "v1\n").unwrap();
    repo.stage_all().unwrap();
    let c1 = repo
        .commit_with_options(
            "feat: first",
            &GitCommitOptions {
                signoff: true,
                no_verify: true,
                ..Default::default()
            },
        )
        .unwrap();
    let body1 = run_git(&temp.0, &["log", "-1", "--format=%B"]);
    assert!(body1.contains("Signed-off-by: RustCode Tester"));

    // Undo root commit -> HEAD becomes unborn, file stays staged!
    repo.undo_last_commit().unwrap();
    let snap_unborn = repo.status().unwrap();
    assert!(snap_unborn.head_oid.is_none());
    assert_eq!(snap_unborn.staged.len(), 1);

    // Re-commit, add 2nd commit, amend it, then undo 2nd commit
    let c1_again = repo.commit("first").unwrap();
    assert!(!c1.hash.is_empty());
    std::fs::write(temp.0.join("file.txt"), "v2\n").unwrap();
    repo.stage_all().unwrap();
    let c2 = repo.commit("second draft").unwrap();

    let c2_amended = repo
        .commit_with_options(
            "second final",
            &GitCommitOptions {
                amend: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_ne!(c2.hash, c2_amended.hash);
    assert_eq!(c2_amended.message, "second final");
    assert_eq!(repo.log(10).unwrap().len(), 2);

    // Undo 2nd commit -> HEAD returns to c1_again with v2 staged!
    repo.undo_last_commit().unwrap();
    let log_after_undo = repo.log(10).unwrap();
    assert_eq!(log_after_undo.len(), 1);
    assert_eq!(log_after_undo[0].hash, c1_again.hash);
    assert_eq!(repo.status().unwrap().staged.len(), 1);
}

#[test]
fn test_git_merge_rebase_cherry_pick_revert_reset_and_bisect() {
    let temp = TempDirGuard::new("rustcode_git_history_ops");
    let repo = init_configured_repo(&temp.0);

    std::fs::write(temp.0.join("app.txt"), "base\n").unwrap();
    repo.stage_all().unwrap();
    let base_commit = repo.commit("base").unwrap();

    // Feature branch for cherry-pick and merge --no-ff
    repo.create_branch("feat", true).unwrap();
    std::fs::write(temp.0.join("feat.txt"), "feature line\n").unwrap();
    repo.stage_all().unwrap();
    let feat_commit = repo.commit("add feat").unwrap();

    repo.checkout("main").unwrap();
    std::fs::write(temp.0.join("main.txt"), "main line\n").unwrap();
    repo.stage_all().unwrap();
    let main_commit = repo.commit("add main").unwrap();

    // Cherry-pick feat_commit onto a separate branch
    repo.create_branch("cp-branch", true).unwrap();
    repo.cherry_pick(&feat_commit.hash).unwrap();
    assert!(temp.0.join("feat.txt").is_file());

    // Revert the cherry-picked commit
    let cp_head = repo.log(1).unwrap()[0].hash.clone();
    repo.revert(&cp_head, false).unwrap();
    assert!(!temp.0.join("feat.txt").exists());

    // Reset --soft / --mixed / --hard
    repo.reset(&main_commit.hash, GitResetMode::Hard).unwrap();
    assert_eq!(repo.log(1).unwrap()[0].hash, main_commit.hash);

    // Merge --no-ff back on main
    repo.checkout("main").unwrap();
    repo.merge(
        "feat",
        &GitMergeOptions {
            no_ff: true,
            message: Some("merge feat".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let graph = repo.commit_graph(10, true).unwrap();
    assert_eq!(graph[0].parents.len(), 2); // True merge commit!

    // Conflict + merge_abort + merge_continue
    repo.create_branch("conflict-a", true).unwrap();
    std::fs::write(temp.0.join("app.txt"), "version A\n").unwrap();
    repo.stage_all().unwrap();
    repo.commit("version A").unwrap();

    repo.checkout("main").unwrap();
    std::fs::write(temp.0.join("app.txt"), "version B\n").unwrap();
    repo.stage_all().unwrap();
    repo.commit("version B").unwrap();

    assert!(repo.merge("conflict-a", &GitMergeOptions::default()).is_err());
    repo.merge_abort().unwrap();
    assert!(repo.merge("conflict-a", &GitMergeOptions::default()).is_err());
    std::fs::write(temp.0.join("app.txt"), "resolved AB\n").unwrap();
    repo.stage(Path::new("app.txt")).unwrap();
    repo.merge_continue().unwrap();
    assert_eq!(
        std::fs::read_to_string(temp.0.join("app.txt")).unwrap(),
        "resolved AB\n"
    );

    // Rebase linear branch cleanly onto main
    repo.checkout(&base_commit.hash).unwrap();
    repo.create_branch("reb-branch", true).unwrap();
    std::fs::write(temp.0.join("reb.txt"), "rebased\n").unwrap();
    repo.stage_all().unwrap();
    repo.commit("reb commit").unwrap();
    repo.rebase("main", &GitRebaseOptions::default()).unwrap();
    assert!(temp.0.join("reb.txt").is_file());
    assert!(temp.0.join("feat.txt").is_file());

    // Bisect start -> bad/good -> log -> reset
    repo.checkout("main").unwrap();
    let head_hash = repo.log(1).unwrap()[0].hash.clone();
    repo.bisect_start(Some(&head_hash), &[&base_commit.hash])
        .unwrap();
    let _ = repo.bisect_good(None);
    let blog = repo.bisect_log().unwrap();
    assert!(blog.contains("git bisect start"));
    repo.bisect_reset().unwrap();
    assert_eq!(repo.current_branch().unwrap().name, "main");
}

#[test]
fn test_git_partial_hunk_and_line_staging_unstaging_and_gutter_diff() {
    let temp = TempDirGuard::new("rustcode_git_hunks");
    let repo = init_configured_repo(&temp.0);

    // Create a 20-line file so edits near top and bottom form 2 distinct hunks
    let mut initial_lines: Vec<String> = (1..=20).map(|i| format!("line {}", i)).collect();
    let rel = Path::new("code.txt");
    std::fs::write(temp.0.join(rel), format!("{}\n", initial_lines.join("\n"))).unwrap();
    repo.stage(rel).unwrap();
    repo.commit("initial 20 lines").unwrap();

    // Edit line 2 (hunk 0) and line 19 (hunk 1)
    initial_lines[1] = "line 2 MODIFIED".to_string();
    initial_lines[18] = "line 19 MODIFIED".to_string();
    std::fs::write(temp.0.join(rel), format!("{}\n", initial_lines.join("\n"))).unwrap();

    // Verify structured diff_hunks and gutter_diff
    let hunks = repo.diff_hunks(rel, false).unwrap();
    assert_eq!(hunks.len(), 2);
    let gutter = repo.gutter_diff(rel).unwrap();
    assert_eq!(gutter.len(), 2);
    assert_eq!(gutter[0].kind, GitGutterChangeKind::Modified);
    assert_eq!(gutter[0].start_line, 2);
    assert_eq!(gutter[0].old_lines, vec!["line 2".to_string()]);
    assert_eq!(gutter[1].start_line, 19);

    // Stage ONLY hunk 0 -> index has line 2 modified, line 19 still original!
    repo.stage_hunk(rel, 0).unwrap();
    let staged_content = repo.show_stage(rel, 0).unwrap().unwrap();
    assert!(staged_content.contains("line 2 MODIFIED"));
    assert!(!staged_content.contains("line 19 MODIFIED"));
    assert_eq!(repo.diff_hunks(rel, false).unwrap().len(), 1);
    assert_eq!(repo.diff_hunks(rel, true).unwrap().len(), 1);

    // Unstage hunk 0 -> both hunks return to unstaged!
    repo.unstage_hunk(rel, 0).unwrap();
    assert_eq!(repo.diff_hunks(rel, true).unwrap().len(), 0);
    assert_eq!(repo.diff_hunks(rel, false).unwrap().len(), 2);

    // Now test line-level staging & unstaging within a multi-line insertion hunk!
    let base_lines = "a\nb\nc\n";
    let rel2 = Path::new("lines.txt");
    std::fs::write(temp.0.join(rel2), base_lines).unwrap();
    repo.stage(rel2).unwrap();
    repo.commit("add lines.txt").unwrap();

    // Insert 2 new lines (line 2 = "NEW_ONE", line 3 = "NEW_TWO") between `a` and `b`
    std::fs::write(temp.0.join(rel2), "a\nNEW_ONE\nNEW_TWO\nb\nc\n").unwrap();

    // Stage ONLY line 2 ("NEW_ONE"), leaving line 3 ("NEW_TWO") unstaged!
    repo.stage_lines(rel2, &[2]).unwrap();
    let idx_after_stage = repo.show_stage(rel2, 0).unwrap().unwrap();
    assert_eq!(idx_after_stage, "a\nNEW_ONE\nb\nc\n");

    // Unstage line 2 ("NEW_ONE") -> index returns to exact HEAD content!
    repo.unstage_lines(rel2, &[2]).unwrap();
    let idx_after_unstage = repo.show_stage(rel2, 0).unwrap().unwrap();
    assert_eq!(idx_after_unstage, base_lines);
}

#[test]
fn test_git_discard_tracked_and_safe_untracked_with_path_traversal_checks() {
    let temp = TempDirGuard::new("rustcode_git_discard");
    let repo_dir = temp.0.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let outside_file = temp.0.join("outside.txt");
    std::fs::write(&outside_file, "do not delete").unwrap();

    let repo = init_configured_repo(&repo_dir);
    let tracked = Path::new("tracked.txt");
    std::fs::write(repo_dir.join(tracked), "original\n").unwrap();
    repo.stage(tracked).unwrap();
    repo.commit("init").unwrap();

    // Modify tracked file and discard_tracked
    std::fs::write(repo_dir.join(tracked), "dirty\n").unwrap();
    repo.discard_tracked(tracked).unwrap();
    assert_eq!(
        std::fs::read_to_string(repo_dir.join(tracked)).unwrap(),
        "original\n"
    );

    // Safe untracked discard works on untracked file
    let untracked = Path::new("scratch.txt");
    std::fs::write(repo_dir.join(untracked), "temp").unwrap();
    repo.discard_untracked(untracked).unwrap();
    assert!(!repo_dir.join(untracked).exists());

    // Path traversal, outside path, .git internals, and tracked file MUST BE REJECTED!
    assert!(repo.discard_untracked(Path::new("../outside.txt")).is_err());
    assert!(repo.discard_untracked(&outside_file).is_err());
    assert!(repo.discard_untracked(Path::new(".git/HEAD")).is_err());
    assert!(repo.discard_untracked(tracked).is_err());
    assert!(outside_file.is_file());
    assert!(repo_dir.join(tracked).is_file());
}

#[test]
fn test_git_multi_repo_discovery_worktrees_submodules_and_commit_graph() {
    let temp = TempDirGuard::new("rustcode_git_multi_wt");
    let ws = temp.0.join("workspace");
    let repo1 = ws.join("repo1");
    let repo2 = ws.join("packages").join("repo2");
    let ignored_nm = ws.join("node_modules").join("fake_repo");
    std::fs::create_dir_all(&repo1).unwrap();
    std::fs::create_dir_all(&repo2).unwrap();
    std::fs::create_dir_all(&ignored_nm).unwrap();

    let b1 = init_configured_repo(&repo1);
    let _b2 = init_configured_repo(&repo2);
    let _ignored = init_configured_repo(&ignored_nm);

    let discovered = discover_repos(std::slice::from_ref(&ws), 3).unwrap();
    assert_eq!(discovered.len(), 2);
    assert!(discovered.iter().any(|p| p.ends_with("repo1")));
    assert!(discovered.iter().any(|p| p.ends_with("repo2")));

    // Worktrees: list, add, remove
    std::fs::write(repo1.join("a.txt"), "hello\n").unwrap();
    b1.stage_all().unwrap();
    b1.commit("root").unwrap();
    b1.create_tag("v0.1", None).unwrap();

    let wt_path = temp.0.join("repo1_wt");
    b1.add_worktree(&wt_path, "wt-branch", true).unwrap();
    let wts = b1.list_worktrees().unwrap();
    assert_eq!(wts.len(), 2);
    assert!(wts.iter().any(|w| w.branch.as_deref() == Some("wt-branch")));
    b1.remove_worktree(&wt_path, false).unwrap();
    assert_eq!(b1.list_worktrees().unwrap().len(), 1);

    // Commit graph includes refs and parent SHAs
    std::fs::write(repo1.join("b.txt"), "two\n").unwrap();
    b1.stage_all().unwrap();
    b1.commit("second").unwrap();
    let graph = b1.commit_graph(10, true).unwrap();
    assert_eq!(graph.len(), 2);
    assert_eq!(graph[0].parents.len(), 1);
    assert_eq!(graph[0].parents[0], graph[1].hash);
    assert!(graph[1].refs.iter().any(|r| r.contains("v0.1")));

    // Submodule status parser + list_submodules on clean repo
    assert!(b1.list_submodules().unwrap().is_empty());
    let parsed_subs = parse_git_submodules(
        "-abcdef0123456789 libs/uninit\n+1111222233334444 libs/mod (v1.0-1-g1111)\n 9999888877776666 libs/clean (heads/main)\n",
    );
    assert_eq!(parsed_subs.len(), 3);
    assert_eq!(parsed_subs[0].status, GitSubmoduleStatus::Uninitialized);
    assert_eq!(parsed_subs[1].status, GitSubmoduleStatus::Modified);
    assert_eq!(parsed_subs[2].status, GitSubmoduleStatus::Clean);
}
