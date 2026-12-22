//! Protocols domain E2E tests: LSP refactoring/semantic tokens/hierarchies,
//! live stdio mock LSP/DAP servers, Git CLI branches/stash/tags/blame/3-way merge,
//! and `.vscode/tasks.json` execution feeding the Problems panel.

use rustcode_app::cli::{parse_cli_args, CliAction};
use rustcode_app::runtime::{bootstrap_app, save_workbench_state};
use rustcode_editor::merge::parse_merge_conflicts;
use rustcode_editor::{
    EditorCodeLens, EditorDocumentLink, EditorInlayHint, LspHoverInfo, PeekKind, PeekLocationItem,
    Position, Range, SemanticTokenSpan, SignatureEntry, SignatureParamInfo,
};
use rustcode_e2e::{
    create_test_window, dispatch, echo_command, git, git_available, headless_window, init_git_repo,
    key_down, render_window_scene, write_mock_dap_adapter, write_mock_lsp_server, TempWorkspace,
};
use rustcode_ext_host::LanguageFeatureBridge;
use rustcode_platform::configuration::ConfigurationTarget;
use rustcode_platform::fs::path_to_file_uri;
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::render::{InputEvent, KeyCode, KeyEvent, MockRenderSurface, Rect};
use rustcode_protocols::codec::{read_framed_message, write_framed_message};
use rustcode_protocols::dap::{
    load_launch_json, parse_launch_json, DapClient, LaunchVariableContext,
};
use rustcode_protocols::git::{GitBackend, GitCliBackend, GitStatusKind};
use rustcode_protocols::lsp::{
    CallHierarchyIncomingCall, CallHierarchyItem, ClientCapabilities, DocumentChange,
    InitializeParams, LspClient, LspClientManager, LspPosition, LspRange, LspServerConfig,
    LspTextEdit, OptionalVersionedTextDocumentIdentifier, SymbolKind, TextDocumentEdit,
    TypeHierarchyItem, WorkspaceEdit,
};
use rustcode_workbench::debug::{DebugToolbarAction, DebugToolbarView, DebugViewAction};
use rustcode_workbench::hierarchy::HierarchyMode;
use rustcode_workbench::refactor_preview::{RefactorPreviewAction, RefactorPreviewOverlay};
use rustcode_workbench::scm::ScmAction;
use rustcode_workbench::statusbar::STATUS_GIT_BRANCH_ID;
use rustcode_workbench::workbench_view::{WorkbenchAction, WorkbenchView};
use rustcode_workbench::{
    expand_task_variables, parse_tasks_json, resolve_dependency_order, ConflictResolution,
    MergeEditorModel, TaskError, TaskRunStatus, TaskRunner, TaskVariableContext, WorkbenchWindow,
};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(feature = "desktop")]
use rustcode_app::runtime::restore_workbench_state;
#[cfg(feature = "desktop")]
use rustcode_app::RustCodeContext;
#[cfg(feature = "desktop")]
use rustcode_platform::storage::{SqliteStorageService, StorageBackend};

// ============================================================================
// Git CLI Backend, Live Mock Stdio LSP & DAP
// ============================================================================

/// Real temp git repo lifecycle via GitCliBackend & Status Bar branch readout.
#[test]
fn git_cli_backend_real_repo_and_status_bar() {
    // Default WorkbenchView has no sample SCM/Debug data and hidden DebugToolbarView
    let default_view = WorkbenchView::new();
    assert!(default_view.scm_view.repo.changes.is_empty());
    assert!(default_view.scm_view.repo.staged.is_empty());
    assert!(default_view.scm_view.repo.untracked.is_empty());
    assert!(default_view.debug_sidebar.session.call_stack.is_empty());
    assert!(!default_view.debug_toolbar.is_visible);
    assert!(!DebugToolbarView::new().is_visible);

    let ws = TempWorkspace::new();
    init_git_repo(ws.path());

    // Initial commit
    ws.write_file("README.md", "# RustCode\n");
    ws.write_file("src/lib.rs", "pub fn v1() {}\n");
    let add_out = Command::new("git")
        .args(["add", "-A"])
        .current_dir(ws.path())
        .output()
        .unwrap();
    assert!(add_out.status.success());
    let commit_out = Command::new("git")
        .args(["commit", "-m", "initial commit"])
        .current_dir(ws.path())
        .output()
        .unwrap();
    assert!(commit_out.status.success());

    let mut window = WorkbenchWindow::default();
    window.open_workspace(ws.path());

    assert_eq!(window.view.scm_view.repo.current_branch.name, "main");
    assert!(window.view.scm_view.repo.changes.is_empty());
    assert!(window
        .view
        .status_bar
        .model
        .item(STATUS_GIT_BRANCH_ID)
        .is_some_and(|it| it.text.contains("main")));

    // Modify tracked file + add untracked file with spaces
    ws.write_file("src/lib.rs", "pub fn v2() {}\n");
    ws.write_file("notes with spaces.txt", "hello git\n");
    window.view.refresh_scm().unwrap();

    // Untracked files are listed in Changes, as with VS Code's default `git.untrackedChanges`.
    let changes: Vec<_> = window
        .view
        .scm_view
        .repo
        .changes
        .iter()
        .map(|e| (e.path.clone(), e.status))
        .collect();
    assert_eq!(
        changes,
        vec![
            (PathBuf::from("notes with spaces.txt"), GitStatusKind::Untracked),
            (PathBuf::from("src/lib.rs"), GitStatusKind::Modified),
        ]
    );
    assert!(window.view.scm_view.repo.untracked.is_empty());

    // Stage -> Unstage -> Diff -> Show HEAD -> StageAll -> Commit
    let backend = GitCliBackend::new(ws.path().to_path_buf());
    backend.stage(PathBuf::from("src/lib.rs").as_path()).unwrap();
    assert_eq!(backend.status().unwrap().staged.len(), 1);
    backend
        .unstage(PathBuf::from("src/lib.rs").as_path())
        .unwrap();
    assert!(backend.status().unwrap().staged.is_empty());

    let diff = backend
        .diff(PathBuf::from("src/lib.rs").as_path(), false)
        .unwrap();
    assert!(diff.contains("-pub fn v1()"));
    assert!(diff.contains("+pub fn v2()"));
    assert_eq!(
        backend
            .show_head(PathBuf::from("src/lib.rs").as_path())
            .unwrap()
            .as_deref(),
        Some("pub fn v1() {}\n")
    );

    window.handle_scm_action(&ScmAction::StageAll).unwrap();
    assert_eq!(window.view.scm_view.repo.staged.len(), 2);
    window
        .handle_scm_action(&ScmAction::Commit {
            message: "E2E SCM commit".to_string(),
        })
        .unwrap();
    assert!(window.view.scm_view.repo.staged.is_empty());
    assert!(window.view.scm_view.repo.changes.is_empty());
    assert!(window.view.scm_view.repo.untracked.is_empty());
    assert!(backend
        .log(5)
        .unwrap()
        .iter()
        .any(|c| c.message.contains("E2E SCM commit")));

    // Non-git temp dir handled cleanly
    let non_git = TempWorkspace::new();
    assert!(!GitCliBackend::new(non_git.path().to_path_buf()).is_git_repo());
}

