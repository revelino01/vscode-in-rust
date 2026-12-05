//! Phase 2 (M2.1–M2.4) live production wiring integration tests.
//!
//! Verifies end-to-end production paths across `rustcode-app`, `rustcode-workbench`,
//! `rustcode-editor`, and `rustcode-platform` without test-only shortcuts.

use rustcode_app::cli::{parse_cli_args, CliAction};
use rustcode_app::runtime::{bootstrap_app, resolve_l10n_bundle_path, RuntimeLoop, RuntimeLoopConfig};
use rustcode_app::RustCodeContext;
use rustcode_editor::EndOfLine;
use rustcode_ext_host::env::{EnvVarMutator, EnvVarMutatorOptions, EnvVarMutatorType};
use rustcode_ext_host::manifest::ExtensionLoader;
use rustcode_ext_host::rpc::{NodeExtHostProcess, RpcRequestHandler, RpcWireFormat};
use rustcode_ext_host::watcher::ExtFileWatcherEvent;
use rustcode_platform::keybindings::KeyCombo;
use rustcode_platform::os_ux::MockFileDialogBackend;
use rustcode_platform::render::MockRenderSurface;
use rustcode_platform::theme::ThemeKind;
use rustcode_terminal::{PtyBackend, PtySpawner, TerminalSignal};
use rustcode_workbench::notifications::NotificationUiAction;
use rustcode_workbench::tasks::TaskRunStatus;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn temp_dir(prefix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rustcode_p2_live_{prefix}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct DirCleanup(PathBuf);
impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// =============================================================================
// 1. M2.1: Per-window isolation, isolated storage / SQLite / l10n, lifecycle
// =============================================================================

#[tokio::test]
async fn test_m2_1_per_window_isolation_storage_l10n_and_lifecycle() {
    let tmp = temp_dir("m2_1_iso");
    let _guard = DirCleanup(tmp.clone());
    let user_data = tmp.join("user-data");
    let exts_dir = tmp.join("extensions");
    let ws_a = tmp.join("workspace-a");
    let ws_b = tmp.join("workspace-b");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();
    std::fs::write(ws_a.join("Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();

    // Extension with l10n bundle + workspaceContains + onStartupFinished + onUri + onView
    let ext_dir = exts_dir.join("iso-ext");
    std::fs::create_dir_all(ext_dir.join("l10n")).unwrap();
    std::fs::write(
        ext_dir.join("l10n/bundle.l10n.json"),
        r#"{ "hello": "Hello default" }"#,
    )
    .unwrap();
    std::fs::write(
        ext_dir.join("l10n/bundle.l10n.fr.json"),
        r#"{ "hello": "Bonjour" }"#,
    )
    .unwrap();
    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "iso-ext",
            "publisher": "Phase2",
            "version": "1.0.0",
            "l10n": "./l10n",
            "activationEvents": [
                "onStartupFinished",
                "workspaceContains:Cargo.toml",
                "onView:iso.explorer",
                "onUri"
            ],
            "contributes": {
                "commands": [
                    { "command": "iso.greet", "title": "Iso Greet" }
                ]
            }
        }"#,
    )
    .unwrap();

    let opts = match parse_cli_args([
        "--user-data-dir",
        user_data.to_str().unwrap(),
        "--extensions-dir",
        exts_dir.to_str().unwrap(),
        "--locale",
        "fr",
        ws_a.to_str().unwrap(),
    ])
    .unwrap()
    {
        CliAction::Run(o) => o,
        other => panic!("unexpected cli action: {other:?}"),
    };

    let mut app = bootstrap_app(&opts, false).unwrap();

    // Verify isolated storage roots and l10n bundle resolution
    let bridge_a = app.window.language_bridge.as_ref().unwrap().clone();
    let roots_a = bridge_a.storage_roots();
    assert_eq!(
        roots_a.global_storage_root.as_deref(),
        Some(app.app_paths.user_data_dir.join("globalStorage").as_path())
    );
    assert!(roots_a.workspace_storage_root.is_some());
    assert_eq!(
        roots_a.logs_root.as_deref(),
        Some(app.app_paths.user_data_dir.join("logs").as_path())
    );

    // Under `desktop`, verify SQLite Memento persistence (`with_sqlite_path`) writes to state.vscdb
    #[cfg(feature = "desktop")]
    {
        bridge_a
            .storage_manager
            .update_state("Phase2.iso-ext", "global", "counter", Some(json!(7)))
            .unwrap();
        let reopened = rustcode_ext_host::storage::ExtHostStorageManager::new()
            .with_sqlite_path(&app.app_paths.state_db_file)
            .unwrap();
        let state = reopened.get_state("Phase2.iso-ext", "global").unwrap();
        assert_eq!(state.get("counter"), Some(&json!(7)));
    }

    // Verify l10n bundle resolution for active locale ("fr")
    let l10n_path = resolve_l10n_bundle_path(&app.runtime_loop.ext_loader().read(), "fr")
        .expect("should resolve French l10n bundle");
    assert!(
        l10n_path.ends_with("bundle.l10n.fr.json"),
        "expected French l10n bundle, got {}",
        l10n_path.display()
    );

    // Create a second window: MUST receive a distinct, isolated LanguageFeatureBridge!
    let mut win_b = app.context.create_window();
    win_b.open_workspace(&ws_b);
    let bridge_b = win_b.language_bridge.as_ref().unwrap().clone();
    assert!(
        !Arc::ptr_eq(&bridge_a, &bridge_b),
        "second window must have its own isolated LanguageFeatureBridge"
    );
    assert!(
        !Arc::ptr_eq(&bridge_a.rpc_bridge, &bridge_b.rpc_bridge),
        "second window must have its own isolated RpcBridge"
    );

    // Attach distinct dummy transports to window A and window B, verify cleanup_window(A) does not affect B
    let (a_r, a_w) = tokio::io::duplex(4096);
    let (b_r, b_w) = tokio::io::duplex(4096);
    let proc_a = NodeExtHostProcess::from_io(
        Arc::clone(&bridge_a),
        a_r,
        a_w,
        RpcWireFormat::ContentLengthJson,
    );
    let proc_b = NodeExtHostProcess::from_io(
        Arc::clone(&bridge_b),
        b_r,
        b_w,
        RpcWireFormat::ContentLengthJson,
    );
    app.runtime_loop
        .attach_ext_host_process_for_window(&app.window, proc_a);
    app.runtime_loop
        .attach_ext_host_process_for_window(&win_b, proc_b);
    assert!(app.runtime_loop.is_ext_host_running_for_window(&app.window));
    assert!(app.runtime_loop.is_ext_host_running_for_window(&win_b));

    // Closing Window A tears down Window A's ext host while leaving Window B running!
    app.runtime_loop.cleanup_window(&app.window);
    assert!(!app.runtime_loop.is_ext_host_running_for_window(&app.window));
    assert!(app.runtime_loop.is_ext_host_running_for_window(&win_b));

    // Verify URI dispatch & deactivation queuing flow through WorkbenchWindow -> RuntimeLoop
    win_b.dispatch_uri("rustcode://Phase2.iso-ext/open?id=42");
    assert!(win_b.has_pending_ext_lifecycle_work());
    app.runtime_loop.tick(&mut win_b);
    assert!(!win_b.has_pending_ext_lifecycle_work());

    win_b.queue_extension_deactivation("Phase2.iso-ext");
    assert!(win_b.has_pending_ext_lifecycle_work());
    app.runtime_loop.tick(&mut win_b);

    app.runtime_loop.shutdown_async(&mut win_b).await;
    assert!(!app.runtime_loop.is_ext_host_running_for_window(&win_b));
}

// =============================================================================
// 2. M2.2: All 5 previously-disconnected Rust managers wired LIVE
// =============================================================================

#[tokio::test]
async fn test_m2_2_all_five_managers_wired_live() {
    let tmp = temp_dir("m2_2_five_mgrs");
    let _guard = DirCleanup(tmp.clone());

    let ctx = RustCodeContext::new();
    let mut window = ctx.create_window();
    window.open_workspace(&tmp);
    let bridge = window.language_bridge.as_ref().unwrap().clone();

    // --- (A) ExtHostScmManager -> ScmView ---
    bridge
        .scm_manager
        .handle_rpc_call(
            "scm.createSourceControl",
            &json!({ "id": "hg", "label": "Mercurial", "rootUri": "file:///repo" }),
        )
        .unwrap();
    bridge
        .scm_manager
        .handle_rpc_call(
            "scm.updateSourceControl",
            &json!({
                "id": "hg",
                "count": 2,
                "actionButton": {
                    "command": { "title": "Commit All", "command": "hg.commitAll" },
                    "enabled": true
                }
            }),
        )
        .unwrap();
    bridge
        .scm_manager
        .handle_rpc_call(
            "scm.createResourceGroup",
            &json!({ "sourceControlId": "hg", "id": "working", "label": "Working Changes" }),
        )
        .unwrap();
    bridge
        .scm_manager
        .handle_rpc_call(
            "scm.updateResourceGroup",
            &json!({
                "sourceControlId": "hg",
                "id": "working",
                "resourceStates": [
                    { "resourceUri": "file:///repo/src/app.rs", "decorations": { "tooltip": "Modified" } },
                    { "resourceUri": "file:///repo/README.md" }
                ]
            }),
        )
        .unwrap();
    window.poll_runtime_events();
    assert_eq!(window.view.scm_view.ext_providers.len(), 1);
    assert_eq!(window.view.scm_view.ext_providers[0].label, "Mercurial");
    assert_eq!(window.view.scm_view.ext_total_changes(), 2);

    // Render SCM view and verify extension provider & resource appear in live Scene
    window.view.layout.mutate(|l| {
        l.sidebar_visible = true;
        l.active_sidebar_view = "scm".to_string();
    });
    let mut surface = MockRenderSurface::new(1280.0, 800.0);
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("MERCURIAL"));
    assert!(scene.contains_text("WORKING CHANGES"));
    assert!(scene.contains_text("app.rs"));

    // --- (B) ExtHostDebugManager -> DebugSidebarView & DebugConsoleView ---
    let start_res = bridge
        .debug_manager
        .handle_rpc_call(
            "debug.startDebugging",
            &json!({
                "nameOrConfiguration": { "type": "mockdbg", "name": "Mock Debug", "request": "launch" }
            }),
        )
        .unwrap();
    let session_id = start_res["session"]["id"].as_str().unwrap().to_string();
    bridge
        .debug_manager
        .handle_rpc_call(
            "debug.addBreakpoints",
            &json!({
                "breakpoints": [{
                    "id": "bp_1",
                    "enabled": true,
                    "uri": rustcode_platform::path_to_file_uri(&tmp.join("main.rs")),
                    "line": 9
                }]
            }),
        )
        .unwrap();
    bridge
        .debug_manager
        .handle_rpc_call(
            "debug.appendConsole",
            &json!({ "value": "Debugger attached!", "appendLine": true }),
        )
        .unwrap();
    window.poll_runtime_events();
    assert_eq!(window.view.debug_sidebar.ext_sessions.len(), 1);
    assert!(window.view.debug_sidebar.session.is_active);
    assert!(window
        .view
        .debug_console
        .output_lines
        .iter()
        .any(|l| l.text.contains("Debugger attached!")));

    bridge
        .debug_manager
        .handle_rpc_call("debug.stopDebugging", &json!({ "sessionId": session_id }))
        .unwrap();
    window.poll_runtime_events();
    assert!(window
        .view
        .debug_sidebar
        .ext_sessions
        .iter()
        .all(|s| !s.is_active));

    // --- (C) ExtHostTaskManager -> TaskRunner (real shell execution) ---
    let exec_res = bridge
        .task_manager
        .handle_rpc_call(
            "tasks.executeTask",
            &json!({
                "id": "exec_echo_1",
                "task": {
                    "name": "Echo Hello",
                    "source": "ext",
                    "definition": {
                        "type": "shell",
                        "commandLine": "echo PHASE2_TASK_OK",
                        "execution": {
                            "kind": "shell",
                            "commandLine": "echo PHASE2_TASK_OK"
                        }
                    }
                }
            }),
        )
        .unwrap();
    let exec_id = exec_res
        .get("id")
        .or_else(|| exec_res.get("execution").and_then(|e| e.get("id")))
        .and_then(|v| v.as_str())
        .unwrap_or("exec_echo_1")
        .to_string();
    window.poll_runtime_events();
    assert!(window
        .task_runner
        .latest_execution_for_label("Echo Hello")
        .is_some());

    // Poll until shell task completes and notifies ExtHostTaskManager
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        window.poll_runtime_events();
        let done = window
            .task_runner
            .latest_execution_for_label("Echo Hello")
            .is_some_and(|r| r.status != TaskRunStatus::Running);
        if done {
            break;
        }
    }
    let run = window
        .task_runner
        .latest_execution_for_label("Echo Hello")
        .expect("task execution snapshot should exist");
    assert!(
        run.output.contains("PHASE2_TASK_OK"),
        "expected task output to contain PHASE2_TASK_OK, got: {:?}",
        run.output
    );
    assert!(
        !bridge
            .task_manager
            .list_active_executions()
            .iter()
            .any(|e| e.id == exec_id),
        "completed task should be marked ended in ExtHostTaskManager"
    );

    // --- (D) ExtHostAuthManager -> Workbench Accounts UI & activation ---
    bridge
        .auth_manager
        .handle_rpc_call(
            "authentication.registerProvider",
            &json!({ "id": "github", "label": "GitHub", "supportsMultipleAccounts": false }),
        )
        .unwrap();
    window.poll_runtime_events();
    let accounts = window.accounts_summary();
    assert!(
        accounts
            .iter()
            .any(|(id, label, _)| id == "github" && label == "GitHub"),
        "expected github auth provider in accounts_summary, got {accounts:?}"
    );
    window.show_accounts_quick_pick();
    assert!(window.view.prompt_overlay.is_open());
    let _ = window
        .request_auth_session("github", &["read:user".to_string()], json!({ "createIfNone": false }))
        .await;
    assert!(window
        .take_pending_activation_events()
        .iter()
        .any(|ev| ev == "onAuthenticationRequest:github"));

    // --- (E) ExtHostVfsManager -> WorkbenchWindow open/save/reload over live RPC ---
    struct MockVfsPeer {
        written: Arc<parking_lot::Mutex<Option<String>>>,
    }
    impl RpcRequestHandler for MockVfsPeer {
        fn handle_request(
            &self,
            method: &str,
            params: &Value,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<Value, rustcode_ext_host::rpc::RpcError>,
                    > + Send
                    + '_,
            >,
        > {
            let method = method.to_string();
            let params = params.clone();
            let written = Arc::clone(&self.written);
            Box::pin(async move {
                match method.as_str() {
                    "vfs.readFile" => Ok(json!({ "content": "initial virtual text" })),
                    "vfs.writeFile" => {
                        if let Some(arr) = params.get("content").and_then(|v| v.as_array()) {
                            let bytes: Vec<u8> = arr
                                .iter()
                                .filter_map(|b| b.as_u64().map(|n| n as u8))
                                .collect();
                            *written.lock() =
                                Some(String::from_utf8_lossy(&bytes).into_owned());
                        }
                        Ok(json!({ "written": true }))
                    }
                    "vfs.stat" => Ok(json!({ "type": 1, "ctime": 0, "mtime": 1, "size": 20 })),
                    _ => Ok(json!({})),
                }
            })
        }
    }

    let written_slot = Arc::new(parking_lot::Mutex::new(None));
    let (client_io, server_io) = tokio::io::duplex(65536);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, server_w) = tokio::io::split(server_io);
    let _host_proc = NodeExtHostProcess::from_io(
        Arc::clone(&bridge),
        client_r,
        client_w,
        RpcWireFormat::ContentLengthJson,
    );
    let peer_rpc = Arc::new(rustcode_ext_host::RpcBridge::new());
    let _peer_proc = NodeExtHostProcess::from_io_with_handler(
        peer_rpc,
        Arc::new(MockVfsPeer {
            written: Arc::clone(&written_slot),
        }),
        server_r,
        server_w,
        RpcWireFormat::ContentLengthJson,
    );

    bridge
        .vfs_manager
        .handle_rpc_call(
            "workspace.registerFileSystemProvider",
            &json!({ "scheme": "memfs", "isReadonly": false }),
        )
        .unwrap();
    let opened = window
        .open_vfs_uri("memfs:///notes.txt", false)
        .await
        .unwrap();
    assert!(opened);
    let active_text = window
        .view
        .editor_area
        .active_editor()
        .expect("vfs editor should be open")
        .text();
    assert_eq!(active_text, "initial virtual text");

    // Edit and save back through ExtHostVfsManager -> vfs.writeFile
    if let Some(ed) = window.view.editor_area.active_editor_mut() {
        ed.insert_text("UPDATED: ");
    }
    let saved = window.save_vfs_uri("memfs:///notes.txt").await.unwrap();
    assert!(saved);
    assert_eq!(
        written_slot.lock().as_deref(),
        Some("UPDATED: initial virtual text")
    );
}

