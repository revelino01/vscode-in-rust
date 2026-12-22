//! Integration tests verifying live desktop/workbench wiring for Integrated Terminal,
//! terminal-backed Tasks, Rich Output, Testing & Coverage, Notebooks, hardened Webviews
//! with Z-order occlusion, Simple Browser, and PDF Preview.

use rustcode_app::RustCodeContext;
use rustcode_ext_host::provider::{LanguageFeatureBridge, ProviderRegistry};
use rustcode_ext_host::rpc::RpcBridge;
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::render::{MockRenderSurface, Rect};
use rustcode_protocols::lsp::LspClientManager;
use rustcode_workbench::output_panel::{OutputAction, OutputLogLevel};
use rustcode_workbench::tasks::HeadlessTaskTerminalLauncher;
use rustcode_workbench::terminal_panel::TerminalTabsHideCondition;
use rustcode_workbench::testing::{TestStackFrame, TestingExtendedAction};
use rustcode_workbench::webview::{is_pdf_path, is_simple_browser_uri, SimpleBrowserAction};
use rustcode_workbench::window::editor_uri_for_terminal;
use rustcode_workbench::FocusedRegion;
use serde_json::json;
use std::sync::Arc;

fn make_test_bridge() -> Arc<LanguageFeatureBridge> {
    Arc::new(LanguageFeatureBridge::new(
        Arc::new(ProviderRegistry::new()),
        Arc::new(RpcBridge::new()),
        Arc::new(LspClientManager::new()),
    ))
}

#[test]
fn test_terminal_settings_theme_workspace_paths_and_insert_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("README.md"), "# demo\n").expect("write readme");
    std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write main");

    let app = RustCodeContext::new();
    let mut window = app.create_window();
    window.open_workspace(dir.path());

    assert!(
        window
            .view
            .terminal_panel
            .workspace_paths
            .iter()
            .any(|p| p == "README.md"),
        "open_workspace must forward workspace paths for terminal inline suggest"
    );

    window
        .config
        .load_user_settings(
            r#"{
                "terminal.integrated.scrollback": 2500,
                "terminal.integrated.shellIntegration.enabled": false,
                "terminal.integrated.stickyScroll.enabled": false,
                "terminal.integrated.copyOnSelection": true,
                "terminal.integrated.tabs.hideCondition": "never"
            }"#,
        )
        .expect("load user settings");
    window.sync_configuration();

    assert!(!window.view.terminal_panel.sticky_scroll_enabled);
    assert!(window.view.terminal_panel.copy_on_selection);
    assert_eq!(
        window.view.terminal_panel.tabs_sidebar.hide_condition,
        TerminalTabsHideCondition::Never
    );
    assert_eq!(window.view.terminal_panel.manager.default_max_scrollback(), 2500);

    // Focus terminal panel and route `Insert` key directly.
    window.view.layout.mutate(|l| {
        l.panel_visible = true;
        l.set_panel_tab("terminal");
    });
    window
        .view
        .terminal_panel
        .ensure_default_terminal(Some(dir.path().to_path_buf()));
    window.view.terminal_panel.is_focused = true;
    window.view.focused_region = FocusedRegion::Panel;
    assert!(window.send_terminal_insert_key(Modifiers::none()));

    // Verify `LocalPtySpawner` built with default shell integration exposes scripts config.
    let spawner = rustcode_terminal::LocalPtySpawner::new()
        .with_shell_integration(rustcode_terminal::ShellIntegrationConfig::default());
    assert!(spawner.shell_integration().is_some());
}