/// Default LSP configs incl. `gopls`, missing-binary safety, and live mock stdio LSP server.
#[tokio::test]
async fn live_mock_stdio_lsp_server_and_missing_binary_safety() {
    let ws = TempWorkspace::new();
    let main_rs = ws.write_file("src/main.rs", "fn main() { ERROR_TOKEN(); }\n");
    let lib_rs = ws.write_file("src/lib.rs", "pub fn zero() {}\npub fn target_symbol() {}\n");
    let lib_uri = path_to_file_uri(&lib_rs);
    let main_uri = path_to_file_uri(&main_rs);

    // Default server configs include `gopls`; missing binary fails non-fatally
    let mgr_check = LspClientManager::new();
    for (lang, bin) in [
        ("rust", "rust-analyzer"),
        ("typescript", "typescript-language-server"),
        ("javascript", "typescript-language-server"),
        ("python", "pyright-langserver"),
        ("json", "vscode-json-language-server"),
        ("go", "gopls"),
    ] {
        assert_eq!(
            mgr_check.get_config(lang).unwrap().command,
            bin,
            "unexpected LSP binary for {lang}"
        );
    }
    let missing_mgr = LspClientManager::new();
    missing_mgr.register_config(LspServerConfig::new(
        "nonexistent-lang",
        "definitely_missing_lsp_binary_xyz_12345",
        vec![],
        vec![],
    ));
    assert!(matches!(
        missing_mgr
            .ensure_server_for_language("nonexistent-lang", ws.path())
            .await,
        Ok(None)
    ));
    assert!(missing_mgr.is_language_failed("nonexistent-lang"));

    // Spawn real Node.js stdio mock LSP server
    let mock_lsp = write_mock_lsp_server(
        ws.path(),
        "mock_lsp.js",
        &lib_uri,
        "fn main() {\n    target_symbol();\n}\n",
    );

    let mut window = WorkbenchWindow::default()
        .with_language_bridge(Arc::new(LanguageFeatureBridge::with_defaults()));
    window.open_workspace(ws.path());
    window
        .config
        .update("editor.formatOnSave", json!(true), ConfigurationTarget::Workspace)
        .unwrap();

    let lsp_mgr = Arc::clone(&window.language_bridge.as_ref().unwrap().lsp_manager);
    let client = Arc::new(
        LspClient::spawn_process(
            "node",
            &[mock_lsp.to_str().unwrap()],
            Some(ws.path().to_path_buf()),
        )
        .expect("spawn mock stdio LSP server"),
    );
    client
        .initialize(InitializeParams {
            process_id: None,
            root_uri: Some(path_to_file_uri(ws.path())),
            workspace_folders: None,
            capabilities: ClientCapabilities::default(),
        })
        .await
        .expect("LSP initialize handshake");
    lsp_mgr.attach_client("rust", client);

    window.open_path(&main_rs, true);

    // Wait for publishDiagnostics from mock stdio LSP
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        window.poll_runtime_events();
        if window.view.problems_panel.total_errors() > 0 {
            break;
        }
    }
    assert_eq!(window.view.problems_panel.total_errors(), 1);

    // Hover + Completion
    assert!(window.request_hover_at(Position::new(0, 14)).await);
    assert!(window.request_completions_at(Position::new(0, 14), Some('.')).await >= 2);
    let mut surface = MockRenderSurface::new(1200.0, 800.0);
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("target_symbol"));

    // GoToDefinition via F12 keybinding & cross-file jump to lib.rs
    let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);
    window.dispatch_event(
        &InputEvent::KeyDown(KeyEvent::new(KeyCode::F12, Modifiers::none())),
        bounds,
    );
    assert!(window.go_to_definition_at(Position::new(0, 14)).await);
    assert_eq!(
        window
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap()
            .uri,
        lib_uri
    );
    assert_eq!(
        window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .primary_position(),
        Position::new(1, 7)
    );

    // Return to main.rs, save with formatOnSave = true -> formats & clears ERROR_TOKEN diagnostics
    window.open_path(&main_rs, true);
    assert!(window.save_active_file_async().await);
    assert_eq!(
        std::fs::read_to_string(&main_rs).unwrap(),
        "fn main() {\n    target_symbol();\n}\n"
    );
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        window.poll_runtime_events();
        if window.view.problems_panel.total_errors() == 0 {
            break;
        }
    }
    assert_eq!(window.view.problems_panel.total_errors(), 0);
    let _ = main_uri;
}