// =============================================================================
// 3. M2.2: `set_await_responses(true)` interactive UI resolution
// =============================================================================

#[tokio::test]
async fn test_m2_2_await_responses_interactive_notification_prompt_and_dialog() {
    let ctx = RustCodeContext::new();
    let mock_dialog = Arc::new(MockFileDialogBackend::new());
    let chosen_file = PathBuf::from("/tmp/picked_by_dialog.rs");
    mock_dialog.push_open_file(Some(chosen_file.clone()));

    let mut window = ctx.create_window().with_file_dialog_backend(
        Arc::clone(&mock_dialog) as Arc<dyn rustcode_platform::os_ux::FileDialogBackend>,
    );
    let bridge = window.language_bridge.as_ref().unwrap().clone();
    bridge.window_manager.set_await_responses(true);
    bridge
        .window_manager
        .set_response_timeout(Some(Duration::from_secs(5)));

    // 1. Awaiting notification resolved by Workbench UI action
    let wm1 = Arc::clone(&bridge.window_manager);
    let notif_task = tokio::spawn(async move {
        wm1.handle_rpc_call(
            "window.showInformationMessage",
            &json!({ "message": "Install helper?", "items": ["Install", "Later"] }),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    window.poll_runtime_events();
    let notif_id = window
        .view
        .notifications
        .notifications()
        .first()
        .expect("notification should appear in NotificationsOverlay")
        .id
        .clone();
    window.handle_notification_action(NotificationUiAction::SelectAction {
        id: notif_id,
        action_title: "Install".to_string(),
    });
    let notif_result = notif_task.await.unwrap().unwrap();
    assert_eq!(notif_result, json!("Install"));

    // 2. Awaiting QuickPick resolved by Workbench PromptOverlay
    let wm2 = Arc::clone(&bridge.window_manager);
    let qp_task = tokio::spawn(async move {
        wm2.handle_rpc_call(
            "window.showQuickPick",
            &json!({ "items": ["Alpha", "Beta"], "options": { "placeHolder": "Choose one" } }),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    window.poll_runtime_events();
    assert!(window.view.prompt_overlay.is_open());
    let prompt_id = bridge.window_manager.active_prompts()[0].id.clone();
    bridge
        .window_manager
        .respond_prompt(&prompt_id, Some(json!("Beta")));
    let qp_result = qp_task.await.unwrap().unwrap();
    assert_eq!(qp_result.get("label").and_then(|v| v.as_str()), Some("Beta"));

    // 3. Awaiting showOpenDialog resolved live by WorkbenchWindow::handle_ext_dialog_request
    let wm3 = Arc::clone(&bridge.window_manager);
    let dlg_task = tokio::spawn(async move {
        wm3.handle_rpc_call(
            "window.showOpenDialog",
            &json!({ "options": { "title": "Pick Rust File", "filters": { "Rust": ["rs"] } } }),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    window.poll_runtime_events();
    let dlg_result = dlg_task.await.unwrap().unwrap();
    let expected_uri = rustcode_platform::path_to_file_uri(&chosen_file);
    assert_eq!(dlg_result, json!([expected_uri]));
}

// =============================================================================
// 4. M2.2: `ExtensionContext.environmentVariableCollection` -> local & remote PTYs
// =============================================================================

struct CapturingPtyBackend;
impl PtyBackend for CapturingPtyBackend {
    fn write_input(&mut self, _data: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn read_output(&mut self) -> Vec<u8> {
        Vec::new()
    }
    fn resize(&mut self, _rows: u16, _cols: u16) -> Result<(), String> {
        Ok(())
    }
    fn send_signal(&mut self, _signal: TerminalSignal) -> Result<(), String> {
        Ok(())
    }
    fn is_alive(&self) -> bool {
        true
    }
    fn try_wait(&mut self) -> Option<i32> {
        None
    }
}

struct CapturingSpawner {
    label: Option<String>,
    captured_envs: Arc<parking_lot::Mutex<Vec<BTreeMap<String, String>>>>,
}

impl PtySpawner for CapturingSpawner {
    fn spawn_pty(
        &self,
        _shell: Option<&str>,
        _cwd: &Path,
        env: &BTreeMap<String, String>,
        _rows: u16,
        _cols: u16,
    ) -> Result<Box<dyn PtyBackend>, String> {
        self.captured_envs.lock().push(env.clone());
        Ok(Box::new(CapturingPtyBackend))
    }

    fn label(&self) -> Option<String> {
        self.label.clone()
    }
}

fn get_env_platform<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    if cfg!(windows) {
        let matches: Vec<(&str, &str)> = env
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert!(
            matches.len() <= 1,
            "expected at most one case-insensitive entry for {key}, got {matches:?}"
        );
        matches.first().map(|(_, v)| *v)
    } else {
        env.get(key).map(String::as_str)
    }
}

#[test]
fn test_m2_2_env_var_collection_applied_to_local_and_remote_ptys() {
    let ctx = RustCodeContext::new();
    let mut window = ctx.create_window().with_pty_enabled(true);
    let bridge = window.language_bridge.as_ref().unwrap().clone();
    let env_mgr = bridge.env_manager.env_var_manager();
    env_mgr.upsert_mutator(
        "test.envext",
        None,
        true,
        EnvVarMutator {
            variable: "MY_EXT_TOKEN".to_string(),
            mutator_type: EnvVarMutatorType::Replace,
            value: "token_xyz".to_string(),
            options: EnvVarMutatorOptions::default(),
        },
    );
    env_mgr.upsert_mutator(
        "test.envext",
        None,
        true,
        EnvVarMutator {
            variable: "PATH".to_string(),
            mutator_type: EnvVarMutatorType::Prepend,
            value: "/ext/tools:".to_string(),
            options: EnvVarMutatorOptions::default(),
        },
    );
    env_mgr.upsert_mutator(
        "test.envext",
        None,
        true,
        EnvVarMutator {
            variable: "RUSTFLAGS".to_string(),
            mutator_type: EnvVarMutatorType::Append,
            value: " -C target-cpu=native".to_string(),
            options: EnvVarMutatorOptions::default(),
        },
    );

    // 1. Local PTY spawner (`label() == None`): inherits host env & applies mutations
    let local_envs = Arc::new(parking_lot::Mutex::new(Vec::new()));
    window.view.terminal_panel.set_default_pty_spawner(Some(Arc::new(
        CapturingSpawner {
            label: None,
            captured_envs: Arc::clone(&local_envs),
        },
    )));
    let _ = window
        .view
        .terminal_panel
        .manager
        .create_pty_terminal(Some("local"), None, None, 24, 80)
        .unwrap();
    let captured_local = local_envs.lock().pop().expect("local PTY should be spawned");
    assert_eq!(
        get_env_platform(&captured_local, "MY_EXT_TOKEN"),
        Some("token_xyz")
    );
    let local_path = get_env_platform(&captured_local, "PATH");
    assert!(
        local_path.is_some_and(|p| p.starts_with("/ext/tools:")),
        "local PTY PATH should have prepended /ext/tools:, got {local_path:?}"
    );
    let local_rustflags = get_env_platform(&captured_local, "RUSTFLAGS");
    assert!(
        local_rustflags.is_some_and(|f| f.ends_with(" -C target-cpu=native")),
        "local PTY RUSTFLAGS should have appended flag, got {local_rustflags:?}"
    );

    // 2. Remote PTY spawner (`label() == Some(...)`): forwards extension mutations without leaking host env
    let remote_envs = Arc::new(parking_lot::Mutex::new(Vec::new()));
    window
        .view
        .terminal_panel
        .set_pty_spawner(Some(Arc::new(CapturingSpawner {
            label: Some("ssh-remote+prod".to_string()),
            captured_envs: Arc::clone(&remote_envs),
        })));
    let _ = window
        .view
        .terminal_panel
        .manager
        .create_pty_terminal(Some("remote"), None, None, 24, 80)
        .unwrap();
    let captured_remote = remote_envs
        .lock()
        .pop()
        .expect("remote PTY should be spawned");
    assert_eq!(
        captured_remote.get("MY_EXT_TOKEN").map(String::as_str),
        Some("token_xyz")
    );
    assert_eq!(
        captured_remote.get("PATH").map(String::as_str),
        Some("/ext/tools:")
    );
}

// =============================================================================
// 5. M2.3: Decorations rendering, snippets, EOL, progress, comments, testing, pty, watcher
// =============================================================================

#[tokio::test]
async fn test_m2_3_decorations_rendering_editor_ops_comments_testing_pty_and_watcher() {
    let tmp = temp_dir("m2_3_handlers");
    let _guard = DirCleanup(tmp.clone());
    let file_path = tmp.join("demo.rs");
    std::fs::write(&file_path, "fn main() {\n    let x = 1;\n}\n").unwrap();

    let ctx = RustCodeContext::new();
    let mut window = ctx.create_window();
    window.open_workspace(&tmp);
    window.open_path(&file_path, false);
    let uri = window
        .view
        .editor_area
        .find_open_tab_uri_for_path(&file_path)
        .unwrap();
    let bridge = window.language_bridge.as_ref().unwrap().clone();

    // --- TextEditorDecorationType + setDecorations rendered in EditorView ---
    bridge
        .window_manager
        .handle_rpc_call(
            "window.createTextEditorDecorationType",
            &json!({
                "key": "blame_dec",
                "options": {
                    "backgroundColor": "rgba(255, 200, 0, 0.25)",
                    "border": "1px solid #ffaa00",
                    "overviewRulerColor": "#ffaa00",
                    "after": {
                        "contentText": " // inline blame",
                        "color": "#88ccff"
                    }
                }
            }),
        )
        .await
        .unwrap();
    bridge
        .window_manager
        .handle_rpc_call(
            "window.setTextEditorDecorations",
            &json!({
                "uri": uri,
                "decorationTypeKey": "blame_dec",
                "rangesOrOptions": [{
                    "range": { "start": { "line": 1, "character": 4 }, "end": { "line": 1, "character": 14 } }
                }]
            }),
        )
        .await
        .unwrap();

    // --- insertSnippet, setTextEditorEol, revealRange ---
    bridge
        .window_manager
        .handle_rpc_call(
            "window.setTextEditorEol",
            &json!({ "uri": uri, "eol": 2 }),
        )
        .await
        .unwrap();
    bridge
        .window_manager
        .handle_rpc_call(
            "window.insertSnippet",
            &json!({
                "uri": uri,
                "snippet": "// ${1:inserted}\n",
                "location": { "line": 0, "character": 0 }
            }),
        )
        .await
        .unwrap();
    bridge
        .window_manager
        .handle_rpc_call(
            "window.revealTextEditorRange",
            &json!({
                "uri": uri,
                "range": { "start": { "line": 2, "character": 0 }, "end": { "line": 2, "character": 5 } },
                "revealType": 2
            }),
        )
        .await
        .unwrap();

    // --- Progress notifications (Notification + Window status bar) & setStatusBarMessage ---
    bridge
        .window_manager
        .handle_rpc_call(
            "window.startProgress",
            &json!({ "id": "prog_1", "location": 10, "title": "Indexing Workspace", "cancellable": true }),
        )
        .await
        .unwrap();
    bridge
        .window_manager
        .handle_rpc_call(
            "window.reportProgress",
            &json!({ "id": "prog_1", "message": "50%", "increment": 50 }),
        )
        .await
        .unwrap();
    bridge
        .status_bar_manager
        .handle_rpc_call(
            "window.setStatusBarMessage",
            &json!({ "id": "msg_1", "text": "Build Ready" }),
        )
        .unwrap();

    // --- ExtHostCommentsManager -> EditorView comment threads ---
    bridge
        .comments_manager
        .handle_rpc_call(
            "comments.createCommentController",
            &json!({ "id": "pr-review", "label": "PR Review" }),
        )
        .unwrap();
    bridge
        .comments_manager
        .handle_rpc_call(
            "comments.createCommentThread",
            &json!({
                "controllerId": "pr-review",
                "id": "t1",
                "uri": uri,
                "range": { "start": { "line": 1, "character": 0 }, "end": { "line": 1, "character": 10 } },
                "comments": [{ "author": { "name": "Alice" }, "body": "Looks great!" }]
            }),
        )
        .unwrap();

    // --- ExtHostTestManager live ItemPatched + CoverageAdded ---
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.createController",
            &json!({ "id": "cargo-test", "label": "Cargo Tests" }),
        )
        .unwrap();
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.updateItems",
            &json!({
                "controllerId": "cargo-test",
                "items": [{ "id": "t_add", "label": "test_add", "uri": uri }]
            }),
        )
        .unwrap();
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.updateTestItem",
            &json!({
                "controllerId": "cargo-test",
                "itemId": "t_add",
                "patch": { "description": "fast unit test", "busy": true }
            }),
        )
        .unwrap();
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "run_1", "controllerId": "cargo-test", "name": "Run 1" }),
        )
        .unwrap();
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.addCoverage",
            &json!({
                "runId": "run_1",
                "coverage": {
                    "uri": uri,
                    "statementCoverage": { "covered": 8, "total": 10 }
                }
            }),
        )
        .unwrap();

    // --- Pseudoterminal (options.pty) attached to TerminalPanelView ---
    bridge
        .terminal_manager
        .handle_rpc_call(
            "window.createTerminal",
            &json!({ "id": "ext_pty_1", "name": "Custom PTY", "isExtensionTerminal": true }),
        )
        .unwrap();
    bridge
        .terminal_manager
        .handle_rpc_call(
            "window.writeTerminalPty",
            &json!({ "id": "ext_pty_1", "data": "Hello from Pseudoterminal!\r\n" }),
        )
        .unwrap();

    // Sync everything via live WorkbenchWindow poll!
    window.poll_runtime_events();

    // Assert decorations + snippet + EOL + comments on EditorView
    let ed = window
        .view
        .editor_area
        .any_editor_for_uri(&uri)
        .expect("editor should exist");
    assert_eq!(ed.active_decoration_count(), 1);
    assert_eq!(ed.end_of_line(), EndOfLine::Crlf);
    assert!(ed.text().starts_with("// inserted"));
    assert_eq!(ed.comment_threads().len(), 1);

    // Render live Scene and confirm inline decoration text appears in rendered output!
    let mut surface = MockRenderSurface::new(1280.0, 800.0);
    let scene = window.render(&mut surface);
    assert!(
        scene.contains_text("inline blame"),
        "expected inline after-decoration text to render in EditorView scene"
    );

    // Assert status bar progress + message
    let all_sb_items: Vec<&str> = window
        .view
        .status_bar
        .model
        .left_items()
        .into_iter()
        .chain(window.view.status_bar.model.right_items())
        .map(|i| i.text.as_str())
        .collect();
    assert!(
        all_sb_items.iter().any(|t| t.contains("Indexing Workspace")),
        "expected progress item in status bar, got {all_sb_items:?}"
    );
    assert!(
        all_sb_items.iter().any(|t| t.contains("Build Ready")),
        "expected setStatusBarMessage item in status bar, got {all_sb_items:?}"
    );

    // Assert test coverage summary
    assert_eq!(window.view.testing_view.coverage_summary(), (8, 10));

    // Assert Pseudoterminal created and received ptyWrite data
    let pty_term = window
        .view
        .terminal_panel
        .manager
        .terminals()
        .iter()
        .find(|t| t.title == "Custom PTY")
        .expect("Pseudoterminal should exist in TerminalPanelView");
    assert!(window
        .view
        .terminal_panel
        .is_extension_pty_terminal(&pty_term.id));

    // Assert live tabGroups, activeColorTheme, and window focus notifications
    window.push_tab_groups_to_bridge();
    assert!(!bridge.window_manager.tab_groups().is_empty());
    window.push_active_color_theme_to_bridge();
    window.notify_window_focus_changed(false);
    assert!(!bridge.window_manager.window_focus_state().focused);

    // --- Real FileSystemWatcher -> ExtHostFileWatcherManager::dispatch_fs_change ---
    bridge
        .file_watcher_manager
        .handle_rpc_call(
            "workspace.createFileSystemWatcher",
            &json!({ "id": "fw_1", "globPattern": "**/*.rs" }),
        )
        .unwrap();
    let mut rt_loop = RuntimeLoop::new(RuntimeLoopConfig {
        disable_extensions: true,
        ..Default::default()
    })
    .unwrap();
    rt_loop.tick(&mut window);
    std::fs::write(&file_path, "fn main() { println!(\"changed\"); }\n").unwrap();
    let mut watcher_fired = false;
    for _ in 0..240 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        rt_loop.tick(&mut window);
        let events = bridge.file_watcher_manager.take_pending_events();
        if events.iter().any(|ev| {
            matches!(ev, ExtFileWatcherEvent::FsEventDispatched { watcher_id, .. } if watcher_id == "fw_1")
        }) {
            watcher_fired = true;
            break;
        }
    }
    assert!(
        watcher_fired,
        "expected RuntimeLoop FileSystemWatcher to dispatch change into ExtHostFileWatcherManager"
    );
    rt_loop.shutdown_async(&mut window).await;
}

// =============================================================================
// 6. M2.4: ALL manifest contribution points + Theme hot-install non-overwrite
// =============================================================================

#[test]
fn test_m2_4_all_manifest_contributions_and_theme_hot_install_non_overwrite() {
    let tmp = temp_dir("m2_4_contribs");
    let _guard = DirCleanup(tmp.clone());
    let ext_dir = tmp.join("zlang-full");
    std::fs::create_dir_all(ext_dir.join("syntaxes")).unwrap();
    std::fs::create_dir_all(ext_dir.join("schemas")).unwrap();
    std::fs::create_dir_all(ext_dir.join("themes")).unwrap();

    // Minimal valid TextMate grammar
    std::fs::write(
        ext_dir.join("syntaxes/zlang.tmLanguage.json"),
        r#"{
            "name": "ZLang",
            "scopeName": "source.zlang",
            "fileTypes": ["zl"],
            "patterns": [
                { "name": "keyword.control.zlang", "match": "\\b(zfn|zlet)\\b" }
            ]
        }"#,
    )
    .unwrap();
    std::fs::write(
        ext_dir.join("lang-cfg.json"),
        r#"{ "comments": { "lineComment": ";;" } }"#,
    )
    .unwrap();
    std::fs::write(
        ext_dir.join("schemas/zconfig.schema.json"),
        r#"{
            "type": "object",
            "required": ["version"],
            "properties": {
                "version": { "type": "integer" }
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        ext_dir.join("themes/zneon.json"),
        r##"{ "name": "Z Neon", "type": "dark", "colors": { "editor.background": "#110022" } }"##,
    )
    .unwrap();

    std::fs::write(
        ext_dir.join("package.json"),
        r##"{
            "name": "zlang-full",
            "publisher": "Phase2",
            "version": "1.0.0",
            "contributes": {
                "languages": [{
                    "id": "zlang",
                    "aliases": ["ZLang"],
                    "extensions": [".zl"],
                    "firstLine": "^#!.*zlang",
                    "configuration": "./lang-cfg.json"
                }],
                "grammars": [{
                    "language": "zlang",
                    "scopeName": "source.zlang",
                    "path": "./syntaxes/zlang.tmLanguage.json"
                }],
                "keybindings": [{
                    "command": "zlang.magic",
                    "key": "ctrl+alt+z",
                    "args": { "mode": "turbo" }
                }],
                "configuration": {
                    "title": "ZLang",
                    "properties": {
                        "zlang.maxDepth": {
                            "type": "number",
                            "default": 42,
                            "description": "Maximum ZLang recursion depth"
                        }
                    }
                },
                "configurationDefaults": {
                    "zlang.defaultBanner": "ready"
                },
                "jsonValidation": [{
                    "fileMatch": "zconfig.json",
                    "url": "./schemas/zconfig.schema.json"
                }],
                "debuggers": [{
                    "type": "zdbg",
                    "label": "ZLang Debugger",
                    "initialConfigurations": [{
                        "name": "Launch Z",
                        "type": "zdbg",
                        "request": "launch"
                    }]
                }],
                "taskDefinitions": [{
                    "type": "zbuild",
                    "required": ["target"]
                }],
                "problemPatterns": [{
                    "name": "zpattern",
                    "regexp": "^(.*):(\\d+):(\\d+):\\s+(.*)$",
                    "file": 1,
                    "line": 2,
                    "column": 3,
                    "message": 4
                }],
                "authentication": [{
                    "id": "zcloud",
                    "label": "ZCloud Account"
                }],
                "colors": [{
                    "id": "zlang.badge",
                    "description": "Badge color",
                    "defaults": { "dark": "#ff00aa", "light": "#aa00ff" }
                }],
                "breakpoints": [{ "language": "zlang" }],
                "notebooks": [{
                    "type": "zbook",
                    "displayName": "Z Notebook",
                    "selector": [{ "filenamePattern": "*.znb" }]
                }],
                "terminal": {
                    "profiles": [{ "id": "zshell", "title": "Z Shell" }]
                },
                "walkthroughs": [{
                    "id": "zlang.start",
                    "title": "Get Started with ZLang",
                    "description": "Quick tour",
                    "steps": [{
                        "id": "step1",
                        "title": "Create a .zl file",
                        "description": "Write your first zfn"
                    }]
                }],
                "resourceLabelFormatters": [{
                    "scheme": "zmem",
                    "formatting": { "label": "${path}", "separator": "/" }
                }],
                "commands": [{
                    "command": "zlang.magic",
                    "title": "Run Z Magic",
                    "shortTitle": "Z Magic",
                    "enablement": "zlangEnabled"
                }],
                "themes": [{
                    "label": "Z Neon",
                    "uiTheme": "vs-dark",
                    "path": "./themes/zneon.json"
                }]
            }
        }"##,
    )
    .unwrap();

    let mut ctx = RustCodeContext::new();
    let _ = ctx.theme.register_builtin_themes(None);
    ctx.ext_loader.load_from_dir(&ext_dir).unwrap();
    let mut window = ctx.create_window();

    // 1. languages & grammars
    assert_eq!(
        window
            .detect_contributed_language_for_file("app.zl", None)
            .as_deref(),
        Some("zlang")
    );
    assert_eq!(
        window
            .detect_contributed_language_for_file("script", Some("#!/usr/bin/env zlang"))
            .as_deref(),
        Some("zlang")
    );
    assert!(window.view.editor_area.grammar_registry.has_language("zlang"));
    let zl_file = tmp.join("app.zl");
    std::fs::write(&zl_file, "zfn hello() { zlet a = 1; }\n").unwrap();
    window.open_path(&zl_file, false);
    assert_eq!(
        window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .document
            .as_ref()
            .unwrap()
            .read()
            .language_id,
        "zlang"
    );

    // 2. keybindings with args
    assert_eq!(
        window
            .keybindings
            .lookup_keybinding("zlang.magic")
            .as_deref(),
        Some("Ctrl+Alt+Z")
    );
    let combo = KeyCombo::parse("ctrl+alt+z").unwrap();
    let resolved = window
        .keybindings
        .handle_key_with_args(&combo, &window.context_keys);
    assert_eq!(
        resolved,
        Some(("zlang.magic".to_string(), Some(json!({ "mode": "turbo" }))))
    );

    // 3. configuration & configurationDefaults -> ConfigurationService & SettingsUiView
    assert_eq!(window.config.get::<i64>("zlang.maxDepth"), Some(42));
    assert_eq!(
        window.config.get::<String>("zlang.defaultBanner").as_deref(),
        Some("ready")
    );
    window.open_settings();
    let has_setting = window
        .view
        .editor_area
        .settings_views
        .values()
        .any(|sv| sv.state.all_items.iter().any(|it| it.key == "zlang.maxDepth"));
    assert!(has_setting, "expected zlang.maxDepth in SettingsUiView");

    // 4. jsonValidation -> live diagnostics on invalid JSON
    let zcfg = tmp.join("zconfig.json");
    std::fs::write(&zcfg, r#"{ "other": true }"#).unwrap();
    window.open_path(&zcfg, false);
    let zcfg_uri = window
        .view
        .editor_area
        .find_open_tab_uri_for_path(&zcfg)
        .unwrap();
    window.validate_json_document_if_applicable(&zcfg_uri);
    let diags = window
        .language_bridge
        .as_ref()
        .unwrap()
        .diagnostic_manager
        .get_diagnostics_for_uri(&zcfg_uri);
    assert!(
        diags.iter().any(|d| d.message.contains("version")),
        "expected jsonValidation diagnostic for missing required 'version', got: {diags:?}"
    );

    // 5. debuggers, taskDefinitions, authentication, colors, breakpoints, notebooks, terminal,
    //    walkthroughs, resourceLabelFormatters, commands.enablement/shortTitle
    assert!(window
        .view
        .debug_sidebar
        .launch_configurations
        .iter()
        .any(|c| c.name == "Launch Z" && c.adapter_type == "zdbg"));
    assert!(window
        .task_runner
        .contributed_task_definitions
        .iter()
        .any(|d| d.task_type == "zbuild"));
    assert!(window
        .accounts_summary()
        .iter()
        .any(|(id, _, _)| id == "zcloud"));
    assert_eq!(
        window.contributed_color_default("zlang.badge"),
        Some("#ff00aa")
    );
    assert!(window.supports_breakpoints_for_language("zlang"));
    assert!(window
        .find_matching_notebook_contribution("experiment.znb")
        .is_some());
    assert!(window
        .view
        .terminal_panel
        .contributed_profiles()
        .iter()
        .any(|p| p.id == "zshell"));
    window.handle_builtin_command_effects("workbench.action.showWelcomePage");
    assert!(window
        .view
        .editor_area
        .welcome_views
        .values()
        .any(|wv| wv
            .all_walkthroughs()
            .iter()
            .any(|w| w.id == "Phase2.zlang-full.zlang.start" && w.title == "Get Started with ZLang")));
    assert!(window
        .format_resource_label("zmem:///alpha/beta.zl")
        .is_some());
    assert!(!window.is_command_enabled("zlang.magic"));
    window.context_keys.set_bool("zlangEnabled", true);
    assert!(window.is_command_enabled("zlang.magic"));
    assert_eq!(
        window
            .contributed_command_title("zlang.magic", true)
            .as_deref(),
        Some("Z Magic")
    );

    // 6. Theme hot-install MUST NOT overwrite the user's active color theme!
    window.theme.set_theme_by_name("Default Light+").unwrap();
    let active_theme_before = window.theme.current().name.clone();
    assert_eq!(window.theme.current().kind, ThemeKind::Light);

    let hot_theme_dir = tmp.join("hot-dark-theme");
    std::fs::create_dir_all(hot_theme_dir.join("themes")).unwrap();
    std::fs::write(
        hot_theme_dir.join("themes/obsidian.json"),
        r##"{ "name": "Hot Obsidian", "type": "dark", "colors": { "editor.background": "#050505" } }"##,
    )
    .unwrap();
    std::fs::write(
        hot_theme_dir.join("package.json"),
        r#"{
            "name": "hot-obsidian",
            "publisher": "ThemeAuthor",
            "version": "1.0.0",
            "contributes": {
                "themes": [{
                    "label": "Hot Obsidian",
                    "uiTheme": "vs-dark",
                    "path": "./themes/obsidian.json"
                }]
            }
        }"#,
    )
    .unwrap();

    let mut hot_loader = ExtensionLoader::new();
    let loaded_hot = hot_loader.load_from_dir(&hot_theme_dir).unwrap().clone();
    window.apply_loaded_extension_contributions(&loaded_hot);

    assert!(
        window.theme.get_theme("Hot Obsidian").is_some(),
        "hot-installed theme must be registered in ThemeService"
    );
    assert_eq!(
        window.theme.current().name,
        active_theme_before,
        "hot-installing a theme extension must NEVER silently overwrite the user's active theme!"
    );
    assert_eq!(window.theme.current().kind, ThemeKind::Light);
}

