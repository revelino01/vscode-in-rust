//! Tier 2 — Phase 11 M2: `.vscode/tasks.json` runner + Problems panel, real-git
//! branches/stash/tags/blame/timeline, and the 3-way merge conflict editor.

use phase11_e2e::{echo_command, git, git_available, headless_window, init_repo, TempWorkspace};
use rustcode_protocols::git::{GitBackend, GitCliBackend};
use rustcode_workbench::{
    expand_task_variables, parse_tasks_json, resolve_dependency_order, ConflictResolution,
    MergeEditorModel, TaskError, TaskRunStatus, TaskRunner, TaskVariableContext,
};
use std::path::Path;
use std::time::{Duration, Instant};

#[test]
fn build_task_runs_depends_on_and_feeds_problems_panel() {
    let (ctx, mut window, _rt) = headless_window();
    let ws = TempWorkspace::new("p11_tasks_window");
    window.open_workspace(ws.path());
    window.grant_workspace_trust().unwrap();
    let tasks = serde_json::json!({
        "version": "2.0.0",
        "tasks": [
            { "label": "prepare", "type": "shell", "command": echo_command("preparing") },
            {
                "label": "compile",
                "type": "shell",
                "command": echo_command("src/main.c:3:7: error: expected ';' before '}' token"),
                "dependsOn": ["prepare"],
                "group": { "kind": "build", "isDefault": true },
                "problemMatcher": ["$gcc"]
            }
        ]
    });
    ws.write_file(".vscode/tasks.json", &tasks.to_string());
    window.load_workspace_tasks();

    ctx.commands.execute("workbench.action.tasks.build", None).unwrap();
    window.drain_pending_command_effects();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && window.view.problems_panel.total_errors() == 0 {
        window.poll_runtime_events();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(window.view.problems_panel.total_errors(), 1);
    let files = window.view.problems_panel.filtered_files();
    let (uri, diags) = files.iter().next().unwrap();
    assert!(uri.ends_with("src/main.c"), "{uri}");
    assert_eq!(diags[0].1.message, "expected ';' before '}' token");
    // The dependency ran first and both produced output channels.
    let channels: Vec<&str> = window
        .view
        .output_panel
        .channels
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert!(channels.contains(&"task:prepare") && channels.contains(&"task:compile"), "{channels:?}");
}

#[test]
fn task_graph_ordering_cycles_and_variables() {
    let cfg = parse_tasks_json(
        r#"{
            // JSONC with comments and trailing commas
            "version": "2.0.0",
            "tasks": [
                { "label": "a", "type": "shell", "command": "echo a", "dependsOn": ["b", "c"], "dependsOrder": "sequence", },
                { "label": "b", "type": "shell", "command": "echo b", "dependsOn": "c" },
                { "label": "c", "type": "process", "command": "echo", "args": ["c"],
                  "windows": { "command": "cmd", "args": ["/c", "echo", "c"] } },
                { "label": "x", "type": "shell", "command": "echo x", "dependsOn": "y" },
                { "label": "y", "type": "shell", "command": "echo y", "dependsOn": "x" },
            ],
        }"#,
    )
    .unwrap();
    let order = resolve_dependency_order(&cfg, "a").unwrap();
    assert_eq!(order, vec!["c", "b", "a"]);
    assert!(matches!(resolve_dependency_order(&cfg, "x"), Err(TaskError::DependencyCycle(_))));

    let ws = TempWorkspace::new("p11_task_vars");
    let file = ws.write_file("src/lib.rs", "pub fn x() {}\n");
    let ctx = TaskVariableContext::new(ws.path())
        .with_active_file(&file)
        .with_line_number(7)
        .with_env("P11_VAR", "from-env");
    let expanded = expand_task_variables(
        "${workspaceFolderBasename}|${fileBasename}|${fileBasenameNoExtension}|${fileExtname}|${lineNumber}|${env:P11_VAR}|${unknownVar}",
        &ctx,
    );
    let base = ws.path().file_name().unwrap().to_string_lossy().to_string();
    assert_eq!(expanded, format!("{base}|lib.rs|lib|.rs|7|from-env|${{unknownVar}}"));

    // Real process run of the cross-platform process task.
    let mut runner = TaskRunner::default();
    runner.set_tasks_config(cfg, Some(ws.path().to_path_buf()));
    let (run_id, _) = runner.start_task("c", &ctx).unwrap();
    let snap = runner.wait_for_run(&run_id, Duration::from_secs(10)).unwrap();
    assert_eq!(snap.status, TaskRunStatus::Succeeded);
    assert!(snap.output.contains('c'));
}

fn repo_with_history(ws: &TempWorkspace) -> GitCliBackend {
    init_repo(ws.path());
    ws.write_file("notes.md", "line one\nline two\n");
    git(ws.path(), &["add", "."]);
    git(ws.path(), &["commit", "-q", "-m", "first"]);
    ws.write_file("notes.md", "line one\nline two changed\n");
    git(ws.path(), &["commit", "-q", "-am", "second"]);
    GitCliBackend::new(ws.path())
}