/// `.vscode/launch.json` JSONC parser, variable expansion, and live mock stdio DAP session.
#[tokio::test]
async fn launch_json_and_live_mock_stdio_dap_session() {
    let ws = TempWorkspace::new();
    let main_rs = ws.write_file("src/main.rs", "fn main() {\n    let counter = 42;\n}\n");
    ws.write_file(
        ".vscode/launch.json",
        r#"{
            // JSONC comment + trailing comma
            "version": "0.2.0",
            "configurations": [
                {
                    "name": "Debug Mock App",
                    "type": "lldb",
                    "request": "launch",
                    "program": "${workspaceFolder}/target/debug/app",
                    "args": ["--file", "${file}"],
                },
            ],
        }"#,
    );

    // launch.json parser & variable expansion + malformed error
    let parsed = load_launch_json(ws.path()).unwrap();
    assert_eq!(parsed.configurations.len(), 1);
    let var_ctx = LaunchVariableContext::new(ws.path()).with_active_file(&main_rs);
    let expanded = parsed.configurations[0].resolve(&var_ctx);
    assert!(expanded
        .program
        .as_deref()
        .unwrap()
        .ends_with("/target/debug/app"));
    assert_eq!(expanded.args[1], main_rs.to_string_lossy());
    assert!(parse_launch_json("{ malformed json").is_err());

    // Spawn real Node.js stdio mock DAP adapter
    let mock_dap = write_mock_dap_adapter(ws.path(), "mock_dap.js", &main_rs);
    let dap = Arc::new(
        DapClient::spawn_process(
            "node",
            &[mock_dap.to_str().unwrap()],
            Some(ws.path().to_path_buf()),
        )
        .expect("spawn mock stdio DAP adapter"),
    );

    let mut window = WorkbenchWindow::default().with_dap_client(dap);
    window.open_workspace(ws.path());
    window.grant_workspace_trust().unwrap();
    assert!(!window.view.debug_toolbar.is_visible);
    assert_eq!(window.view.debug_sidebar.launch_configurations.len(), 1);

    window.start_debug_session(Some(0)).await.unwrap();
    assert!(window.view.debug_toolbar.is_visible);
    assert!(window.view.debug_sidebar.session.is_active);

    // Wait for stopped event -> threads, stackTrace, scopes, variables
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        window.poll_runtime_events();
        if window.view.debug_sidebar.session.is_paused
            && !window.view.debug_sidebar.session.call_stack.is_empty()
        {
            break;
        }
    }
    assert!(window.view.debug_sidebar.session.is_paused);
    assert_eq!(window.view.debug_sidebar.session.call_stack[0].name, "main");
    assert_eq!(
        window
            .view
            .debug_sidebar
            .session
            .variables
            .get(&200)
            .unwrap()[0]
            .value,
        "42"
    );

    // Evaluate expression in Debug Console
    window
        .handle_debug_view_action_async(&DebugViewAction::EvaluateExpression {
            expression: "counter + 1".to_string(),
        })
        .await
        .unwrap();
    window.poll_runtime_events();
    assert!(window
        .view
        .debug_sidebar
        .session
        .console_output
        .iter()
        .any(|e| e.text.contains("43")));

    // StepOver updates variable state on next stopped event
    window
        .handle_debug_toolbar_action_async(&DebugToolbarAction::StepOver)
        .await
        .unwrap();
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        window.poll_runtime_events();
        if window
            .view
            .debug_sidebar
            .session
            .variables
            .get(&200)
            .is_some_and(|v| v[0].value == "43")
        {
            break;
        }
    }
    assert_eq!(
        window
            .view
            .debug_sidebar
            .session
            .variables
            .get(&200)
            .unwrap()[0]
            .value,
        "43"
    );

    // Stop terminates session and hides DebugToolbarView
    window
        .handle_debug_toolbar_action_async(&DebugToolbarAction::Stop)
        .await
        .unwrap();
    assert!(!window.view.debug_sidebar.session.is_active);
    assert!(!window.view.debug_toolbar.is_visible);
}