// =============================================================================
// 7. Verifier regression tests (UTF-8 detection, Restricted Mode workspaceContains,
//    per-window command activation isolation, incremental jsonValidation hot-install)
// =============================================================================

#[test]
fn test_verifier_utf8_filename_language_detection_no_panic() {
    let tmp = temp_dir("utf8_lang_detect");
    let _guard = DirCleanup(tmp.clone());
    let ext_dir = tmp.join("utf8-lang-ext");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "utf8-lang-ext",
            "publisher": "Phase2",
            "version": "1.0.0",
            "contributes": {
                "languages": [
                    { "id": "clang-custom", "extensions": [".clang"] },
                    { "id": "c-custom", "extensions": [".c"] }
                ]
            }
        }"#,
    )
    .unwrap();

    let mut ctx = RustCodeContext::new();
    ctx.ext_loader.load_from_dir(&ext_dir).unwrap();
    let window = ctx.create_window();

    // "日本語.c" is 11 bytes: offset 11 - 6 = 5 lands inside the 3-byte UTF-8 char '本'.
    // Byte-slice comparison must not panic and must match ".c".
    assert_eq!(
        window
            .detect_contributed_language_for_file("日本語.c", None)
            .as_deref(),
        Some("c-custom")
    );
    assert_eq!(
        window
            .detect_contributed_language_for_file("/dir/🚀é.c", None)
            .as_deref(),
        Some("c-custom")
    );
    assert_eq!(
        window
            .detect_contributed_language_for_file("日本語.CLANG", None)
            .as_deref(),
        Some("clang-custom")
    );
}