#[test]
fn test_terminal_editor_tabs_events_clipboard_and_session_persistence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target_file = dir.path().join("sample.rs");
    std::fs::write(&target_file, "line1\nline2\nline3 hello world\n").expect("write sample");
    let session_file = dir.path().join("terminal-sessions.json");

    let app = RustCodeContext::new();
    let mut window = app.create_window();
    window.open_workspace(dir.path());
    let _ = window.configure_terminal_session_store(session_file.clone(), false);

    // Create a terminal in the editor area via built-in command and verify tab + rendering.
    window.handle_builtin_command_effects("workbench.action.terminal.createTerminalEditor");
    let descs = window.view.terminal_panel.editor_terminal_descriptors();
    assert_eq!(descs.len(), 1);
    let tid = descs[0].terminal_id.clone();
    let tab_uri = editor_uri_for_terminal(&tid);
    assert!(window
        .view
        .editor_area
        .model
        .current_group_ref()
        .tabs
        .iter()
        .any(|t| t.uri == tab_uri));

    // Rename terminal and verify `TerminalRenamed` event updates editor tab title.
    assert!(window
        .view
        .terminal_panel
        .rename_terminal(&tid, Some("Build Shell".to_string())));
    window.drain_terminal_panel_events();
    let renamed_title = window
        .view
        .editor_area
        .model
        .current_group_ref()
        .tabs
        .iter()
        .find(|t| t.uri == tab_uri)
        .map(|t| t.title.clone());
    assert_eq!(renamed_title.as_deref(), Some("Build Shell"));

    // Render scene hosting editor-area terminal cleanly.
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("Build Shell"));

    // Move terminal back to panel via command and verify editor tab closes.
    window.handle_builtin_command_effects("workbench.action.terminal.moveToTerminalPanel");
    assert!(window
        .view
        .terminal_panel
        .editor_terminal_descriptors()
        .is_empty());
    assert!(!window
        .view
        .editor_area
        .model
        .current_group_ref()
        .tabs
        .iter()
        .any(|t| t.uri == tab_uri));
    assert_eq!(window.view.layout.active_panel_tab, "terminal");

    // Verify `open_file_link_at` reveals 1-based line/column.
    assert!(window.open_file_link_at("sample.rs", Some(3), Some(7), Some(dir.path())));
    let pos = window
        .view
        .editor_area
        .active_editor()
        .expect("active editor")
        .cursor_state
        .primary()
        .active;
    assert_eq!((pos.line, pos.column), (2, 6));

    // Verify terminal session save/reload persistence round-trip.
    let saved = window.save_terminal_sessions_for_exit().expect("save sessions");
    assert!(saved >= 1);
    // Terminals are kept per workspace, in a file beside the no-folder one.
    let workspace_store = window
        .view
        .terminal_panel
        .session_store()
        .expect("session store")
        .store_path()
        .to_path_buf();
    assert!(workspace_store.is_file());
    assert_ne!(workspace_store, session_file);
    assert!(workspace_store.starts_with(dir.path().join("terminal-sessions")));
    let (detached_saved, _) = window
        .save_terminal_sessions_for_reload()
        .expect("save and detach");
    assert!(detached_saved >= 1);

    let mut restored_window = app.create_window();
    restored_window.open_workspace(dir.path());
    let restored_count =
        restored_window.configure_terminal_session_store(session_file.clone(), true);
    assert!(restored_count >= 1);

    // Another folder doesn't get this workspace's terminals.
    let other = tempfile::tempdir().expect("tempdir");
    let mut other_window = app.create_window();
    other_window.open_workspace(other.path());
    assert_eq!(other_window.configure_terminal_session_store(session_file, true), 0);
}

#[test]
fn test_terminal_ext_host_rpc_appearance_and_shell_integration_forwarding() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let app = RustCodeContext::new();
        let bridge = make_test_bridge();
        let mut window = app.create_window().with_language_bridge(Arc::clone(&bridge));

        // Create an extension terminal positioned in the editor area with icon/color.
        let created = bridge
            .handle_rpc_message_result(
                "window.createTerminal",
                json!({
                    "id": "ext-term-1",
                    "name": "Ext Editor Term",
                    "iconPath": "beaker",
                    "color": "terminal.ansiGreen",
                    "location": "editor"
                }),
            )
            .await
            .expect("createTerminal RPC");
        assert!(created.is_object());

        window.sync_ext_terminals();
        let descs = window.view.terminal_panel.editor_terminal_descriptors();
        assert_eq!(descs.len(), 1);
        assert_eq!(descs[0].icon.as_deref(), Some("beaker"));
        assert_eq!(descs[0].color.as_deref(), Some("terminal.ansiGreen"));

        // Verify `window.setTerminalAppearance` is forwarded through `bridge.rs`.
        let appear = bridge
            .handle_rpc_message_result(
                "window.setTerminalAppearance",
                json!({
                    "id": "ext-term-1",
                    "iconPath": "rocket",
                    "color": "terminal.ansiBlue"
                }),
            )
            .await
            .expect("setTerminalAppearance RPC");
        assert!(appear.is_object());

        // Feed OSC 633 sequence into the terminal and ensure polling drains shell integration events.
        let local_id = descs[0].terminal_id.clone();
        if let Some(term) = window.view.terminal_panel.manager.terminal_mut(&local_id) {
            term.write_output(
                "\x1b]633;A\x07\x1b]633;P;Cwd=/tmp/demo\x07\x1b]633;E;echo hi\x07\x1b]633;C\x07hi\r\n\x1b]633;D;0\x07",
            );
        }
        let _ = window.poll_terminal_ptys();
        let remaining = window
            .view
            .terminal_panel
            .manager
            .terminal_mut(&local_id)
            .expect("local term")
            .drain_shell_integration_events();
        assert!(
            remaining.is_empty(),
            "poll_terminal_ptys must drain and forward shell integration events"
        );
    });
}