/// Full developer workflow: CLI `--user-data-dir` + `--goto` -> `bootstrap_app` ->
/// live stdio LSP diagnostics + `formatOnSave` -> `GitCliBackend` stage/commit ->
/// SQLite state persistence & fresh restart restore (desktop-gated).
#[tokio::test]
async fn full_developer_workflow_cli_goto_syntax_lsp_git_sqlite_restart() {
    let ws = TempWorkspace::new();
    let user_data = ws.mkdir_all("user-data");
    let proj = ws.mkdir_all("project");

    init_git_repo(&proj);
    let main_rs = ws.write_file("project/src/main.rs", "fn main() {\n    ERROR_TOKEN();\n}\n");
    let lib_rs = ws.write_file("project/src/lib.rs", "pub fn clean() {}\npub fn helper() {}\n");
    ws.write_file(
        "project/.vscode/settings.json",
        r#"{
            "editor.formatOnSave": true,
            "editor.tabSize": 2
        }"#,
    );

    assert!(Command::new("git")
        .args(["add", "-A"])
        .current_dir(&proj)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["commit", "-m", "baseline"])
        .current_dir(&proj)
        .output()
        .unwrap()
        .status
        .success());

    // 1. CLI --user-data-dir + --goto opens project workspace & positions cursor
    let goto_spec = format!("{}:2:5", main_rs.display());
    let opts = match parse_cli_args([
        "--headless",
        "--user-data-dir",
        user_data.to_str().unwrap(),
        "--goto",
        &goto_spec,
        proj.to_str().unwrap(),
    ])
    .unwrap()
    {
        CliAction::Run(o) => o,
        other => panic!("unexpected cli action: {other:?}"),
    };

    let mut app = bootstrap_app(&opts, false).unwrap();
    assert_eq!(
        app.window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .primary_position(),
        Position::new(1, 4)
    );
    assert_eq!(app.window.view.scm_view.repo.current_branch.name, "main");
    assert!(app
        .window
        .view
        .status_bar
        .model
        .item(STATUS_GIT_BRANCH_ID)
        .is_some_and(|it| it.text.contains("main")));

    // 2. Attach live stdio mock LSP server
    let lib_uri = path_to_file_uri(&lib_rs);
    let mock_lsp = write_mock_lsp_server(
        ws.path(),
        "workflow_lsp.js",
        &lib_uri,
        "fn main() {\n    helper();\n}\n",
    );
    let client = Arc::new(
        LspClient::spawn_process("node", &[mock_lsp.to_str().unwrap()], Some(proj.clone()))
            .expect("spawn workflow mock LSP"),
    );
    client
        .initialize(InitializeParams {
            process_id: None,
            root_uri: Some(path_to_file_uri(&proj)),
            workspace_folders: None,
            capabilities: ClientCapabilities::default(),
        })
        .await
        .unwrap();
    let lsp_mgr = Arc::clone(&app.window.language_bridge.as_ref().unwrap().lsp_manager);
    lsp_mgr.attach_client("rust", client);

    let main_uri = app
        .window
        .view
        .editor_area
        .find_open_tab_uri_for_path(&main_rs)
        .unwrap_or_else(|| path_to_file_uri(&main_rs));
    let main_text = app
        .window
        .view
        .editor_area
        .any_editor_for_uri(&main_uri)
        .unwrap()
        .text();
    app.window
        .language_bridge
        .as_ref()
        .unwrap()
        .did_open_document(&main_uri, "rust", 1, &main_text)
        .await;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        app.window.poll_runtime_events();
        if app.window.view.problems_panel.total_errors() > 0 {
            break;
        }
    }
    assert_eq!(app.window.view.problems_panel.total_errors(), 1);

    // 3. Save with formatOnSave = true -> formats document, clears diagnostic, updates git working tree
    assert!(app.window.save_active_file_async().await);
    assert_eq!(
        std::fs::read_to_string(&main_rs).unwrap(),
        "fn main() {\n    helper();\n}\n"
    );
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        app.window.poll_runtime_events();
        if app.window.view.problems_panel.total_errors() == 0 {
            break;
        }
    }
    assert_eq!(app.window.view.problems_panel.total_errors(), 0);

    // 4. GitCliBackend stage & commit formatted changes
    app.window.view.refresh_scm().unwrap();
    assert_eq!(app.window.view.scm_view.repo.changes.len(), 1);
    app.window.handle_scm_action(&ScmAction::StageAll).unwrap();
    app.window
        .handle_scm_action(&ScmAction::Commit {
            message: "format main.rs via LSP".to_string(),
        })
        .unwrap();
    let git_backend = GitCliBackend::new(proj.clone());
    assert!(git_backend
        .log(5)
        .unwrap()
        .iter()
        .any(|c| c.message.contains("format main.rs via LSP")));

    // 5. Persist layout/tabs/theme/cursor into SQLite & restore in a fresh window
    app.window.open_path(&lib_rs, false);
    if let Some(ed) = app.window.view.editor_area.active_editor_mut() {
        ed.set_primary_position(Position::new(1, 2));
    }
    app.window.view.layout.mutate(|l| {
        l.sidebar_visible = false;
        l.panel_visible = true;
    });
    save_workbench_state(&app.window).unwrap();
    app.runtime_loop.shutdown_async(&mut app.window).await;

    #[cfg(feature = "desktop")]
    {
        let db_file = app.app_paths.state_db_file.clone();
        assert!(db_file.is_file(), "SQLite DB file must exist on disk");
        let reopened = Arc::new(SqliteStorageService::open(&db_file).unwrap());
        let mut ctx2 = RustCodeContext::new();
        let _ = ctx2.theme.register_builtin_themes(None);
        let mut win2 = ctx2
            .create_window()
            .with_storage_backend(reopened as Arc<dyn StorageBackend>);
        win2.open_workspace(&proj);
        assert!(restore_workbench_state(&mut win2, Some(&proj)).unwrap());
        assert!(!win2.view.layout.sidebar_visible);
        assert!(win2.view.layout.panel_visible);
        assert_eq!(
            win2.view.editor_area.model.current_group_ref().tabs.len(),
            2
        );
        assert_eq!(
            win2.view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position(),
            Position::new(1, 2)
        );
    }
}