#[test]
fn git_branches_tags_stash_blame_and_timeline_with_real_git() {
    if !git_available() {
        eprintln!("git not available; skipping");
        return;
    }
    let ws = TempWorkspace::new("p11_git_refs");
    let backend = repo_with_history(&ws);

    backend.create_branch("feature/x", false).unwrap();
    let branches = backend.list_branches().unwrap();
    assert!(branches.iter().any(|b| b.name == "main" && b.is_current));
    assert!(branches.iter().any(|b| b.name == "feature/x" && !b.is_current));
    backend.checkout("feature/x").unwrap();
    assert!(backend.list_branches().unwrap().iter().any(|b| b.name == "feature/x" && b.is_current));
    backend.checkout("main").unwrap();
    backend.delete_branch("feature/x", false).unwrap();

    backend.create_tag("v1.0.0", Some("release")).unwrap();
    let tags = backend.list_tags().unwrap();
    assert!(tags.iter().any(|t| t.name == "v1.0.0"));
    backend.delete_tag("v1.0.0").unwrap();
    assert!(backend.list_tags().unwrap().is_empty());

    ws.write_file("notes.md", "line one\nline two changed\nwip\n");
    ws.write_file("untracked.txt", "new");
    backend.stash_push(Some("wip stash"), true).unwrap();
    assert_eq!(ws.read_file("notes.md"), "line one\nline two changed\n");
    let stashes = backend.stash_list().unwrap();
    assert_eq!(stashes.len(), 1);
    assert!(stashes[0].message.contains("wip stash"));
    backend.stash_pop(0).unwrap();
    assert!(ws.read_file("notes.md").ends_with("wip\n"));
    assert!(backend.stash_list().unwrap().is_empty());

    let blame = backend.blame(&ws.path().join("notes.md")).unwrap();
    assert_eq!(blame.len(), 3);
    assert_eq!(blame[0].summary, "first");
    assert_eq!(blame[1].summary, "second");
    assert!(blame[2].is_uncommitted);

    let history = backend.file_history(Path::new("notes.md"), 10).unwrap();
    let subjects: Vec<&str> = history.iter().map(|c| c.message.as_str()).collect();
    assert_eq!(subjects.len(), 2);
    assert!(subjects[0].starts_with("second") && subjects[1].starts_with("first"), "{subjects:?}");
}

#[test]
fn three_way_merge_conflict_resolved_and_completed() {
    if !git_available() {
        eprintln!("git not available; skipping");
        return;
    }
    let ws = TempWorkspace::new("p11_merge");
    init_repo(ws.path());
    ws.write_file("app.rs", "fn main() {\n    let v = 0;\n}\n");
    git(ws.path(), &["add", "."]);
    git(ws.path(), &["commit", "-q", "-m", "base"]);
    git(ws.path(), &["checkout", "-q", "-b", "feature"]);
    ws.write_file("app.rs", "fn main() {\n    let v = 2;\n}\n");
    git(ws.path(), &["commit", "-q", "-am", "theirs"]);
    git(ws.path(), &["checkout", "-q", "main"]);
    ws.write_file("app.rs", "fn main() {\n    let v = 1;\n}\n");
    git(ws.path(), &["commit", "-q", "-am", "ours"]);
    let merge = std::process::Command::new("git")
        .args(["merge", "feature"])
        .current_dir(ws.path())
        .output()
        .unwrap();
    assert!(!merge.status.success(), "expected a conflict");
    let status = git(ws.path(), &["status", "--porcelain"]);
    assert!(status.contains("UU app.rs"), "{status}");

    let backend = GitCliBackend::new(ws.path());
    let mut model = MergeEditorModel::open_with_backend(&backend, ws.path(), "app.rs").unwrap();
    assert_eq!(model.conflict_count(), 1);
    let region = &model.regions()[0];
    assert!(region.current_text.contains("let v = 1;"));
    assert!(region.incoming_text.contains("let v = 2;"));

    model.set_resolution(0, ConflictResolution::AcceptIncoming).unwrap();
    assert!(model.compute_result_text().contains("let v = 2;"));
    assert!(model.undo());
    assert_eq!(model.unresolved_count(), 1);
    model.set_resolution(0, ConflictResolution::AcceptBoth).unwrap();
    assert!(model.is_all_resolved());
    let result = model.compute_result_text();
    assert_eq!(result, "fn main() {\n    let v = 1;\n    let v = 2;\n}\n");
    model.complete_merge(&backend).unwrap();

    assert_eq!(ws.read_file("app.rs"), result);
    let status = git(ws.path(), &["status", "--porcelain"]);
    assert!(!status.contains("UU"), "unmerged paths remain: {status}");
    git(ws.path(), &["commit", "-q", "--no-edit"]);
}

#[test]
fn merge_editor_opens_from_window_and_inline_codelens_commands_resolve() {
    let (ctx, mut window, _rt) = headless_window();
    let ws = TempWorkspace::new("p11_merge_window");
    let file = ws.write_file(
        "conflict.txt",
        "start\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feature\nend\n",
    );
    window.open_workspace(ws.path());
    assert!(window.open_path(&file, false));
    let editor = window.view.editor_area.active_editor().unwrap();
    assert_eq!(editor.merge_conflicts.len(), 1);

    ctx.commands.execute("merge-conflict.accept.incoming", None).unwrap();
    window.drain_pending_command_effects();
    let text = window.view.editor_area.active_editor().unwrap().text();
    assert_eq!(text, "start\ntheirs\nend\n");
}