#[test]
fn test_tasks_terminal_backing_events_autodetect_and_input_resolver() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Cargo.toml");
    let vscode_dir = dir.path().join(".vscode");
    std::fs::create_dir_all(&vscode_dir).expect("mkdir .vscode");
    std::fs::write(
        vscode_dir.join("tasks.json"),
        r#"{
            "version": "2.0.0",
            "inputs": [
                { "id": "targetName", "type": "promptString", "description": "Target name" }
            ],
            "tasks": [
                {
                    "label": "Echo Hello",
                    "type": "shell",
                    "command": "echo",
                    "args": ["hello-terminal-task"],
                    "presentation": { "reveal": "always", "panel": "shared", "clear": true, "echo": true }
                },
                {
                    "label": "Greet Input",
                    "type": "shell",
                    "command": "echo",
                    "args": ["hi-${input:targetName}"]
                }
            ]
        }"#,
    )
    .expect("write tasks.json");

    let app = RustCodeContext::new();
    let bridge = make_test_bridge();
    let mut window = app.create_window().with_language_bridge(Arc::clone(&bridge));
    let launcher = HeadlessTaskTerminalLauncher::new();
    let launcher_state = Arc::clone(&launcher.state);
    window.task_runner.set_terminal_launcher(Box::new(launcher));
    window.open_workspace(dir.path());

    // Auto-detected cargo tasks are included alongside tasks.json entries.
    let all = window.task_runner.list_all_tasks();
    assert!(all.iter().any(|t| t.label == "Echo Hello"));
    assert!(all.iter().any(|t| t.label.contains("cargo")));

    // Start terminal-backed task, inject output through its headless PTY backend, and verify
    // it streams into `TerminalPanelView` and forwards interactive stdin bytes back.
    window.run_picked_task("Echo Hello");
    let backend = launcher_state
        .lock()
        .sessions
        .values()
        .next()
        .cloned()
        .expect("headless task PTY session");
    backend.push_output(b"hello-from-headless-pty\r\n");
    window.poll_tasks();
    assert_eq!(window.view.layout.active_panel_tab, "terminal");
    assert!(window.view.layout.panel_visible);
    let term_count = window.view.terminal_panel.manager.terminals().len();
    assert!(term_count >= 1);
    let any_task_output = window
        .view
        .terminal_panel
        .manager
        .terminals()
        .iter()
        .any(|t| {
            let text = t.lines.join("\n");
            let grid_text = t.grid().all_lines().join("\n");
            text.contains("hello-from-headless-pty")
                || grid_text.contains("hello-from-headless-pty")
                || grid_text.contains("Echo Hello")
        });
    assert!(
        any_task_output,
        "task output or banner should be mirrored into TerminalPanelView"
    );

    // Send interactive input through the active terminal and verify it reaches the task PTY.
    if let Some(active_id) = window
        .view
        .terminal_panel
        .manager
        .active_terminal()
        .map(|t| t.id.clone())
    {
        let _ = window
            .view
            .terminal_panel
            .send_text_to_terminal(&active_id, "yes", true);
        window.poll_tasks();
        let written = String::from_utf8_lossy(&backend.written_input()).into_owned();
        assert!(
            written.contains("yes"),
            "interactive terminal input must reach TaskRunner::send_input (got {written:?})"
        );
    }
    backend.simulate_exit(0);
    window.poll_tasks();

    // Interactive `${input:targetName}` triggers `PromptOverlay` via `CallbackTaskInputResolver`.
    window.run_picked_task("Greet Input");
    assert!(
        window.view.prompt_overlay.is_open(),
        "unresolved promptString input must open local PromptOverlay"
    );
}