#[tokio::test]
async fn test_verifier_workspace_contains_respects_restricted_mode_when_safe_ext_also_matches() {
    let tmp = temp_dir("ws_contains_trust");
    let _guard = DirCleanup(tmp.clone());
    let ws_dir = tmp.join("untrusted-proj");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::write(ws_dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

    let safe_dir = tmp.join("safe-ext");
    std::fs::create_dir_all(&safe_dir).unwrap();
    std::fs::write(
        safe_dir.join("package.json"),
        r#"{
            "name": "safe-ws",
            "publisher": "SafePub",
            "version": "1.0.0",
            "activationEvents": ["workspaceContains:Cargo.toml"],
            "capabilities": { "untrustedWorkspaces": { "supported": true } }
        }"#,
    )
    .unwrap();

    let unsafe_dir = tmp.join("unsafe-ext");
    std::fs::create_dir_all(&unsafe_dir).unwrap();
    std::fs::write(
        unsafe_dir.join("package.json"),
        r#"{
            "name": "unsafe-ws",
            "publisher": "UnsafePub",
            "version": "1.0.0",
            "activationEvents": ["workspaceContains:Cargo.toml"],
            "capabilities": { "untrustedWorkspaces": { "supported": false } }
        }"#,
    )
    .unwrap();

    let mut ctx = RustCodeContext::new();
    ctx.ext_loader.load_from_dir(&safe_dir).unwrap();
    ctx.ext_loader.load_from_dir(&unsafe_dir).unwrap();
    let shared_loader = Arc::new(parking_lot::RwLock::new(ctx.ext_loader.clone()));
    ctx.language_bridge
        .set_extension_loader(Arc::clone(&shared_loader));
    ctx.set_shared_extension_loader(Arc::clone(&shared_loader));

    let mut window = ctx.create_window();
    // Enforce Restricted Mode (untrusted workspace)
    let trust = rustcode_platform::trust::WorkspaceTrustService::in_memory();
    window.set_trust_service(trust);
    window.open_workspace(&ws_dir);
    window.sync_workspace_trust();
    assert!(!window.is_workspace_trusted());

    let mut rt_loop = RuntimeLoop::new_with_shared_loader(
        RuntimeLoopConfig {
            disable_extensions: false,
            ..Default::default()
        },
        Arc::clone(&shared_loader),
    )
    .unwrap();

    rt_loop.tick(&mut window);
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(15)).await;
        rt_loop.tick(&mut window);
        if window
            .language_bridge
            .as_ref()
            .unwrap()
            .env_manager
            .get_extension("SafePub.safe-ws")
            .is_some_and(|s| s.is_active)
        {
            break;
        }
    }

    let bridge = window.language_bridge.as_ref().unwrap().clone();
    assert!(
        bridge
            .env_manager
            .get_extension("SafePub.safe-ws")
            .is_some_and(|s| s.is_active),
        "untrusted-safe workspaceContains extension should activate in Restricted Mode"
    );
    assert!(
        !bridge
            .env_manager
            .get_extension("UnsafePub.unsafe-ws")
            .is_some_and(|s| s.is_active),
        "untrusted workspaceContains extension MUST NOT activate in Restricted Mode even when a safe extension also matches"
    );

    // Grant trust -> previously withheld extension now activates automatically!
    window.grant_workspace_trust().unwrap();
    assert!(window.is_workspace_trusted());
    rt_loop.tick(&mut window);
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(15)).await;
        rt_loop.tick(&mut window);
        if bridge
            .env_manager
            .get_extension("UnsafePub.unsafe-ws")
            .is_some_and(|s| s.is_active)
        {
            break;
        }
    }
    assert!(
        bridge
            .env_manager
            .get_extension("UnsafePub.unsafe-ws")
            .is_some_and(|s| s.is_active),
        "withheld workspaceContains extension should activate once trust is granted"
    );

    rt_loop.shutdown_async(&mut window).await;
}