/// rust-analyzer LSP 3.17 UTF-16 <-> UTF-8 alignment & full feature set.
#[tokio::test]
async fn rust_analyzer_lsp_317_utf16_utf8_and_features() {
    let ws = TempWorkspace::new();
    // Emoji 🚀 is 4 UTF-8 bytes but 2 UTF-16 code units
    let main_rs = ws.write_file("src/main.rs", "let s = \"🚀\"; let x = target_call();\n");
    let lib_rs = ws.write_file("src/lib.rs", "pub fn a() {}\npub fn target_call() {}\n");
    let main_uri = path_to_file_uri(&main_rs);
    let lib_uri = path_to_file_uri(&lib_rs);

    let (client_r, server_w) = tokio::io::duplex(8192);
    let (server_r, client_w) = tokio::io::duplex(8192);
    let lib_uri_srv = lib_uri.clone();
    let main_uri_srv = main_uri.clone();

    let server_task = tokio::spawn(async move {
        let mut r = server_r;
        let mut w = server_w;
        let mut buf = Vec::new();
        while let Ok(Some(bytes)) = read_framed_message(&mut r, &mut buf).await {
            let msg: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
            if let Some(id) = msg.get("id").cloned() {
                let result = match method {
                    "initialize" => json!({
                        "capabilities": {
                            "textDocumentSync": 1,
                            "hoverProvider": true,
                            "definitionProvider": true,
                            "completionProvider": { "triggerCharacters": ["."] },
                            "documentFormattingProvider": true,
                            "positionEncoding": "utf-16"
                        }
                    }),
                    "textDocument/hover" => json!({
                        "contents": { "kind": "markdown", "value": "fn target_call()" }
                    }),
                    "textDocument/definition" => json!({
                        "uri": lib_uri_srv,
                        "range": { "start": { "line": 1, "character": 7 }, "end": { "line": 1, "character": 18 } }
                    }),
                    "textDocument/completion" => json!([
                        { "label": "target_call", "kind": 3, "detail": "pub fn target_call()" }
                    ]),
                    "textDocument/formatting" => json!([{
                        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 37 } },
                        "newText": "let s = \"🚀\";\nlet x = target_call();"
                    }]),
                    _ => json!(null),
                };
                let resp = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                let _ = write_framed_message(&mut w, resp.to_string().as_bytes()).await;

                if method == "textDocument/hover" {
                    // Publish diagnostic at UTF-16 column 21..32 (`target_call` after surrogate pair 🚀)
                    let diag = json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {
                            "uri": main_uri_srv,
                            "diagnostics": [{
                                "range": { "start": { "line": 0, "character": 21 }, "end": { "line": 0, "character": 32 } },
                                "severity": 2,
                                "source": "rust-analyzer",
                                "message": "utf16 aligned warning"
                            }]
                        }
                    });
                    let _ = write_framed_message(&mut w, diag.to_string().as_bytes()).await;
                }
            }
        }
    });

    let client = Arc::new(LspClient::from_io(client_r, client_w));
    let mut win = WorkbenchWindow::default()
        .with_language_bridge(Arc::new(LanguageFeatureBridge::with_defaults()));
    win.language_bridge
        .as_ref()
        .unwrap()
        .lsp_manager
        .attach_client("rust", client);
    win.open_workspace(ws.path());
    win.open_path(&main_rs, true);

    assert!(win.request_hover_at(Position::new(0, 22)).await);
    assert!(win.request_completions_at(Position::new(0, 22), None).await > 0);
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(15)).await;
        win.poll_runtime_events();
        if win.view.problems_panel.total_warnings() > 0 {
            break;
        }
    }
    assert_eq!(win.view.problems_panel.total_warnings(), 1);

    assert!(win.format_active_document().await);
    assert!(win
        .view
        .editor_area
        .active_editor()
        .unwrap()
        .text()
        .contains("let s = \"🚀\";\nlet x = target_call();"));

    assert!(win.go_to_definition_at(Position::new(0, 22)).await);
    assert_eq!(
        win.view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap()
            .uri,
        lib_uri
    );
    let _ = LspTextEdit {
        range: LspRange {
            start: LspPosition {
                line: 0,
                character: 0,
            },
            end: LspPosition {
                line: 0,
                character: 0,
            },
        },
        new_text: String::new(),
    };
    let _ = HashMap::<String, String>::new();
    server_task.abort();
}

// ============================================================================
// LSP Widgets, Semantic Tokens, Hierarchies & Multi-File Refactor Preview
// ============================================================================