#[test]
fn test_output_panel_actions_and_testing_extended_actions_coverage_peek() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src_file = dir.path().join("lib.rs");
    std::fs::write(&src_file, "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n")
        .expect("write lib.rs");
    let src_uri = rustcode_platform::path_to_file_uri(&src_file);

    let app = RustCodeContext::new();
    let bridge = make_test_bridge();
    let mut window = app.create_window().with_language_bridge(Arc::clone(&bridge));
    window.open_workspace(dir.path());

    // OutputAction wiring: CopyText, OpenFileLink, ToggleWordWrap, SetLogLevel.
    window
        .view
        .output_panel
        .ensure_channel("ch.demo", "Demo Output");
    window.view.output_panel.select_channel("ch.demo");
    window.handle_output_action(OutputAction::CopyText("copied log line".to_string()));
    assert_eq!(
        window.clipboard_backend.read_text().expect("clipboard"),
        "copied log line"
    );
    window.handle_output_action(OutputAction::ToggleWordWrap(true));
    assert!(window.view.output_panel.word_wrap);
    window.handle_output_action(OutputAction::SetLogLevel(OutputLogLevel::Warning));
    assert_eq!(window.view.output_panel.log_level, OutputLogLevel::Warning);
    window.handle_output_action(OutputAction::OpenFileLink {
        path: "lib.rs".to_string(),
        line: Some(2),
        column: Some(5),
        raw: "lib.rs:2:5".to_string(),
    });
    let cursor = window
        .view
        .editor_area
        .active_editor()
        .expect("editor")
        .cursor_state
        .primary()
        .active;
    assert_eq!((cursor.line, cursor.column), (1, 4));

    // Seed an extension test controller, test item covering line 0..2, coverage, and active run.
    let _ = bridge
        .test_manager
        .handle_rpc_call("tests.createController", &json!({ "id": "ctrl-1", "label": "Rust" }));
    let _ = bridge.test_manager.handle_rpc_call(
        "tests.updateItems",
        &json!({
            "controllerId": "ctrl-1",
            "items": [{
                "id": "t_add",
                "label": "test_add",
                "uri": src_uri,
                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 2, "character": 1 } }
            }]
        }),
    );
    let _ = bridge.test_manager.handle_rpc_call(
        "tests.createTestRun",
        &json!({ "controllerId": "ctrl-1", "runId": "run-1", "name": "CI" }),
    );
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.addCoverage",
            &json!({
                "runId": "run-1",
                "coverage": {
                    "uri": src_uri,
                    "statementCoverage": { "covered": 1, "total": 2 }
                }
            }),
        )
        .expect("addCoverage");
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.setDetailedCoverage",
            &json!({
                "runId": "run-1",
                "uri": src_uri,
                "details": [
                    { "executed": 1, "location": { "line": 0, "character": 0 } },
                    { "executed": 0, "location": { "line": 1, "character": 4 } }
                ]
            }),
        )
        .expect("setDetailedCoverage");
    window.sync_test_manager();

    // Panel tabs include `test_results` and render cleanly.
    assert!(window
        .view
        .panel_tabs()
        .iter()
        .any(|(id, _)| id == "test_results"));
    window.handle_builtin_command_effects("testing.showMostRecentOutput");
    assert_eq!(window.view.layout.active_panel_tab, "test_results");

    // Cursor commands (`testing.runAtCursor` / `testing.debugAtCursor`) dispatch extended requests.
    window.handle_builtin_command_effects("testing.runAtCursor");
    window.handle_builtin_command_effects("testing.debugAtCursor");
    window.handle_testing_extended_action(TestingExtendedAction::RunWithCoverage {
        controller_id: Some("ctrl-1".to_string()),
        item_id: Some("t_add".to_string()),
    });
    window.handle_testing_extended_action(TestingExtendedAction::CancelRun {
        controller_id: "ctrl-1".to_string(),
        run_id: "run-1".to_string(),
    });
    let dispatched = window.take_dispatched_test_runs();
    assert_eq!(dispatched.len(), 3);
    assert_eq!(dispatched[0].options.profile_kind, 1);
    assert_eq!(dispatched[0].options.include, vec!["t_add".to_string()]);
    assert_eq!(dispatched[1].options.profile_kind, 2);
    assert_eq!(dispatched[2].options.profile_kind, 3);
    assert_eq!(
        window.take_dispatched_test_cancels(),
        vec![("ctrl-1".to_string(), "run-1".to_string())]
    );

    // Stack frame navigation jumps to exact line/column.
    window.handle_testing_extended_action(TestingExtendedAction::OpenStackFrame(TestStackFrame {
        label: "add".to_string(),
        uri: Some(src_uri.clone()),
        path: None,
        line: Some(3),
        column: Some(1),
    }));
    let after_frame = window
        .view
        .editor_area
        .active_editor()
        .expect("editor")
        .cursor_state
        .primary()
        .active;
    assert_eq!(after_frame.line, 2);

    // Render with Test Results panel & editor gutter coverage markers.
    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("TEST RESULTS"));
    let markers = window.view.testing_view.gutter_coverage_for_uri(&src_uri);
    assert_eq!(markers.len(), 2);
}