#[tokio::test]
async fn test_verifier_cross_window_command_activation_isolation() {
    let tmp = temp_dir("cross_win_cmd");
    let _guard = DirCleanup(tmp.clone());
    let ext_dir = tmp.join("cmd-ext");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "cmd-iso",
            "publisher": "Phase2",
            "version": "1.0.0",
            "activationEvents": ["onCommand:cmdIso.ping"],
            "contributes": {
                "commands": [
                    { "command": "cmdIso.ping", "title": "Ping Isolated" }
                ]
            }
        }"#,
    )
    .unwrap();

    let mut ctx = RustCodeContext::new();
    ctx.ext_loader.load_from_dir(&ext_dir).unwrap();
    let shared_loader = Arc::new(parking_lot::RwLock::new(ctx.ext_loader.clone()));
    ctx.language_bridge
        .set_extension_loader(Arc::clone(&shared_loader));
    ctx.set_shared_extension_loader(Arc::clone(&shared_loader));

    let mut win_a = ctx.create_window();
    let mut win_b = ctx.create_window();
    let bridge_a = win_a.language_bridge.as_ref().unwrap().clone();
    let bridge_b = win_b.language_bridge.as_ref().unwrap().clone();
    assert!(!Arc::ptr_eq(&bridge_a, &bridge_b));

    let mut rt_loop = RuntimeLoop::new_with_shared_loader(
        RuntimeLoopConfig {
            disable_extensions: false,
            ..Default::default()
        },
        Arc::clone(&shared_loader),
    )
    .unwrap();

    rt_loop.register_contributed_command_stubs(&mut win_a);
    rt_loop.register_contributed_command_stubs(&mut win_b);
    // Focus Window A as the active window so only Window B's explicit dispatch routes to B.
    rt_loop.set_active_window(&win_a);

    // Invoke contributed command in Window B!
    win_b.run_menu_command("cmdIso.ping");

    // Tick Window A FIRST — it must NEVER steal Window B's queued command activation!
    rt_loop.tick(&mut win_a);
    tokio::time::sleep(Duration::from_millis(40)).await;
    rt_loop.tick(&mut win_a);
    assert!(
        !bridge_a
            .env_manager
            .get_extension("Phase2.cmd-iso")
            .is_some_and(|s| s.is_active),
        "command invoked in Window B must NOT activate extension on Window A's host"
    );

    // Now tick Window B — it drains its own isolated queue and activates ONLY on Window B!
    for _ in 0..30 {
        rt_loop.tick(&mut win_b);
        if bridge_b
            .env_manager
            .get_extension("Phase2.cmd-iso")
            .is_some_and(|s| s.is_active)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        bridge_b
            .env_manager
            .get_extension("Phase2.cmd-iso")
            .is_some_and(|s| s.is_active),
        "command invoked in Window B must activate extension on Window B's host"
    );
    assert!(
        !bridge_a
            .env_manager
            .get_extension("Phase2.cmd-iso")
            .is_some_and(|s| s.is_active),
        "Window A's extension host must remain unaffected"
    );

    rt_loop.shutdown_async(&mut win_a).await;
    rt_loop.shutdown_async(&mut win_b).await;
}