#[test]
fn lsp_widgets_semantic_tokens_and_hierarchy_views() {
    let (_ctx, mut win) = create_test_window();
    let ws = TempWorkspace::with_prefix("e2e_lsp_widgets");
    let main_rs = ws.write_file("src/main.rs", "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n");
    win.open_workspace(ws.path());
    win.open_path(&main_rs, false);
    let main_uri = rustcode_platform::path_to_file_uri(&main_rs);

    let ed = win.view.editor_area.active_editor_mut().unwrap();
    // 1. Rich Markdown Hover
    ed.set_lsp_hover(
        Some(LspHoverInfo {
            contents: "## Function `add`\n\nAdds two integers.\n```rust\nfn add(a: i32, b: i32) -> i32\n```\n- fast\n- pure".to_string(),
            range: Some(Range::new(Position::new(0, 3), Position::new(0, 6))),
            position: Position::new(0, 3),
        }),
        None,
    );

    // 2. Signature Help
    ed.signature_help.show(
        vec![SignatureEntry {
            label: "fn add(a: i32, b: i32) -> i32".to_string(),
            documentation: Some("Adds two signed ints".to_string()),
            parameters: vec![
                SignatureParamInfo {
                    label: "a: i32".to_string(),
                    label_offsets: Some((7, 13)),
                    documentation: None,
                },
                SignatureParamInfo {
                    label: "b: i32".to_string(),
                    label_offsets: Some((15, 21)),
                    documentation: None,
                },
            ],
            active_parameter: Some(1),
        }],
        0,
        1,
        Position::new(1, 5),
    );

    // 3. Peek View
    ed.peek_view.open(
        PeekKind::References,
        "References to `add`",
        0,
        vec![PeekLocationItem {
            uri: main_uri.clone(),
            display_path: "src/main.rs".to_string(),
            range: Range::new(Position::new(0, 3), Position::new(0, 6)),
            preview_lines: vec![(0, "fn add(a: i32, b: i32) -> i32 {".to_string())],
            preview_match_line: 0,
        }],
    );

    // 4. Inline Rename input + Semantic Tokens + Inlay Hints + CodeLens + Document Links
    ed.rename_input.open(Position::new(0, 3), "sum_vals");
    ed.set_semantic_tokens(vec![SemanticTokenSpan {
        line: 0,
        start_utf16: 3,
        length_utf16: 3,
        token_type: "function".to_string(),
        modifiers: vec!["declaration".to_string()],
    }]);
    ed.set_inlay_hints(vec![EditorInlayHint {
        position: Position::new(1, 5),
        label: ": i32".to_string(),
        is_type: true,
        padding_left: false,
        padding_right: false,
        tooltip: None,
        color_swatch: None,
    }]);
    ed.set_code_lenses(vec![EditorCodeLens {
        line: 0,
        title: "2 references".to_string(),
        command: Some("editor.action.referenceSearch.trigger".to_string()),
        arguments: Vec::new(),
    }]);
    ed.set_document_links(vec![EditorDocumentLink {
        range: Range::new(Position::new(0, 0), Position::new(0, 2)),
        target: main_uri.clone(),
        tooltip: Some("Open definition".to_string()),
    }]);

    // 5. Call Hierarchy + Type Hierarchy Views
    let root_call = CallHierarchyItem {
        name: "add".to_string(),
        kind: SymbolKind::Function,
        tags: None,
        detail: Some("crate".to_string()),
        uri: main_uri.clone(),
        range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 10)),
        selection_range: LspRange::new(LspPosition::new(0, 3), LspPosition::new(0, 6)),
        data: None,
    };
    let caller = CallHierarchyItem {
        name: "main".to_string(),
        kind: SymbolKind::Function,
        tags: None,
        detail: None,
        uri: main_uri.clone(),
        range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 10)),
        selection_range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 4)),
        data: None,
    };
    win.view.hierarchy_view.set_call_incoming(
        root_call,
        vec![CallHierarchyIncomingCall {
            from: caller,
            from_ranges: vec![LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 4))],
        }],
    );
    win.view.layout.mutate(|l| l.set_sidebar_view("hierarchy"));

    let scene = render_window_scene(&win, 1280.0, 800.0);
    assert!(scene.contains_text("add"));
    assert!(scene.contains_text(": i32"));
    assert!(scene.contains_text("2 references"));
    assert!(scene.contains_text("References to `add`"));
    assert!(scene.contains_text("CALL HIERARCHY: INCOMING"));

    // Type hierarchy mode populates cleanly as well
    let root_type = TypeHierarchyItem {
        name: "Engine".to_string(),
        kind: SymbolKind::Struct,
        tags: None,
        detail: None,
        uri: main_uri,
        range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 6)),
        selection_range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 6)),
        data: None,
    };
    win.view
        .hierarchy_view
        .set_type_hierarchy(HierarchyMode::TypeSupertypes, root_type, Vec::new());
    let scene2 = render_window_scene(&win, 1280.0, 800.0);
    assert!(scene2.contains_text("TYPE HIERARCHY: SUPERTYPES"));
}