#[test]
fn test_notebook_wiring_and_ext_host_rpc_forwarding() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let dir = tempfile::tempdir().expect("tempdir");
        let nb_path = dir.path().join("wiring.ipynb");
        let nb_uri = rustcode_platform::path_to_file_uri(&nb_path);
        let nb_raw = r#"{
            "cells": [
                { "id": "c1", "cell_type": "code", "execution_count": null, "metadata": {}, "outputs": [], "source": ["x = 1\n"] }
            ],
            "metadata": { "language_info": { "name": "python" } },
            "nbformat": 4,
            "nbformat_minor": 5
        }"#;
        std::fs::write(&nb_path, nb_raw).expect("write ipynb");

        let app = RustCodeContext::new();
        let bridge = make_test_bridge();

        // Verify new notebook, webview, and testing RPCs forward through `bridge.rs`.
        bridge
            .handle_rpc_message_result(
                "notebooks.registerRenderer",
                json!({ "id": "custom-png", "displayName": "Custom PNG", "mimeTypes": ["image/png"], "entrypoint": "index.js" }),
            )
            .await
            .expect("registerRenderer");
        bridge
            .handle_rpc_message_result(
                "notebooks.setPreferredRenderer",
                json!({ "mime": "image/png", "rendererId": "custom-png" }),
            )
            .await
            .expect("setPreferredRenderer");
        bridge
            .handle_rpc_message_result(
                "notebooks.createController",
                json!({ "id": "nb-ctrl-1", "notebookType": "jupyter-notebook", "label": "Ext Py" }),
            )
            .await
            .expect("createController");
        bridge
            .handle_rpc_message_result(
                "notebooks.selectKernel",
                json!({ "notebookUri": nb_uri, "controllerId": "nb-ctrl-1" }),
            )
            .await
            .expect("selectKernel");
        bridge
            .handle_rpc_message_result(
                "notebooks.setCellAttachments",
                json!({ "notebookUri": nb_uri, "cellId": "c1", "attachments": { "a.png": { "image/png": "iVBORw==" } } }),
            )
            .await
            .expect("setCellAttachments");
        let got_att = bridge
            .handle_rpc_message_result(
                "notebooks.getCellAttachments",
                json!({ "notebookUri": nb_uri, "cellId": "c1" }),
            )
            .await
            .expect("getCellAttachments");
        assert!(got_att.to_string().contains("a.png"));
        bridge
            .handle_rpc_message_result(
                "notebooks.unregisterRenderer",
                json!({ "id": "custom-png" }),
            )
            .await
            .expect("unregisterRenderer");

        bridge
            .handle_rpc_message_result(
                "window.registerWebviewPanelSerializer",
                json!({ "viewType": "demo.panel" }),
            )
            .await
            .expect("registerWebviewPanelSerializer");
        assert!(bridge.webview_manager.has_panel_serializer("demo.panel"));
        bridge
            .handle_rpc_message_result(
                "window.createWebviewPanel",
                json!({ "id": "wv-1", "viewType": "demo.panel", "title": "Demo" }),
            )
            .await
            .expect("createWebviewPanel");
        bridge
            .handle_rpc_message_result(
                "window.setWebviewState",
                json!({ "id": "wv-1", "state": { "count": 7 } }),
            )
            .await
            .expect("setWebviewState");
        let st = bridge
            .handle_rpc_message_result("window.getWebviewState", json!({ "id": "wv-1" }))
            .await
            .expect("getWebviewState");
        assert_eq!(st["count"], json!(7));
        bridge
            .handle_rpc_message_result("window.markWebviewReady", json!({ "id": "wv-1" }))
            .await
            .expect("markWebviewReady");
        assert!(bridge.webview_manager.is_panel_ready("wv-1"));
        bridge
            .handle_rpc_message_result(
                "window.unregisterWebviewPanelSerializer",
                json!({ "viewType": "demo.panel" }),
            )
            .await
            .expect("unregisterWebviewPanelSerializer");
        assert!(!bridge.webview_manager.has_panel_serializer("demo.panel"));

        let mut window = app.create_window().with_language_bridge(Arc::clone(&bridge));
        window.open_file(&nb_uri, "wiring.ipynb", nb_raw, false);
        assert!(!window.build_kernel_picker_items().is_empty());

        // Polling drains LSP DidOpenNotebook and saving marks baseline + emits DidSaveNotebook.
        window.poll_notebooks();
        let open_events = window.take_dispatched_notebook_lsp_events();
        assert!(!open_events.is_empty());

        if let Some(nb) = window.view.editor_area.notebooks.get_mut(&nb_uri) {
            nb.debug_cell(0);
        }
        window.poll_notebooks();
        assert!(window.pending_debug_start);
        assert_eq!(window.take_pending_notebook_debug_cells().len(), 1);

        assert!(window.save_active_file());
        let save_events = window.take_dispatched_notebook_lsp_events();
        assert!(save_events.iter().any(|e| matches!(
            e,
            rustcode_workbench::notebook::NotebookCellLspEvent::DidSaveNotebook { .. }
        )));
    });
}