#[test]
fn test_verifier_hot_install_preserves_existing_json_validation_schemas() {
    let tmp = temp_dir("json_val_merge");
    let _guard = DirCleanup(tmp.clone());

    let ext_a_dir = tmp.join("ext-a");
    std::fs::create_dir_all(ext_a_dir.join("schemas")).unwrap();
    std::fs::write(
        ext_a_dir.join("schemas/alpha.schema.json"),
        r#"{ "type": "object", "required": ["alphaKey"] }"#,
    )
    .unwrap();
    std::fs::write(
        ext_a_dir.join("package.json"),
        r#"{
            "name": "ext-a",
            "publisher": "Phase2",
            "version": "1.0.0",
            "contributes": {
                "jsonValidation": [
                    { "fileMatch": "alpha.json", "url": "./schemas/alpha.schema.json" }
                ]
            }
        }"#,
    )
    .unwrap();

    let ext_b_dir = tmp.join("ext-b");
    std::fs::create_dir_all(ext_b_dir.join("schemas")).unwrap();
    std::fs::write(
        ext_b_dir.join("schemas/beta.schema.json"),
        r#"{ "type": "object", "required": ["betaKey"] }"#,
    )
    .unwrap();
    std::fs::write(
        ext_b_dir.join("package.json"),
        r#"{
            "name": "ext-b",
            "publisher": "Phase2",
            "version": "1.0.0",
            "contributes": {
                "jsonValidation": [
                    { "fileMatch": "beta.json", "url": "./schemas/beta.schema.json" }
                ]
            }
        }"#,
    )
    .unwrap();

    let mut ctx = RustCodeContext::new();
    ctx.ext_loader.load_from_dir(&ext_a_dir).unwrap();
    let mut window = ctx.create_window();

    // Hot-install ext-b: MUST merge its jsonValidation schema without wiping ext-a's!
    let mut hot_loader = ExtensionLoader::new();
    let loaded_b = hot_loader.load_from_dir(&ext_b_dir).unwrap().clone();
    window.apply_loaded_extension_contributions(&loaded_b);

    let alpha_file = tmp.join("alpha.json");
    let beta_file = tmp.join("beta.json");
    std::fs::write(&alpha_file, "{}").unwrap();
    std::fs::write(&beta_file, "{}").unwrap();
    window.open_path(&alpha_file, false);
    window.open_path(&beta_file, false);
    let alpha_uri = window
        .view
        .editor_area
        .find_open_tab_uri_for_path(&alpha_file)
        .unwrap();
    let beta_uri = window
        .view
        .editor_area
        .find_open_tab_uri_for_path(&beta_file)
        .unwrap();

    window.validate_json_document_if_applicable(&alpha_uri);
    window.validate_json_document_if_applicable(&beta_uri);

    let dm = &window.language_bridge.as_ref().unwrap().diagnostic_manager;
    let alpha_diags = dm.get_diagnostics_for_uri(&alpha_uri);
    let beta_diags = dm.get_diagnostics_for_uri(&beta_uri);
    assert!(
        alpha_diags.iter().any(|d| d.message.contains("alphaKey")),
        "existing extension A jsonValidation schema must survive hot-install of extension B; got {alpha_diags:?}"
    );
    assert!(
        beta_diags.iter().any(|d| d.message.contains("betaKey")),
        "hot-installed extension B jsonValidation schema must be active; got {beta_diags:?}"
    );
}