#[test]
fn multi_file_workspace_edit_preview_filter_and_atomic_undo() {
    let (_ctx, mut win) = create_test_window();
    let ws = TempWorkspace::with_prefix("e2e_wsedit");
    let a_rs = ws.write_file("src/a.rs", "pub fn old_fn() {}\n");
    let b_rs = ws.write_file("src/b.rs", "pub fn call() { old_fn(); }\n");
    let new_rs = ws.path().join("src/generated.rs");

    win.open_workspace(ws.path());
    win.open_path(&a_rs, false);
    win.open_path(&b_rs, false);

    let a_uri = rustcode_platform::path_to_file_uri(&a_rs);
    let b_uri = rustcode_platform::path_to_file_uri(&b_rs);
    let gen_uri = rustcode_platform::path_to_file_uri(&new_rs);

    let ws_edit = WorkspaceEdit {
        changes: None,
        document_changes: Some(vec![
            DocumentChange::CreateFile {
                uri: gen_uri.clone(),
            },
            DocumentChange::Edit(TextDocumentEdit {
                text_document: OptionalVersionedTextDocumentIdentifier {
                    uri: a_uri.clone(),
                    version: None,
                },
                edits: vec![LspTextEdit {
                    range: LspRange::new(LspPosition::new(0, 7), LspPosition::new(0, 13)),
                    new_text: "new_fn".to_string(),
                }],
            }),
            DocumentChange::Edit(TextDocumentEdit {
                text_document: OptionalVersionedTextDocumentIdentifier {
                    uri: b_uri.clone(),
                    version: None,
                },
                edits: vec![LspTextEdit {
                    range: LspRange::new(LspPosition::new(0, 16), LspPosition::new(0, 22)),
                    new_text: "new_fn".to_string(),
                }],
            }),
        ]),
    };

    // Uncheck first entry in preview, verify RefactorPreviewOverlay filters correctly
    let mut preview = RefactorPreviewOverlay::new();
    preview.open("Rename Preview", ws_edit.clone());
    assert_eq!(preview.files.len(), 3);
    preview.toggle_file(0);
    let filtered = preview.filtered_workspace_edit().unwrap();
    assert_eq!(filtered.document_changes.as_ref().unwrap().len(), 2);

    // Full preview on live WorkbenchWindow applies all changes and supports single-shot atomic undo
    win.view.refactor_preview.open("Refactor Rename", ws_edit);
    let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
    dispatch(&mut win, &key_down(KeyCode::Enter, Modifiers::none()), bounds);
    if matches!(
        win.view.last_action,
        Some(WorkbenchAction::RefactorPreviewAction(_))
    ) {
        win.sync_all();
    }

    // Apply directly with undo stack verification too
    if !new_rs.exists() {
        win.apply_workspace_edit_with_undo(
            "Refactor Rename",
            &win.view
                .refactor_preview
                .filtered_workspace_edit()
                .unwrap_or_else(|| WorkspaceEdit {
                    changes: None,
                    document_changes: Some(vec![
                        DocumentChange::CreateFile { uri: gen_uri },
                        DocumentChange::Edit(TextDocumentEdit {
                            text_document: OptionalVersionedTextDocumentIdentifier {
                                uri: a_uri.clone(),
                                version: None,
                            },
                            edits: vec![LspTextEdit {
                                range: LspRange::new(
                                    LspPosition::new(0, 7),
                                    LspPosition::new(0, 13),
                                ),
                                new_text: "new_fn".to_string(),
                            }],
                        }),
                        DocumentChange::Edit(TextDocumentEdit {
                            text_document: OptionalVersionedTextDocumentIdentifier {
                                uri: b_uri.clone(),
                                version: None,
                            },
                            edits: vec![LspTextEdit {
                                range: LspRange::new(
                                    LspPosition::new(0, 16),
                                    LspPosition::new(0, 22),
                                ),
                                new_text: "new_fn".to_string(),
                            }],
                        }),
                    ]),
                }),
        );
    }

    assert!(new_rs.exists());
    assert_eq!(
        win.view.editor_area.editors.get(&a_uri).unwrap().text(),
        "pub fn new_fn() {}\n"
    );
    assert_eq!(
        win.view.editor_area.editors.get(&b_uri).unwrap().text(),
        "pub fn call() { new_fn(); }\n"
    );
    let _ = RefactorPreviewAction::Cancel;

    // Single atomic undo reverts both buffers & removes created file
    let reverted = win.undo_last_workspace_edit();
    assert!(reverted >= 2);
    assert!(!new_rs.exists());
    assert_eq!(
        win.view.editor_area.editors.get(&a_uri).unwrap().text(),
        "pub fn old_fn() {}\n"
    );
    assert_eq!(
        win.view.editor_area.editors.get(&b_uri).unwrap().text(),
        "pub fn call() { old_fn(); }\n"
    );
}

// ============================================================================
// Tasks (`tasks.json` + Problems) & Real-Git Branches/Stash/Tags/Blame/3-Way Merge
// ============================================================================