#[test]
fn test_webview_occlusion_persistence_simple_browser_and_pdf_preview() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_file = dir.path().join("webview-state.json");
    let pdf_path = dir.path().join("guide.pdf");
    let minimal_pdf = b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >> endobj\n%%EOF\n";
    std::fs::write(&pdf_path, minimal_pdf).expect("write minimal pdf");

    assert!(is_pdf_path("guide.pdf"));
    // Confirm `PdfPreviewView` defensively escapes `</` inside inline JSON script data.
    let pdf_escaped = rustcode_workbench::webview::PdfPreviewView::from_bytes(
        "pdf-escape",
        "file:///docs/a</script>b.pdf",
        None,
        minimal_pdf.to_vec(),
        None,
    );
    assert!(
        !pdf_escaped.webview.html.contains("a</script>b.pdf"),
        "PdfPreviewView inline script JSON must escape `</` sequences"
    );
    assert!(is_simple_browser_uri("simple-browser://https://example.com"));

    let app = RustCodeContext::new();
    let bridge = make_test_bridge();
    let mut window = app.create_window().with_language_bridge(Arc::clone(&bridge));
    window.set_webview_state_path(Some(state_file.clone()));

    // Create a persisted extension webview panel and verify theme + occlusion coordination.
    bridge.webview_manager.create_panel(
        "panel-occ",
        "demo.view",
        "Preview Panel",
        Default::default(),
    );
    let _ = bridge
        .webview_manager
        .set_persisted_state("panel-occ", json!({ "tab": "overview" }));
    window.sync_webviews();
    let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);
    window.sync_webview_presentation(bounds, true, true);
    assert!(window
        .webview_occlusion
        .decision_for("editor:webview://panel-occ")
        .is_native_visible());

    // Open Command Palette -> webview becomes occluded.
    window.open_command_palette();
    window.sync_webview_presentation(bounds, true, false);
    assert!(window
        .webview_occlusion
        .decision_for("editor:webview://panel-occ")
        .is_occluded());

    // Dismiss Command Palette -> webview restores cleanly.
    window.view.close_command_palette();
    window.sync_webview_presentation(bounds, true, false);
    assert!(window
        .webview_occlusion
        .decision_for("editor:webview://panel-occ")
        .is_native_visible());

    // Persist webview panel state and restore into a fresh bridge/window.
    let saved = window.save_webview_states().expect("save webview states");
    assert_eq!(saved, 1);
    let bridge2 = make_test_bridge();
    let mut window2 = app.create_window().with_language_bridge(Arc::clone(&bridge2));
    window2.set_webview_state_path(Some(state_file));
    let restored = window2
        .restore_webview_states()
        .expect("restore webview states");
    assert_eq!(restored, 1);
    assert_eq!(window2.pending_deserialized_webview_count(), 1);
    bridge2.webview_manager.register_panel_serializer("demo.view");
    window2.sync_webviews();
    assert_eq!(window2.pending_deserialized_webview_count(), 0);

    // Simple Browser routing via `simpleBrowser.show` command with URL argument + `OpenExternal`.
    let _ = window
        .commands
        .execute("simpleBrowser.show", Some(json!("https://example.com")));
    window.drain_pending_command_effects();
    let sb_uri = "simple-browser://https://example.com";
    assert!(window.view.simple_browsers.contains_key(sb_uri));
    if let Some(sb) = window.view.simple_browsers.get_mut(sb_uri) {
        sb.last_action = Some(SimpleBrowserAction::OpenExternal(
            "https://example.com/docs".to_string(),
        ));
    }
    assert!(window.poll_builtin_webview_tabs());

    // PDF Preview routing via `open_path`.
    assert!(window.open_path(&pdf_path, false));
    let pdf_uri = rustcode_platform::path_to_file_uri(&pdf_path);
    assert!(window.view.pdf_previews.contains_key(&pdf_uri));
    let mut surface = MockRenderSurface::new(1200.0, 800.0);
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("guide.pdf"));
    window.apply_theme_to_all_webviews();
    window.sync_webview_presentation(bounds, true, false);
    assert!(window
        .webview_occlusion
        .decision_for(&format!("pdf-preview:{pdf_uri}"))
        .is_native_visible());
}

#[test]
fn test_ext_terminal_effective_env_strict_env_and_transient_persistence() {
    use rustcode_terminal::{HeadlessPtyBackend, PtyBackend, PtySpawner};
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Mutex;

    struct RecordingSpawner {
        spawned_envs: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
    }

    impl PtySpawner for RecordingSpawner {
        fn spawn_pty(
            &self,
            _shell: Option<&str>,
            _cwd: &Path,
            env: &BTreeMap<String, String>,
            rows: u16,
            cols: u16,
        ) -> Result<Box<dyn PtyBackend>, String> {
            self.spawned_envs.lock().expect("lock").push(env.clone());
            Ok(Box::new(HeadlessPtyBackend::new(rows, cols)))
        }
    }

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let dir = tempfile::tempdir().expect("tempdir");
        let session_file = dir.path().join("terminal-sessions.json");
        let app = RustCodeContext::new();
        let bridge = make_test_bridge();

        bridge
            .env_var_manager()
            .handle_rpc_call(
                "env.updateEnvironmentVariables",
                &json!({
                    "extensionId": "pub.env-ext",
                    "mutators": [
                        { "variable": "RUSTCODE_EXT_KEEP", "type": 1, "value": "from-ext" },
                        { "variable": "RUSTCODE_EXT_UNSET", "type": 1, "value": "should-remove" }
                    ]
                }),
            )
            .expect("update env vars");
        let expected_rev = bridge.env_var_manager().revision();
        assert!(expected_rev > 0);

        let spawned_envs = Arc::new(Mutex::new(Vec::new()));
        let mut window = app
            .create_window()
            .with_pty_enabled(true)
            .with_language_bridge(Arc::clone(&bridge));
        window.set_pty_spawner(Some(Arc::new(RecordingSpawner {
            spawned_envs: Arc::clone(&spawned_envs),
        })));
        let _ = window.configure_terminal_session_store(session_file.clone(), false);
        let initial_non_transient = window
            .view
            .terminal_panel
            .manager
            .terminals()
            .iter()
            .filter(|t| !t.is_transient)
            .count();

        // 1. Non-strict terminal with per-terminal override AND `null` unset of an extension var.
        bridge
            .handle_rpc_message_result(
                "window.createTerminal",
                json!({
                    "id": "ext-env-custom",
                    "name": "Custom Env Term",
                    "env": {
                        "RUSTCODE_PER_TERM": "override-val",
                        "RUSTCODE_EXT_UNSET": null
                    }
                }),
            )
            .await
            .expect("create custom env terminal");
        window.sync_ext_terminals();

        // 2. Strict-env transient terminal (must exclude host + extension env and skip persistence).
        bridge
            .handle_rpc_message_result(
                "window.createTerminal",
                json!({
                    "id": "ext-env-strict-transient",
                    "name": "Strict Transient Term",
                    "strictEnv": true,
                    "isTransient": true,
                    "env": {
                        "RUSTCODE_STRICT_ONLY": "isolated"
                    }
                }),
            )
            .await
            .expect("create strict transient terminal");
        window.sync_ext_terminals();

        let recorded = spawned_envs.lock().expect("lock").clone();
        assert_eq!(recorded.len(), 2, "both custom-env terminals must spawn via PTY spawner");

        // Verify spawned env for non-strict terminal honors ext env, override, and `null` unset.
        assert_eq!(
            recorded[0].get("RUSTCODE_EXT_KEEP").map(String::as_str),
            Some("from-ext")
        );
        assert_eq!(
            recorded[0].get("RUSTCODE_PER_TERM").map(String::as_str),
            Some("override-val")
        );
        assert!(
            !recorded[0].contains_key("RUSTCODE_EXT_UNSET"),
            "null override must unset extension env var without EnvMutatingPtySpawner resurrecting it"
        );

        // Verify spawned env for strictEnv terminal contains ONLY explicit TerminalOptions.env.
        assert_eq!(recorded[1].len(), 1);
        assert_eq!(
            recorded[1].get("RUSTCODE_STRICT_ONLY").map(String::as_str),
            Some("isolated")
        );
        assert!(!recorded[1].contains_key("RUSTCODE_EXT_KEEP"));

        // Verify TerminalInstance fields (`env_vars`, `env_revision_at_spawn`, `is_transient`).
        let terms = window.view.terminal_panel.manager.terminals();
        let custom_inst = terms
            .iter()
            .find(|t| t.title == "Custom Env Term")
            .expect("custom terminal instance");
        assert_eq!(custom_inst.env_revision_at_spawn, expected_rev);
        assert!(!custom_inst.is_transient);
        assert_eq!(
            custom_inst.env_vars.get("RUSTCODE_PER_TERM").map(String::as_str),
            Some("override-val")
        );
        assert!(!custom_inst.env_vars.contains_key("RUSTCODE_EXT_UNSET"));

        let strict_inst = terms
            .iter()
            .find(|t| t.title == "Strict Transient Term")
            .expect("strict transient terminal instance");
        assert_eq!(strict_inst.env_revision_at_spawn, expected_rev);
        assert!(strict_inst.is_transient);
        assert_eq!(strict_inst.env_vars.len(), 1);
        assert_eq!(
            strict_inst.env_vars.get("RUSTCODE_STRICT_ONLY").map(String::as_str),
            Some("isolated")
        );

        // Verify `ExtHostTerminalManager` also recorded the synced env revision.
        assert_eq!(
            bridge
                .terminal_manager
                .get_terminal("ext-env-custom")
                .expect("ext custom state")
                .env_collection_revision,
            expected_rev
        );
        assert_eq!(
            bridge
                .terminal_manager
                .get_terminal("ext-env-strict-transient")
                .expect("ext strict state")
                .env_collection_revision,
            expected_rev
        );

        // Verify transient terminal is excluded from persisted terminal sessions.
        let saved_count = window.save_terminal_sessions_for_exit().expect("save sessions");
        assert_eq!(
            saved_count,
            initial_non_transient + 1,
            "transient terminal must be excluded from persisted sessions"
        );
        let saved_json = std::fs::read_to_string(&session_file).expect("read sessions file");
        assert!(saved_json.contains("Custom Env Term"));
        assert!(!saved_json.contains("Strict Transient Term"));
    });
}