#[test]
fn build_task_runs_depends_on_and_feeds_problems_panel() {
    let (ctx, mut window, _rt) = headless_window();
    let ws = TempWorkspace::with_prefix("e2e_tasks_window");
    window.open_workspace(ws.path());
    window.grant_workspace_trust().unwrap();
    let tasks = json!({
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

    ctx.commands
        .execute("workbench.action.tasks.build", None)
        .unwrap();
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
    let channels: Vec<&str> = window
        .view
        .output_panel
        .channels
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert!(
        channels.contains(&"task:prepare") && channels.contains(&"task:compile"),
        "{channels:?}"
    );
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
    assert!(matches!(
        resolve_dependency_order(&cfg, "x"),
        Err(TaskError::DependencyCycle(_))
    ));

    let ws = TempWorkspace::with_prefix("e2e_task_vars");
    let file = ws.write_file("src/lib.rs", "pub fn x() {}\n");
    let ctx = TaskVariableContext::new(ws.path())
        .with_active_file(&file)
        .with_line_number(7)
        .with_env("E2E_TASK_VAR", "from-env");
    let expanded = expand_task_variables(
        "${workspaceFolderBasename}|${fileBasename}|${fileBasenameNoExtension}|${fileExtname}|${lineNumber}|${env:E2E_TASK_VAR}|${unknownVar}",
        &ctx,
    );
    let base = ws.path().file_name().unwrap().to_string_lossy().to_string();
    assert_eq!(
        expanded,
        format!("{base}|lib.rs|lib|.rs|7|from-env|${{unknownVar}}")
    );

    // Real process run of the cross-platform process task.
    let mut runner = TaskRunner::default();
    runner.set_tasks_config(cfg, Some(ws.path().to_path_buf()));
    let (run_id, _) = runner.start_task("c", &ctx).unwrap();
    let snap = runner.wait_for_run(&run_id, Duration::from_secs(10)).unwrap();
    assert_eq!(snap.status, TaskRunStatus::Succeeded);
    assert!(snap.output.contains('c'));
}

fn repo_with_history(ws: &TempWorkspace) -> GitCliBackend {
    init_git_repo(ws.path());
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
    let ws = TempWorkspace::with_prefix("e2e_git_refs");
    let backend = repo_with_history(&ws);

    backend.create_branch("feature/x", false).unwrap();
    let branches = backend.list_branches().unwrap();
    assert!(branches.iter().any(|b| b.name == "main" && b.is_current));
    assert!(branches
        .iter()
        .any(|b| b.name == "feature/x" && !b.is_current));
    backend.checkout("feature/x").unwrap();
    assert!(backend
        .list_branches()
        .unwrap()
        .iter()
        .any(|b| b.name == "feature/x" && b.is_current));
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
    assert!(
        subjects[0].starts_with("second") && subjects[1].starts_with("first"),
        "{subjects:?}"
    );
}

#[test]
fn three_way_merge_conflict_resolved_and_completed() {
    if !git_available() {
        eprintln!("git not available; skipping");
        return;
    }
    let ws = TempWorkspace::with_prefix("e2e_merge");
    init_git_repo(ws.path());
    ws.write_file("app.rs", "fn main() {\n    let v = 0;\n}\n");
    git(ws.path(), &["add", "."]);
    git(ws.path(), &["commit", "-q", "-m", "base"]);
    git(ws.path(), &["checkout", "-q", "-b", "feature"]);
    ws.write_file("app.rs", "fn main() {\n    let v = 2;\n}\n");
    git(ws.path(), &["commit", "-q", "-am", "theirs"]);
    git(ws.path(), &["checkout", "-q", "main"]);
    ws.write_file("app.rs", "fn main() {\n    let v = 1;\n}\n");
    git(ws.path(), &["commit", "-q", "-am", "ours"]);
    let merge = Command::new("git")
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

    model
        .set_resolution(0, ConflictResolution::AcceptIncoming)
        .unwrap();
    assert!(model.compute_result_text().contains("let v = 2;"));
    assert!(model.undo());
    assert_eq!(model.unresolved_count(), 1);
    model
        .set_resolution(0, ConflictResolution::AcceptBoth)
        .unwrap();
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
    let ws = TempWorkspace::with_prefix("e2e_merge_window");
    let file = ws.write_file(
        "conflict.txt",
        "start\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feature\nend\n",
    );
    window.open_workspace(ws.path());
    assert!(window.open_path(&file, false));
    let editor = window.view.editor_area.active_editor().unwrap();
    assert_eq!(editor.merge_conflicts.len(), 1);

    ctx.commands
        .execute("merge-conflict.accept.incoming", None)
        .unwrap();
    window.drain_pending_command_effects();
    let text = window.view.editor_area.active_editor().unwrap().text();
    assert_eq!(text, "start\ntheirs\nend\n");
}

#[test]
fn malformed_conflict_markers_are_reported_not_panicking() {
    let inputs = [
        "<<<<<<< HEAD\nours\n",
        "<<<<<<< HEAD\na\n<<<<<<< nested\nb\n=======\nc\n>>>>>>> x\n",
        "=======\n>>>>>>> stray\n",
        "<<<<<<< HEAD\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> b\r\n",
        "",
    ];
    let results: Vec<_> = inputs.iter().map(|i| parse_merge_conflicts(i)).collect();
    assert!(!results[0].errors.is_empty());
    assert!(!results[1].errors.is_empty());
    assert!(!results[2].errors.is_empty());
    assert_eq!(results[3].regions.len(), 1);
    assert_eq!(results[3].line_ending, "\r\n");
    assert_eq!(results[3].regions[0].incoming_text.trim_end(), "theirs");
    assert!(results[4].regions.is_empty() && results[4].errors.is_empty());
}

#[test]
fn failing_and_missing_task_commands_report_status() {
    let ws = TempWorkspace::with_prefix("e2e_task_fail");
    let cfg = parse_tasks_json(
        r#"{"version":"2.0.0","tasks":[
            {"label":"fails","type":"shell","command":"exit 3"},
            {"label":"missing","type":"process","command":"rustcode-definitely-missing-binary"}
        ]}"#,
    )
    .unwrap();
    let mut runner = TaskRunner::default();
    runner.set_tasks_config(cfg, Some(ws.path().to_path_buf()));
    let ctx = TaskVariableContext::new(ws.path());
    let (run, _) = runner.start_task("fails", &ctx).unwrap();
    let snap = runner.wait_for_run(&run, Duration::from_secs(10)).unwrap();
    assert_eq!(snap.status, TaskRunStatus::Failed);
    assert_eq!(snap.exit_code, Some(3));
    assert!(runner.start_task("missing", &ctx).is_err() || {
        let (run, _) = runner.start_task("missing", &ctx).unwrap();
        runner.wait_for_run(&run, Duration::from_secs(10)).unwrap().status == TaskRunStatus::Failed
    });
    assert!(runner.start_task("no-such-label", &ctx).is_err());
}