#[test]
fn test_task_presentation_reveal_silent_opens_terminal_on_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let vscode_dir = dir.path().join(".vscode");
    std::fs::create_dir_all(&vscode_dir).expect("mkdir .vscode");
    std::fs::write(
        vscode_dir.join("tasks.json"),
        r#"{
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "Silent Fail Task",
                    "type": "shell",
                    "command": "false",
                    "presentation": { "reveal": "silent", "panel": "shared", "echo": false }
                }
            ]
        }"#,
    )
    .expect("write tasks.json");

    let app = RustCodeContext::new();
    let mut window = app.create_window();
    let launcher = HeadlessTaskTerminalLauncher::new();
    let launcher_state = Arc::clone(&launcher.state);
    window.task_runner.set_terminal_launcher(Box::new(launcher));
    window.open_workspace(dir.path());
    window.view.layout.mutate(|l| l.panel_visible = false);

    window.run_picked_task("Silent Fail Task");
    window.poll_tasks();
    assert!(
        !window.view.layout.panel_visible,
        "reveal: silent must keep panel hidden while task is running cleanly"
    );

    let backend = launcher_state
        .lock()
        .sessions
        .values()
        .next()
        .cloned()
        .expect("silent task PTY session");
    backend.simulate_exit(1);
    window.poll_tasks();

    assert!(
        window.view.layout.panel_visible,
        "reveal: silent must reveal terminal panel when task exits with non-zero code"
    );
    assert_eq!(window.view.layout.active_panel_tab, "terminal");
}
