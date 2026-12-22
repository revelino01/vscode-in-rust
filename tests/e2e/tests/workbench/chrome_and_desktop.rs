//! Workbench chrome, desktop render/storage/PTY/Webview, Explorer CRUD,
//! Notifications/Prompts, Testing Sidebar, Contributed TreeViews, DnD, and IPC E2E tests.

use rustcode_app::cli::{parse_cli_args, parse_goto_spec, CliAction, CliError, CliOptions, StartupMode};
use rustcode_app::multi_window::{
    OpenRequest, SingleInstanceBind, SingleInstanceIpc, WindowManager, WindowRouteDecision,
};
use rustcode_app::runtime::{bootstrap_app, restore_workbench_state, save_workbench_state};
use rustcode_app::RustCodeContext;
use rustcode_base::context_key::{ContextKeyExpr, ContextKeyService};
use rustcode_editor::{load_textmate_contribution, GrammarContribution, Position, WordWrapMode};
use rustcode_e2e::{
    create_bridge_with_root, create_test_window, dispatch, exec_cmd, key_down, mouse_down,
    mouse_move, mouse_up, render_window_scene, repo_root, run_node_script, setup_treeview_ext,
    E2eWindow, TempWorkspace,
};
use rustcode_ext_host::manifest::{
    CustomEditorContribution, CustomEditorSelector, MenuContribution,
};
use rustcode_ext_host::provider::ExtStatusBarItem;
use rustcode_ext_host::webview::WebviewOptions;
use rustcode_ext_host::{ExtensionLoader, LanguageFeatureBridge, ProviderRegistry, RpcBridge};
use rustcode_platform::accessibility::AccessibleRole;
use rustcode_platform::fs::{file_uri_to_path, path_to_file_uri, paths_equivalent};
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::os_ux::{
    ClipboardBackend, FileDialogBackend, FileDialogOptions, InMemoryClipboardBackend,
    MockFileDialogBackend,
};
use rustcode_platform::render::{
    AtlasInsertResult, ClipStack, Edges, FontMetrics, GlyphAtlasAllocator, GlyphCacheKey,
    GlyphRun, InputEvent, KeyCode, KeyEvent, MockRenderSurface, MouseButton, Point, Quad,
    QuadInstance, Rect, RenderSurface, Rgba, Scene, SceneBatchBuilder, Shadow, ShadowInstance,
    Size,
};
use rustcode_platform::storage::{InMemoryStorageBackend, StorageBackend};
use rustcode_protocols::codec::{
    decode_framed_message, encode_framed_message, parse_content_length_header,
    read_framed_message, write_framed_message, CodecError, MAX_FRAME_BYTES, MAX_HEADER_BYTES,
};
use rustcode_protocols::lsp::LspClientManager;
use rustcode_terminal::pty::HeadlessPtyBackend;
use rustcode_terminal::{TerminalInstance, TerminalManager, DEFAULT_MAX_SCROLLBACK};
use rustcode_workbench::layout::PanelPosition;
use rustcode_workbench::titlebar::TitleBarView;
use rustcode_workbench::webview::HeadlessWebviewBackend;
use rustcode_workbench::workbench_view::FocusedRegion;
use rustcode_workbench::workspace::Workspace;
use rustcode_workbench::WorkbenchWindow;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, BufReader, ReadBuf};

#[cfg(feature = "desktop")]
use rustcode_app::desktop::{
    safe_logical_bounds, translate_winit_ime, translate_winit_key_event,
    translate_winit_mouse_wheel,
};
#[cfg(feature = "desktop")]
use rustcode_app::runtime::{memento_get, memento_update};
#[cfg(feature = "desktop")]
use rustcode_platform::render::{Corners, GlyphInstance, TextShaper};
#[cfg(feature = "desktop")]
use rustcode_platform::storage::{
    MementoScope, PersistedTabState, PersistedWorkspaceState, SqliteStorageService,
};
#[cfg(feature = "desktop")]
use rustcode_workbench::webview::{WebviewBackend, WebviewEditorView, WryWebviewBackend};

// ============================================================================
// Notification Toast Overlay & Interactive Prompt UI
// ============================================================================

#[tokio::test]
async fn notifications_show_information_message_renders_toast_in_scene_and_a11y() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message(
            "window.showInformationMessage",
            &json!({ "message": "Workspace indexed successfully" }),
        )
        .await;

    win.trigger_sync();
    let scene = win.render();
    assert!(
        scene.contains_text("Workspace indexed successfully"),
        "got: {}",
        scene.all_text()
    );

    let tree = win.accessibility_tree();
    let found_in_a11y = tree.to_flat_list().iter().any(|n| {
        n.name.contains("Workspace indexed successfully")
            || n.value
                .as_deref()
                .is_some_and(|v| v.contains("Workspace indexed successfully"))
            || n.description
                .as_deref()
                .is_some_and(|d| d.contains("Workspace indexed successfully"))
    });
    assert!(found_in_a11y);
}

#[tokio::test]
async fn notifications_warning_error_toast_action_click_resolves_waiter() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));
    bridge.window_manager.set_await_responses(true);

    let bridge_clone = Arc::clone(&bridge);
    let rpc_task = tokio::spawn(async move {
        bridge_clone
            .handle_rpc_message(
                "window.showWarningMessage",
                &json!({ "message": "Config outdated", "items": ["Reload", "Later"] }),
            )
            .await
    });

    for _ in 0..20 {
        if !bridge.window_manager.active_notifications().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }

    win.trigger_sync();
    let scene = win.render();
    assert!(scene.contains_text("Config outdated") && scene.contains_text("Reload"));

    assert!(win.click_a11y_node("Reload") || win.click_scene_text("Reload"));

    let resolved = tokio::time::timeout(Duration::from_secs(2), rpc_task)
        .await
        .expect("notification task should resolve")
        .expect("join ok");
    assert_eq!(resolved, Some(json!("Reload")));
    assert!(!win.render().contains_text("Config outdated"));
}

#[tokio::test]
async fn notifications_dismiss_button_removes_toast_and_resolves_null() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));
    bridge.window_manager.set_await_responses(true);

    let bridge_clone = Arc::clone(&bridge);
    let rpc_task = tokio::spawn(async move {
        bridge_clone
            .handle_rpc_message(
                "window.showErrorMessage",
                &json!({ "message": "Connection lost", "items": ["Retry"] }),
            )
            .await
    });

    for _ in 0..20 {
        if !bridge.window_manager.active_notifications().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }

    win.trigger_sync();
    assert!(win.render().contains_text("Connection lost"));

    assert!(
        win.click_a11y_node("Dismiss")
            || win.click_a11y_node("Close Notification")
            || win.click_scene_text("✕")
    );

    let resolved = tokio::time::timeout(Duration::from_secs(2), rpc_task)
        .await
        .expect("dismiss task should resolve")
        .expect("join ok");
    assert_eq!(resolved, Some(Value::Null));
    assert!(!win.render().contains_text("Connection lost"));
}

#[tokio::test]
async fn notifications_modal_renders_dialog_and_resolves() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));
    bridge.window_manager.set_await_responses(true);

    let bridge_clone = Arc::clone(&bridge);
    let rpc_task = tokio::spawn(async move {
        bridge_clone
            .handle_rpc_message(
                "window.showWarningMessage",
                &json!({
                    "message": "Overwrite file?",
                    "options": { "modal": true, "detail": "Local edits will be lost." },
                    "items": ["Overwrite"]
                }),
            )
            .await
    });

    for _ in 0..20 {
        if !bridge.window_manager.active_notifications().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }

    win.trigger_sync();
    let scene = win.render();
    assert!(scene.contains_text("Overwrite file?") && scene.contains_text("Local edits will be lost."));
    assert!(!win.accessibility_tree().find_by_role(AccessibleRole::Dialog).is_empty());

    assert!(win.click_a11y_node("Overwrite") || win.click_scene_text("Overwrite"));

    let res = tokio::time::timeout(Duration::from_secs(2), rpc_task)
        .await
        .expect("modal task should resolve")
        .expect("join ok");
    assert_eq!(res, Some(json!("Overwrite")));
}

#[tokio::test]
async fn prompts_show_quick_pick_and_input_box_render_and_resolve() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));
    bridge.window_manager.set_await_responses(true);

    // 1. QuickPick
    let b1 = Arc::clone(&bridge);
    let qp_task = tokio::spawn(async move {
        b1.handle_rpc_message(
            "window.showQuickPick",
            &json!({
                "items": ["Debug", "Release"],
                "options": { "placeHolder": "Select build profile" }
            }),
        )
        .await
    });

    for _ in 0..20 {
        if !bridge.window_manager.list_prompts().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    win.trigger_sync();
    let qp_scene = win.render();
    assert!(qp_scene.contains_text("Debug") && qp_scene.contains_text("Release"));
    win.dispatch_key(KeyCode::ArrowDown, Modifiers::none(), None);
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    let qp_res = tokio::time::timeout(Duration::from_secs(2), qp_task)
        .await
        .expect("quickPick should resolve")
        .expect("join ok");
    assert_eq!(qp_res, Some(json!({ "label": "Release" })));

    // 2. InputBox
    let b2 = Arc::clone(&bridge);
    let ib_task = tokio::spawn(async move {
        b2.handle_rpc_message(
            "window.showInputBox",
            &json!({
                "options": { "prompt": "Enter module name", "placeHolder": "my_mod" }
            }),
        )
        .await
    });

    for _ in 0..20 {
        if bridge.window_manager.list_prompts().iter().any(|p| !p.resolved) {
            break;
        }
        tokio::task::yield_now().await;
    }
    win.trigger_sync();
    let ib_scene = win.render();
    assert!(ib_scene.contains_text("Enter module name") || ib_scene.contains_text("my_mod"));
    win.type_text("parser");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    let ib_res = tokio::time::timeout(Duration::from_secs(2), ib_task)
        .await
        .expect("inputBox should resolve")
        .expect("join ok");
    assert_eq!(ib_res, Some(json!("parser")));
}

#[tokio::test]
async fn notifications_small_window_bounds_render_finite_positive_rects() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.bounds = Rect::from_xywh(0.0, 0.0, 240.0, 180.0);
    win.surface = MockRenderSurface::new(240.0, 180.0);

    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message(
            "window.showWarningMessage",
            &json!({ "message": "Compact viewport warning", "items": ["OK", "Cancel"] }),
        )
        .await;

    win.trigger_sync();
    let scene = win.render();
    let expected_toast = "Compact viewport warning";
    assert!(
        scene.all_text().contains(expected_toast),
        "expected toast text (possibly wrapped across lines) {expected_toast:?}, got: {}",
        scene.all_text()
    );
    for quad in scene.quads() {
        assert!(
            quad.bounds.origin.x.is_finite()
                && quad.bounds.origin.y.is_finite()
                && quad.bounds.width().is_finite()
                && quad.bounds.height().is_finite()
                && quad.bounds.width() >= 0.0
                && quad.bounds.height() >= 0.0
        );
    }
    for run in scene.glyph_runs() {
        assert!(
            run.origin.x.is_finite()
                && run.origin.y.is_finite()
                && run.bounds.width().is_finite()
                && run.bounds.height().is_finite()
        );
    }
}

#[tokio::test]
async fn notifications_duplicate_does_not_double_stack() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message(
            "window.showInformationMessage",
            &json!({ "message": "UniqueToastOnce" }),
        )
        .await;

    win.trigger_sync();
    let scene1 = win.render();
    win.trigger_sync();
    let scene2 = win.render();

    let count1 = scene1
        .glyph_runs()
        .iter()
        .filter(|g| g.text.contains("UniqueToastOnce"))
        .count();
    let count2 = scene2
        .glyph_runs()
        .iter()
        .filter(|g| g.text.contains("UniqueToastOnce"))
        .count();
    assert_eq!(count1, 1);
    assert_eq!(count2, 1);
}

#[tokio::test]
async fn prompts_escape_cancels_quickpick_and_inputbox() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));
    bridge.window_manager.set_await_responses(true);

    let b1 = Arc::clone(&bridge);
    let qp_task = tokio::spawn(async move {
        b1.handle_rpc_message(
            "window.showQuickPick",
            &json!({ "items": ["Alpha", "Beta"] }),
        )
        .await
    });
    for _ in 0..20 {
        if !bridge.window_manager.list_prompts().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    win.trigger_sync();
    assert!(win.render().contains_text("Alpha"));
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    let qp_res = tokio::time::timeout(Duration::from_secs(2), qp_task)
        .await
        .expect("QuickPick cancel should resolve")
        .unwrap();
    assert_eq!(qp_res, Some(Value::Null));

    let b2 = Arc::clone(&bridge);
    let ib_task = tokio::spawn(async move {
        b2.handle_rpc_message(
            "window.showInputBox",
            &json!({ "options": { "prompt": "Input Cancel Test" } }),
        )
        .await
    });
    for _ in 0..20 {
        if bridge.window_manager.list_prompts().iter().any(|p| !p.resolved) {
            break;
        }
        tokio::task::yield_now().await;
    }
    win.trigger_sync();
    assert!(win.render().contains_text("Input Cancel Test"));
    win.type_text("partial");
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    let ib_res = tokio::time::timeout(Duration::from_secs(2), ib_task)
        .await
        .expect("InputBox cancel should resolve")
        .unwrap();
    assert_eq!(ib_res, Some(Value::Null));
}

#[tokio::test]
async fn notifications_empty_and_long_utf8_safe() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message("window.showInformationMessage", &json!({ "message": "" }))
        .await;
    let long_utf8 = "🚀 café 日本語 ".repeat(40);
    bridge
        .handle_rpc_message(
            "window.showErrorMessage",
            &json!({ "message": long_utf8, "items": ["OK"] }),
        )
        .await;

    win.trigger_sync();
    let scene = win.render();
    assert!(scene.contains_text("OK") || scene.contains_text("café"));
    for quad in scene.quads() {
        assert!(quad.bounds.width().is_finite() && quad.bounds.height().is_finite());
    }
}

#[tokio::test]
async fn notifications_post_resolution_click_and_stale_dismiss_noop() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));
    bridge.window_manager.set_await_responses(true);

    let b = Arc::clone(&bridge);
    let task = tokio::spawn(async move {
        b.handle_rpc_message(
            "window.showInformationMessage",
            &json!({ "message": "OneShot", "items": ["Ack"] }),
        )
        .await
    });
    for _ in 0..20 {
        if !bridge.window_manager.active_notifications().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }

    let notif_id = bridge.window_manager.active_notifications()[0].id.clone();
    win.trigger_sync();
    let scene = win.render();
    let ack_pt = scene
        .glyph_runs()
        .into_iter()
        .find(|g| g.text.contains("Ack"))
        .map(|g| Point::new(g.bounds.min_x() + 4.0, g.bounds.min_y() + 4.0))
        .expect("Ack button must render before click");

    win.click(ack_pt);
    let res = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("OneShot should resolve")
        .unwrap();
    assert_eq!(res, Some(json!("Ack")));

    assert!(!bridge.window_manager.respond_notification(&notif_id, Some(json!("Ack"))));
    assert!(!bridge.window_manager.dismiss_notification(&notif_id));
    let _ = win.click(ack_pt);
    let _ = win.render();
}

// ============================================================================
// Testing Sidebar View (`workbench.view.testing`)
// ============================================================================

#[test]
fn testing_activity_bar_exposes_testing_and_switches_sidebar() {
    let mut win = E2eWindow::new();
    let items = &win.window.view.activity_bar.model.items;
    assert_eq!(items.get(4).map(|i| i.id.as_str()), Some("workbench.view.extensions"));
    assert!(items.iter().any(|i| i.id == "workbench.view.testing"));

    assert!(
        win.click_a11y_node("Testing")
            || win.click_scene_text("TST")
            || win.click_scene_text("TEST")
    );

    let active_sidebar = win.window.view.layout.active_sidebar_view.as_str();
    assert!(active_sidebar == "testing" || active_sidebar == "workbench.view.testing");
    assert!(win.render().contains_text("TESTING"));
}

#[tokio::test]
async fn testing_controller_and_items_render_hierarchy_in_scene_and_a11y() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message(
            "tests.createController",
            &json!({ "id": "cargo-suite", "label": "Cargo Suite" }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "cargo-suite",
                "items": [{
                    "id": "suite_math",
                    "label": "suite_math",
                    "children": [
                        { "id": "test_add", "label": "test_add", "children": [] }
                    ]
                }]
            }),
        )
        .await;

    let _ = win.app.commands.execute("workbench.view.testing", None);
    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");
    win.trigger_sync();

    let scene = win.render();
    assert!(
        scene.contains_text("Cargo Suite")
            && scene.contains_text("suite_math")
            && scene.contains_text("test_add")
    );

    let tree = win.accessibility_tree();
    assert!(!tree.find_by_role(AccessibleRole::Tree).is_empty());
    let tree_items = tree.find_by_role(AccessibleRole::TreeItem);
    assert!(
        tree_items.iter().any(|n| n.name.contains("suite_math"))
            && tree_items.iter().any(|n| n.name.contains("test_add"))
    );
}

#[tokio::test]
async fn testing_run_states_durations_and_failure_badge() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message("tests.createController", &json!({ "id": "unit", "label": "Unit Tests" }))
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "unit",
                "items": [
                    { "id": "t_pass", "label": "t_pass", "children": [] },
                    { "id": "t_fail", "label": "t_fail", "children": [] },
                    { "id": "t_skip", "label": "t_skip", "children": [] }
                ]
            }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.createTestRun",
            &json!({ "runId": "r1", "controllerId": "unit", "name": "Run 1" }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateTestState",
            &json!({ "runId": "r1", "testId": "t_pass", "state": "passed", "duration": 12 }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateTestState",
            &json!({
                "runId": "r1",
                "testId": "t_fail",
                "state": "failed",
                "duration": 45,
                "messages": [{ "message": "expected 4 got 5" }]
            }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateTestState",
            &json!({ "runId": "r1", "testId": "t_skip", "state": "skipped" }),
        )
        .await;
    bridge
        .handle_rpc_message("tests.endTestRun", &json!({ "runId": "r1" }))
        .await;

    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");
    win.trigger_sync();
    let scene = win.render();

    assert!(scene.contains_text("12ms") && scene.contains_text("45ms"));
    assert!(scene.contains_text("expected 4 got 5"));
    let testing_item = win
        .window
        .view
        .activity_bar
        .model
        .items
        .iter()
        .find(|i| i.id == "workbench.view.testing");
    assert_eq!(testing_item.and_then(|i| i.badge), Some(1));
}

#[tokio::test]
async fn testing_clicking_run_triggers_outbound_run_tests_rpc() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message("tests.createController", &json!({ "id": "cargo", "label": "Cargo" }))
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "cargo",
                "items": [{ "id": "t1", "label": "t1", "children": [] }]
            }),
        )
        .await;

    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");
    win.trigger_sync();
    let _ = win.render();

    assert!(
        win.click_a11y_node("Run All")
            || win.click_scene_text("Run All")
            || win.click_scene_text("Run")
    );

    let mut saw_pending = false;
    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            saw_pending = true;
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(saw_pending);
    let _ = rpc.handle_incoming_response(1, Some(json!({ "ran": true })), None);
}

#[tokio::test]
async fn testing_clicking_failed_test_with_uri_opens_file() {
    let ws = TempWorkspace::new();
    let test_file = ws.write_file(
        "tests/calc.rs",
        "fn setup() {}\nfn helper() {}\n#[test]\nfn fail_math() { panic!(); }\n",
    );
    let test_uri = path_to_file_uri(&test_file);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message("tests.createController", &json!({ "id": "calc-ctrl", "label": "Calc" }))
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "calc-ctrl",
                "items": [{
                    "id": "fail_math",
                    "label": "fail_math",
                    "uri": test_uri,
                    "children": []
                }]
            }),
        )
        .await;

    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");
    win.trigger_sync();
    let _ = win.render();

    assert!(win.click_a11y_node("fail_math") || win.click_scene_text("fail_math"));
    assert!(win
        .read_doc(&test_file)
        .is_some_and(|txt| txt.contains("fail_math")));
}

#[test]
fn testing_empty_view_shows_no_tests_found() {
    let mut win = E2eWindow::new();
    assert!(
        win.click_a11y_node("Testing")
            || win.click_scene_text("TST")
            || win.click_scene_text("TEST")
    );
    assert!(win.render().contains_text("No tests found"));
}

#[tokio::test]
async fn testing_disposed_controller_is_hidden() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message(
            "tests.createController",
            &json!({ "id": "ephemeral", "label": "Ephemeral Suite" }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "ephemeral",
                "items": [{ "id": "ephemeral_test", "label": "ephemeral_test", "children": [] }]
            }),
        )
        .await;

    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");
    win.trigger_sync();
    assert!(win.render().contains_text("ephemeral_test"));

    bridge
        .handle_rpc_message("tests.disposeController", &json!({ "id": "ephemeral" }))
        .await;
    win.trigger_sync();
    let after_dispose = win.render();
    assert!(!after_dispose.contains_text("Ephemeral Suite") && !after_dispose.contains_text("ephemeral_test"));
}

#[tokio::test]
async fn testing_deeply_nested_items_render_safely() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    let mut node = json!({
        "id": "deep_13",
        "label": "deep_leaf_13",
        "children": []
    });
    for d in (0..13).rev() {
        node = json!({
            "id": format!("deep_{d}"),
            "label": format!("deep_node_{d}"),
            "children": [node]
        });
    }

    bridge
        .handle_rpc_message("tests.createController", &json!({ "id": "deep-ctrl", "label": "Deep Tests" }))
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({ "controllerId": "deep-ctrl", "items": [node] }),
        )
        .await;

    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");
    win.trigger_sync();
    let scene = win.render();
    let _tree = win.accessibility_tree();
    assert!(scene.contains_text("deep_node_0"));
}

#[tokio::test]
async fn testing_clicking_item_without_uri_safe() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message("tests.createController", &json!({ "id": "no-uri", "label": "NoURI" }))
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "no-uri",
                "items": [{ "id": "virtual_case", "label": "virtual_case", "children": [] }]
            }),
        )
        .await;

    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");
    win.trigger_sync();
    let _ = win.render();

    assert!(win.click_a11y_node("virtual_case") || win.click_scene_text("virtual_case"));
    assert!(win
        .window
        .view
        .editor_area
        .model
        .current_group_ref()
        .tabs
        .is_empty());
}

#[tokio::test]
async fn testing_windows_and_posix_uri_decoding() {
    let win_decoded = file_uri_to_path("file:///C:/Users/dev/my%20spec.rs");
    let win_str = win_decoded.to_string_lossy().replace('\\', "/");
    assert!(win_str.ends_with("C:/Users/dev/my spec.rs"));
    let posix_decoded = file_uri_to_path("file:///home/dev/my%20spec.rs");
    assert_eq!(
        posix_decoded.to_string_lossy().replace('\\', "/"),
        "/home/dev/my spec.rs"
    );

    let ws = TempWorkspace::new();
    let spec = ws.write_file("tests/uri case.rs", "#[test]\nfn uri_case() {}\n");
    let uri = path_to_file_uri(&spec);
    assert!(paths_equivalent(&file_uri_to_path(&uri), &spec));

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message("tests.createController", &json!({ "id": "u", "label": "U" }))
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "u",
                "items": [{ "id": "uri_case", "label": "uri_case", "uri": uri, "children": [] }]
            }),
        )
        .await;

    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");
    win.trigger_sync();
    let _ = win.render();
    assert!(win.click_a11y_node("uri_case") || win.click_scene_text("uri_case"));
    assert!(win.read_doc(&spec).is_some());
}

// ============================================================================
// Interactive File Explorer CRUD
// ============================================================================

#[test]
fn explorer_new_file_creates_on_disk_and_updates_explorer_editor() {
    let ws = TempWorkspace::new();
    ws.write_file("existing.rs", "fn old() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    let _ = win.render();

    assert!(
        win.click_a11y_node("New File")
            || win.click_scene_text("+F")
            || win.click_scene_text("New File")
    );

    win.type_text("created.rs");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert!(ws.exists("created.rs"));
    assert!(win
        .window
        .view
        .explorer
        .flattened_rows()
        .iter()
        .any(|r| r.name == "created.rs"));
    assert!(win.read_doc("created.rs").is_some());
}

#[test]
fn explorer_new_folder_creates_real_dir_on_disk() {
    let ws = TempWorkspace::new();
    ws.write_file("README.md", "# Demo\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    let _ = win.render();

    assert!(
        win.click_a11y_node("New Folder")
            || win.click_scene_text("+D")
            || win.click_scene_text("New Folder")
    );

    win.type_text("models");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert!(ws.path().join("models").is_dir());
    assert!(win
        .window
        .view
        .explorer
        .flattened_rows()
        .iter()
        .any(|r| r.name == "models" && r.is_dir));
}

#[test]
fn explorer_f2_rename_updates_disk_and_open_editor_tab() {
    let ws = TempWorkspace::new();
    let old_path = ws.write_file("before.rs", "pub fn stay() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("before.rs");
    win.window.view.focused_region = FocusedRegion::Sidebar;
    win.window.view.explorer.model.selected_path = Some(old_path);
    let _ = win.render();

    // Rename selects only the stem, as in VS Code, so the extension is kept.
    win.dispatch_key(KeyCode::F2, Modifiers::none(), None);
    win.type_text("after");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert!(!ws.exists("before.rs") && ws.exists("after.rs"));
    assert!(win.read_doc("after.rs").is_some());
    assert!(win
        .window
        .view
        .editor_area
        .model
        .current_group_ref()
        .tabs
        .iter()
        .any(|t| t.title == "after.rs"));
}

#[test]
fn explorer_delete_with_confirmation_removes_file_and_closes_tab() {
    let ws = TempWorkspace::new();
    let target = ws.write_file("doomed.rs", "fn bye() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("doomed.rs");
    win.window.view.focused_region = FocusedRegion::Sidebar;
    win.window.view.explorer.model.selected_path = Some(target);
    let _ = win.render();

    win.dispatch_key(KeyCode::Delete, Modifiers::none(), None);
    assert!(ws.exists("doomed.rs"));
    let confirm_scene = win.render();
    assert!(confirm_scene.contains_text("Delete") || confirm_scene.contains_text("Confirm"));

    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert!(!ws.exists("doomed.rs"));
    assert!(win.read_doc("doomed.rs").is_none());
}

#[test]
fn explorer_keyboard_navigation_opens_selected_file() {
    let ws = TempWorkspace::new();
    ws.write_file("alpha.rs", "// alpha\n");
    ws.write_file("beta.rs", "// beta\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    win.window.view.explorer.model.selected_path = Some(ws.path().to_path_buf());
    let _ = win.render();

    win.dispatch_key(KeyCode::ArrowDown, Modifiers::none(), None);
    win.dispatch_key(KeyCode::ArrowDown, Modifiers::none(), None);
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert_eq!(win.active_editor_text().as_deref(), Some("// beta\n"));
}

#[test]
fn explorer_rejects_empty_and_whitespace_names() {
    let ws = TempWorkspace::new();
    ws.write_file("seed.rs", "fn seed() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    let _ = win.render();

    for bad_input in ["", "   "] {
        assert!(
            win.click_a11y_node("New File")
                || win.click_scene_text("+F")
                || win.click_scene_text("New File")
        );
        if !bad_input.is_empty() {
            win.type_text(bad_input);
        }
        win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
        win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    }

    let entries: Vec<_> = std::fs::read_dir(ws.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["seed.rs".to_string()]);
}

#[test]
fn explorer_rejects_path_separators_and_nul() {
    let ws = TempWorkspace::new();
    ws.write_file("anchor.rs", "fn anchor() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    let _ = win.render();

    for bad_name in ["sub/evil.rs", "sub\\evil.rs", "bad\0name.rs"] {
        assert!(
            win.click_a11y_node("New File")
                || win.click_scene_text("+F")
                || win.click_scene_text("New File")
        );
        win.type_text(bad_name);
        win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
        win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    }

    assert!(!ws.exists("sub"));
    assert!(!ws.exists("sub/evil.rs"));
    assert!(!ws.exists("bad"));
    let entries: Vec<_> = std::fs::read_dir(ws.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["anchor.rs".to_string()]);
}

#[test]
fn explorer_rejects_dot_dotdot_and_windows_invalid_chars() {
    let ws = TempWorkspace::new();
    let keep = ws.write_file("valid.rs", "fn valid() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    win.window.view.explorer.model.selected_path = Some(keep);
    let _ = win.render();

    for bad_name in [
        ".",
        "..",
        "bad<name>.rs",
        "a:b.rs",
        "a\"b.rs",
        "a|b?.rs",
        "a*b.rs",
    ] {
        assert!(win.dispatch_key(KeyCode::F2, Modifiers::none(), None).is_consumed());
        // Rename selects only the stem; select the whole name so `bad_name` replaces it.
        win.dispatch_ctrl_char('a');
        win.type_text(bad_name);
        win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
        win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
        assert!(ws.exists("valid.rs"));
    }
}

#[test]
fn explorer_prevents_clobbering_existing_file_on_create_and_rename() {
    let ws = TempWorkspace::new();
    ws.write_file("existing.rs", "// preserve me\n");
    let other = ws.write_file("other.rs", "// other\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    let _ = win.render();

    assert!(
        win.click_a11y_node("New File")
            || win.click_scene_text("+F")
            || win.click_scene_text("New File")
    );
    win.type_text("existing.rs");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    assert_eq!(ws.read_file("existing.rs"), "// preserve me\n");

    win.window.view.explorer.model.selected_path = Some(other);
    win.dispatch_key(KeyCode::F2, Modifiers::none(), None);
    win.type_text("existing");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);

    assert_eq!(ws.read_file("existing.rs"), "// preserve me\n");
    assert!(ws.exists("other.rs"));
}

#[test]
fn explorer_escape_cancels_new_rename_and_delete() {
    let ws = TempWorkspace::new();
    let keep = ws.write_file("keep.rs", "// intact\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    let _ = win.render();

    assert!(
        win.click_a11y_node("New File")
            || win.click_scene_text("+F")
            || win.click_scene_text("New File")
    );
    win.type_text("ghost.rs");
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    assert!(!ws.exists("ghost.rs"));

    win.window.view.explorer.model.selected_path = Some(keep.clone());
    win.dispatch_key(KeyCode::F2, Modifiers::none(), None);
    win.type_text("changed.rs");
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    assert!(ws.exists("keep.rs") && !ws.exists("changed.rs"));

    win.window.view.explorer.model.selected_path = Some(keep);
    win.dispatch_key(KeyCode::Delete, Modifiers::none(), None);
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    assert!(ws.exists("keep.rs"));
}

#[test]
fn explorer_directory_delete_requires_confirmation() {
    let ws = TempWorkspace::new();
    ws.write_file("pkg/mod.rs", "pub fn x() {}\n");
    let pkg_dir = ws.path().join("pkg");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    win.window.view.explorer.model.selected_path = Some(pkg_dir.clone());
    let _ = win.render();

    win.dispatch_key(KeyCode::Delete, Modifiers::none(), None);
    assert!(pkg_dir.is_dir());
    let scene = win.render();
    assert!(scene.contains_text("Delete") || scene.contains_text("Confirm"));

    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert!(!pkg_dir.exists());
}

// ============================================================================
// Contributed TreeViews
// ============================================================================

#[tokio::test]
async fn treeview_loads_ext_and_renders_section_when_true() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);
    win.trigger_sync();
    assert!(win.render().contains_text("PROJECT OUTLINE"));
}

#[tokio::test]
async fn treeview_lazy_root_and_child_expansion_invokes_get_children() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);
    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    win.trigger_sync();
    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = rpc.handle_incoming_response(
        1,
        Some(json!([{ "id": "root_pkg", "label": "root_pkg", "collapsibleState": 1 }])),
        None,
    );
    tokio::task::yield_now().await;
    win.trigger_sync();

    assert!(win.render().contains_text("root_pkg"));
    assert!(win.click_a11y_node("root_pkg") || win.click_scene_text("root_pkg"));

    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = rpc.handle_incoming_response(
        2,
        Some(json!([{ "id": "child_mod", "label": "child_mod.rs", "collapsibleState": 0 }])),
        None,
    );
    tokio::task::yield_now().await;
    win.trigger_sync();

    assert!(win.render().contains_text("child_mod.rs"));
}

#[tokio::test]
async fn treeview_clicking_item_with_command_executes_command() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let ran = Arc::new(AtomicBool::new(false));
    let ran_flag = Arc::clone(&ran);
    let _disp = win.app.commands.register("projectOutline.refresh", move |_| {
        ran_flag.store(true, Ordering::SeqCst);
        Ok(json!({ "ok": true }))
    });

    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_command_registry(win.app.commands.clone())
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);
    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    win.trigger_sync();
    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = rpc.handle_incoming_response(
        1,
        Some(json!([{
            "id": "cmd_item",
            "label": "Run Outline Refresh",
            "collapsibleState": 0,
            "command": { "title": "Refresh", "command": "projectOutline.refresh" }
        }])),
        None,
    );
    tokio::task::yield_now().await;
    win.trigger_sync();
    let _ = win.render();

    assert!(
        win.click_a11y_node("Run Outline Refresh")
            || win.click_scene_text("Run Outline Refresh")
    );
    assert!(ran.load(Ordering::SeqCst));
}

#[tokio::test]
async fn treeview_on_did_change_tree_data_refreshes_items() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);
    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    win.trigger_sync();
    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = rpc.handle_incoming_response(
        1,
        Some(json!([{ "id": "v1", "label": "Outline_V1", "collapsibleState": 0 }])),
        None,
    );
    tokio::task::yield_now().await;
    win.trigger_sync();
    assert!(win.render().contains_text("Outline_V1"));

    bridge
        .handle_rpc_message(
            "treeView.onDidChangeTreeData",
            &json!({ "viewId": "projectOutlineView" }),
        )
        .await;
    win.trigger_sync();
    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = rpc.handle_incoming_response(
        2,
        Some(json!([{ "id": "v2", "label": "Outline_V2", "collapsibleState": 0 }])),
        None,
    );
    tokio::task::yield_now().await;
    win.trigger_sync();

    assert!(win.render().contains_text("Outline_V2"));
}

#[tokio::test]
async fn treeview_accessibility_tree_exposes_contributed_tree_and_items() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);
    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    win.trigger_sync();
    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = rpc.handle_incoming_response(
        1,
        Some(json!([{ "id": "a11y_item", "label": "AccessibleNodeItem", "collapsibleState": 0 }])),
        None,
    );
    tokio::task::yield_now().await;
    win.trigger_sync();

    let tree = win.accessibility_tree();
    let trees = tree.find_by_role(AccessibleRole::Tree);
    assert!(trees.len() >= 2 || trees.iter().any(|t| t.name.contains("Project Outline")));
    let items = tree.find_by_role(AccessibleRole::TreeItem);
    assert!(items.iter().any(|i| i.name.contains("AccessibleNodeItem")));
}

#[tokio::test]
async fn treeview_when_false_hides_contributed_section() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    win.trigger_sync();
    assert!(win.render().contains_text("PROJECT OUTLINE"));

    win.window
        .context_keys
        .set_bool("workspaceHasProjects", false);
    win.trigger_sync();
    assert!(!win.render().contains_text("PROJECT OUTLINE"));
}

#[test]
fn treeview_malformed_when_clause_hides_safely() {
    let ws = TempWorkspace::new();
    let ext_dir = ws.path().join(".ext/bad_when_ext");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(
        ext_dir.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "bad-when-ext",
            "publisher": "test",
            "version": "0.0.1",
            "contributes": {
                "views": {
                    "explorer": [
                        {
                            "id": "validWhenView",
                            "name": "Valid When View",
                            "when": "workspaceHasProjects"
                        },
                        {
                            "id": "brokenWhenView",
                            "name": "Broken When View",
                            "when": "(((invalid && || !!"
                        }
                    ]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(bridge);
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);

    win.trigger_sync();
    let scene = win.render();
    let _tree = win.accessibility_tree();
    assert!(scene.contains_text("VALID WHEN VIEW"));
    assert!(!scene.contains_text("BROKEN WHEN VIEW"));
}

#[tokio::test]
async fn treeview_item_without_explicit_id_works() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    win.trigger_sync();
    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = rpc.handle_incoming_response(
        1,
        Some(json!([{ "label": "FallbackIdItem", "collapsibleState": 0 }])),
        None,
    );
    tokio::task::yield_now().await;
    win.trigger_sync();

    assert!(win.render().contains_text("FallbackIdItem"));
    assert!(win.click_a11y_node("FallbackIdItem") || win.click_scene_text("FallbackIdItem"));
}

#[tokio::test]
async fn treeview_treedata_alias_and_windows_backslash_resource_uri() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);

    let reg_res = bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeData", "id": "projectOutlineView" }),
        )
        .await;
    assert!(reg_res.is_some());

    win.trigger_sync();
    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = rpc.handle_incoming_response(
        1,
        Some(json!([{
            "id": "win_uri_item",
            "resourceUri": "C:\\Users\\dev\\repo\\src\\win_entry.rs",
            "collapsibleState": 0
        }])),
        None,
    );
    tokio::task::yield_now().await;
    win.trigger_sync();

    assert!(win.render().contains_text("win_entry.rs"));
}

#[tokio::test]
async fn treeview_empty_get_children_renders_clean_empty_state() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    win.trigger_sync();
    for _ in 0..20 {
        if rpc.pending_count() > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    let _ = rpc.handle_incoming_response(1, Some(json!([])), None);
    tokio::task::yield_now().await;
    win.trigger_sync();

    let scene = win.render();
    let _tree = win.accessibility_tree();
    assert!(scene.contains_text("PROJECT OUTLINE"));
}

// ============================================================================
// Cross-Feature Workbench Chrome, Notifications, Testing & TreeViews
// ============================================================================

#[tokio::test]
async fn notification_toast_and_command_routing() {
    let mut win = E2eWindow::new();
    let bridge = win.window.language_bridge.clone().expect("bridge wired");

    let initial_sidebar = win.window.view.layout.sidebar_visible;
    assert!(win.app.commands.execute("workbench.action.toggleSidebar", None).is_ok());
    assert_ne!(win.window.view.layout.sidebar_visible, initial_sidebar);

    bridge.window_manager.set_await_responses(true);
    let bridge_clone = Arc::clone(&bridge);
    let rpc_task = tokio::spawn(async move {
        bridge_clone
            .handle_rpc_message(
                "window.showInformationMessage",
                &json!({
                    "message": "Deploy build artifact?",
                    "items": ["Deploy", "Cancel"]
                }),
            )
            .await
    });

    for _ in 0..20 {
        if !bridge.window_manager.active_notifications().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }

    win.trigger_sync();
    let scene = win.render();
    assert!(scene.contains_text("Deploy build artifact?") && scene.contains_text("Deploy"));

    assert!(win.click_a11y_node("Deploy") || win.click_scene_text("Deploy"));

    let resolved = tokio::time::timeout(Duration::from_secs(2), rpc_task)
        .await
        .expect("notification task should resolve")
        .expect("join should succeed");
    assert_eq!(resolved, Some(json!("Deploy")));
}

#[tokio::test]
async fn notification_toast_and_testing_sidebar_failures() {
    let ws = TempWorkspace::new();
    let test_file = ws.write_file(
        "tests/unit.rs",
        "#[test]\nfn broken_test() { assert_eq!(1, 2); }\n",
    );
    let test_uri = path_to_file_uri(&test_file);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message(
            "tests.createController",
            &json!({ "id": "rust-tests", "label": "Cargo Tests" }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "rust-tests",
                "items": [{
                    "id": "broken_test",
                    "label": "broken_test",
                    "uri": test_uri,
                    "children": []
                }]
            }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.createTestRun",
            &json!({ "runId": "run-1", "controllerId": "rust-tests", "name": "CI Run" }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateTestState",
            &json!({
                "runId": "run-1",
                "testId": "broken_test",
                "state": "failed",
                "duration": 15,
                "messages": [{ "message": "assertion failed: 1 != 2" }]
            }),
        )
        .await;
    bridge
        .handle_rpc_message("tests.endTestRun", &json!({ "runId": "run-1" }))
        .await;

    bridge
        .handle_rpc_message(
            "window.showErrorMessage",
            &json!({ "message": "1 test failed in Cargo Tests", "items": ["View Output"] }),
        )
        .await;

    let _ = win.app.commands.execute("workbench.view.testing", None);
    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");

    let scene = win.render();
    assert!(scene.contains_text("broken_test"));
    assert!(scene.contains_text("1 test failed in Cargo Tests"));

    let tree = win.accessibility_tree();
    assert!(!tree.find_by_role(AccessibleRole::Tree).is_empty());
}

#[tokio::test]
async fn explorer_crud_and_contributed_treeviews() {
    let ws = TempWorkspace::new();
    ws.write_file("src/lib.rs", "pub fn init() {}\n");
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    win.window
        .context_keys
        .set_bool("workspaceHasProjects", false);
    assert!(!ContextKeyExpr::parse("workspaceHasProjects")
        .unwrap()
        .evaluate(&win.window.context_keys));
    assert!(!win.render().contains_text("PROJECT OUTLINE"));

    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);
    win.trigger_sync();
    assert!(win.render().contains_text("PROJECT OUTLINE"));

    win.window.view.focused_region = FocusedRegion::Sidebar;
    assert!(
        win.click_a11y_node("New File")
            || win.click_scene_text("+F")
            || win.click_scene_text("New File")
    );
    win.type_text("created_e2e.rs");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert!(ws.exists("created_e2e.rs"));

    win.dispatch_key(KeyCode::F2, Modifiers::none(), None);
    win.type_text("renamed_e2e");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert!(ws.exists("renamed_e2e.rs") && !ws.exists("created_e2e.rs"));
    assert!(win.render().contains_text("PROJECT OUTLINE"));
}

#[tokio::test]
async fn cross_platform_uris_env_and_testing_open() {
    let ws = TempWorkspace::new();
    let spec_path = ws.write_file(
        "tests/sub dir/sample_spec.rs",
        "#[test]\nfn pass_case() {}\n#[test]\nfn fail_case() {\n    panic!(\"boom\");\n}\n",
    );
    let spec_uri = path_to_file_uri(&spec_path);

    let decoded = file_uri_to_path(&spec_uri);
    assert!(paths_equivalent(&decoded, &spec_path));

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    let doc = bridge
        .handle_rpc_message("workspace.openTextDocument", &json!({ "uri": spec_uri }))
        .await
        .expect("openTextDocument must resolve URI with space");
    assert!(doc
        .get("text")
        .and_then(|v| v.as_str())
        .is_some_and(|t| t.contains("fail_case")));

    let allowed = bridge
        .handle_rpc_message("env.openExternal", &json!({ "uri": "https://rust-lang.org" }))
        .await;
    let blocked = bridge
        .handle_rpc_message("env.openExternal", &json!({ "uri": "javascript:alert(1)" }))
        .await;
    assert_eq!(allowed, Some(json!(true)));
    assert_eq!(blocked, Some(json!(false)));

    bridge
        .handle_rpc_message("tests.createController", &json!({ "id": "uri-ctrl", "label": "URI Tests" }))
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "uri-ctrl",
                "items": [{ "id": "fail_case", "label": "fail_case", "uri": spec_uri, "children": [] }]
            }),
        )
        .await;
    let _ = win.app.commands.execute("workbench.view.testing", None);
    let _ = win.render();
    assert!(win.click_a11y_node("fail_case") || win.click_scene_text("fail_case"));
    assert!(win
        .read_doc(&spec_path)
        .is_some_and(|txt| txt.contains("fail_case")));
}

#[tokio::test]
async fn node_ext_host_notification_to_toast() {
    let ws = TempWorkspace::new();
    let mut win = E2eWindow::with_temp_workspace(&ws);
    let bridge = win.window.language_bridge.clone().expect("bridge wired");

    let out = run_node_script(
        "const { loadExtHost } = require('./tests/js/helpers'); \
         const { vscode } = loadExtHost({ mockRpc: (method) => (method === 'extensions.getAll' ? [] : { ok: true }) }); \
         console.log(vscode.version);",
        &repo_root(),
    );
    assert!(
        out.status.success(),
        "Node ext-host load failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    bridge.window_manager.set_await_responses(true);
    let bridge_clone = Arc::clone(&bridge);
    let handle = tokio::spawn(async move {
        bridge_clone
            .handle_rpc_message(
                "window.showWarningMessage",
                &json!({ "message": "Disk almost full", "items": ["Retry", "Ignore"] }),
            )
            .await
    });

    for _ in 0..20 {
        if !bridge.window_manager.active_notifications().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }

    win.trigger_sync();
    let scene = win.render();
    assert!(scene.contains_text("Disk almost full") && scene.contains_text("Retry"));
    assert!(win.click_a11y_node("Retry") || win.click_scene_text("Retry"));

    let res = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res, Some(json!("Retry")));
}

#[tokio::test]
async fn sandbox_error_and_explorer_invalid_rename() {
    let ws = TempWorkspace::new();
    ws.write_file("safe.rs", "fn keep_me() {}\n");
    let (bridge, _rpc) = create_bridge_with_root(ws.path());

    let traversal = bridge
        .handle_rpc_message("fs.readFile", &json!({ "path": "../outside_secret.txt" }))
        .await
        .expect("Sandbox traversal must return structured error");
    assert_eq!(
        traversal
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_str()),
        Some("EACCES")
    );

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.window.view.focused_region = FocusedRegion::Sidebar;
    assert!(win.click_a11y_node("safe.rs") || win.click_scene_text("safe.rs"));
    win.dispatch_key(KeyCode::F2, Modifiers::none(), None);
    win.type_text("bad/name.rs");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);

    assert!(ws.exists("safe.rs"));
    assert_eq!(ws.read_file("safe.rs"), "fn keep_me() {}\n");

    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    assert!(win.click_a11y_node("safe.rs") || win.click_scene_text("safe.rs"));
    win.dispatch_key(KeyCode::F2, Modifiers::none(), None);
    win.type_text("safe_renamed");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert!(ws.exists("safe_renamed.rs") && !ws.exists("safe.rs"));
}

#[tokio::test]
async fn contributed_treeview_children_and_command() {
    let ws = TempWorkspace::new();
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_command_registry(win.app.commands.clone())
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    let cmd_ran = Arc::new(AtomicBool::new(false));
    let cmd_ran_flag = Arc::clone(&cmd_ran);
    let _disp = win.app.commands.register("projectOutline.refresh", move |_| {
        cmd_ran_flag.store(true, Ordering::SeqCst);
        Ok(json!({ "refreshed": true }))
    });

    let b_clone = Arc::clone(&bridge);
    let req_task = tokio::spawn(async move {
        b_clone
            .request_tree_children("projectOutlineView", None)
            .await
    });
    tokio::task::yield_now().await;
    rpc.handle_incoming_response(
        1,
        Some(json!([{
            "id": "node_src",
            "label": "src_outline",
            "collapsibleState": 1,
            "command": { "title": "Refresh", "command": "projectOutline.refresh" }
        }])),
        None,
    );
    let children = req_task.await.unwrap();
    assert_eq!(children.len(), 1);

    let _ = win.app.commands.execute("projectOutline.refresh", None);
    assert!(cmd_ran.load(Ordering::SeqCst));
    assert!(win.render().contains_text("PROJECT OUTLINE"));
}

#[tokio::test]
async fn extension_driven_test_discovery_run_and_jump_to_source() {
    let ws = TempWorkspace::new();
    let test_path = ws.write_file(
        "tests/math_test.rs",
        "#[test]\nfn test_add() { assert_eq!(1 + 1, 2); }\n\n#[test]\nfn test_div() {\n    assert_eq!(4 / 2, 3);\n}\n",
    );
    let test_uri = path_to_file_uri(&test_path);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));

    bridge
        .handle_rpc_message(
            "tests.createController",
            &json!({ "id": "suite-ctrl", "label": "Workspace Suite" }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "suite-ctrl",
                "items": [
                    { "id": "test_add", "label": "test_add", "uri": test_uri, "children": [] },
                    { "id": "test_div", "label": "test_div", "uri": test_uri, "children": [] }
                ]
            }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.createTestRun",
            &json!({ "runId": "r1", "controllerId": "suite-ctrl", "name": "Run 1" }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateTestState",
            &json!({ "runId": "r1", "testId": "test_add", "state": "passed", "duration": 4 }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "tests.updateTestState",
            &json!({
                "runId": "r1",
                "testId": "test_div",
                "state": "failed",
                "duration": 9,
                "messages": [{ "message": "expected 2, got 3" }]
            }),
        )
        .await;
    bridge
        .handle_rpc_message("tests.endTestRun", &json!({ "runId": "r1" }))
        .await;

    let _ = win.app.commands.execute("workbench.view.testing", None);
    let _ = win.click_a11y_node("Testing") || win.click_scene_text("TST") || win.click_scene_text("TEST");
    let scene = win.render();
    assert!(scene.contains_text("test_add") && scene.contains_text("test_div"));
    assert!(scene.contains_text("expected 2, got 3") || scene.contains_text("failed"));

    assert!(win.click_a11y_node("test_div") || win.click_scene_text("test_div"));
    assert!(win
        .read_doc(&test_path)
        .is_some_and(|txt| txt.contains("fn test_div")));
}

#[tokio::test]
async fn contributed_treeview_workspace_outline() {
    let ws = TempWorkspace::new();
    ws.write_file("src/app.rs", "fn main() {}\n");
    let loader = setup_treeview_ext(&ws);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, rpc) = create_bridge_with_root(ws.path());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::clone(&bridge.provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&bridge.lsp_manager),
        )
        .with_extension_loader(&loader)
        .with_command_registry(win.app.commands.clone())
        .with_fs_root(ws.path()),
    );
    win.window.set_language_bridge(Arc::clone(&bridge));

    win.window
        .context_keys
        .set_bool("workspaceHasProjects", false);
    assert!(!ContextKeyExpr::parse("workspaceHasProjects")
        .unwrap()
        .evaluate(&win.window.context_keys));
    assert!(!win.render().contains_text("PROJECT OUTLINE"));

    win.window
        .context_keys
        .set_bool("workspaceHasProjects", true);
    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "projectOutlineView" }),
        )
        .await;

    assert!(win.render().contains_text("PROJECT OUTLINE"));

    let refreshed = Arc::new(AtomicBool::new(false));
    let refreshed_clone = Arc::clone(&refreshed);
    let _disp = win.app.commands.register("projectOutline.refresh", move |_| {
        refreshed_clone.store(true, Ordering::SeqCst);
        Ok(json!({ "ok": true }))
    });
    let _ = win.app.commands.execute("projectOutline.refresh", None);
    assert!(refreshed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn workspace_settings_live_update_and_quickinput_prompt_flow() {
    let ws = TempWorkspace::new();
    ws.write_file("src/lib.rs", "pub fn demo() {}\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    win.open_file_from_disk("src/lib.rs");
    let bridge = win.window.language_bridge.clone().expect("bridge wired");

    bridge
        .handle_rpc_message(
            "workspace.updateConfiguration",
            &json!({ "key": "editor.minimap.enabled", "value": false, "target": 2 }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "workspace.updateConfiguration",
            &json!({ "key": "editor.wordWrap", "value": "on", "target": 2 }),
        )
        .await;
    win.window.sync_configuration();
    let ed = win.active_editor().unwrap();
    assert!(!ed.minimap_enabled);
    assert_eq!(ed.word_wrap, WordWrapMode::On);

    let panel_before = win.window.view.layout.panel_visible;
    win.app
        .commands
        .execute("workbench.action.togglePanel", None)
        .unwrap();
    assert_ne!(win.window.view.layout.panel_visible, panel_before);

    bridge.window_manager.set_await_responses(true);
    let b_clone = Arc::clone(&bridge);
    let qp_task = tokio::spawn(async move {
        b_clone
            .handle_rpc_message(
                "window.showQuickPick",
                &json!({
                    "items": ["Dark+", "Light+"],
                    "options": { "placeHolder": "Select theme" }
                }),
            )
            .await
    });

    for _ in 0..20 {
        if !bridge.window_manager.list_prompts().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }

    win.trigger_sync();
    let scene = win.render();
    assert!(scene.contains_text("Dark+") || scene.contains_text("Select theme"));
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    let picked = tokio::time::timeout(Duration::from_secs(2), qp_task)
        .await
        .expect("quickPick resolves")
        .unwrap();
    assert!(picked == Some(json!("Dark+")) || picked == Some(json!({ "label": "Dark+" })));
}

#[tokio::test]
async fn error_recovery_and_diagnostics_workflow() {
    let ws = TempWorkspace::new();
    ws.write_file("src/main.rs", "fn alpha() { let x = 1; }\n");

    let mut win = E2eWindow::with_temp_workspace(&ws);
    let (bridge, _rpc) = create_bridge_with_root(ws.path());
    win.window.set_language_bridge(Arc::clone(&bridge));
    win.open_file_from_disk("src/main.rs");

    let enoent = bridge
        .handle_rpc_message("fs.readFile", &json!({ "path": "no_such_file.rs" }))
        .await
        .expect("Missing file must return structured error");
    assert_eq!(
        enoent
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_str()),
        Some("ENOENT")
    );

    win.dispatch_ctrl_char('f');
    assert!(win.click_a11y_node("Use Regular Expression") || win.click_scene_text(".*"));
    win.type_text("[unclosed(");
    let err_scene = win.render();
    let err_lower = err_scene.all_text().to_ascii_lowercase();
    assert!(
        (err_scene.contains_text("No results")
            || err_lower.contains("invalid")
            || err_lower.contains("error"))
            && !err_scene.contains_text("1 of ")
    );
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    win.dispatch_ctrl_char('f');
    assert!(win.click_a11y_node("Use Regular Expression") || win.click_scene_text(".*"));
    win.type_text("alpha");
    assert!(win.render().contains_text("1 of 1"));

    win.window.view.focused_region = FocusedRegion::Sidebar;
    assert!(win.click_a11y_node("src") || win.click_scene_text("src"));
    assert!(win.click_a11y_node("main.rs") || win.click_scene_text("main.rs"));
    assert!(win.dispatch_key(KeyCode::F2, Modifiers::none(), None).is_consumed());
    win.type_text("..");
    win.dispatch_key(KeyCode::Enter, Modifiers::none(), None);
    assert!(ws.exists("src/main.rs"));

    bridge
        .handle_rpc_message(
            "window.showErrorMessage",
            &json!({ "message": "Recovered from invalid input" }),
        )
        .await;
    win.trigger_sync();
    assert!(win.render().contains_text("Recovered from invalid input"));
}

// ============================================================================
// Framing Codec, Geometry, Render Primitives, Storage, PTY & Webview
// ============================================================================

struct ChunkedReader {
    data: Vec<u8>,
    pos: usize,
    chunk_size: usize,
}

impl AsyncRead for ChunkedReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.pos >= self.data.len() {
            return Poll::Ready(Ok(()));
        }
        let remaining = self.data.len() - self.pos;
        let take = remaining.min(self.chunk_size).min(buf.remaining());
        let end = self.pos + take;
        buf.put_slice(&self.data[self.pos..end]);
        self.pos = end;
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn codec_consolidation_and_bounded_framing() {
    let root = repo_root();
    assert!(!root.join("crates/rustcode-protocols/src/lsp/codec.rs").exists());

    let mut wire = encode_framed_message(b"{}");
    let utf8_payload = "{\"msg\":\"日本語🚀\"}".as_bytes();
    wire.extend_from_slice(&encode_framed_message(utf8_payload));
    wire.extend_from_slice(&encode_framed_message(b"{\"seq\":3}"));

    let mut reader = BufReader::new(&wire[..]);
    let mut buf = Vec::new();
    assert_eq!(read_framed_message(&mut reader, &mut buf).await.unwrap().unwrap(), b"{}");
    assert_eq!(
        read_framed_message(&mut reader, &mut buf).await.unwrap().unwrap(),
        utf8_payload
    );
    assert_eq!(
        read_framed_message(&mut reader, &mut buf).await.unwrap().unwrap(),
        b"{\"seq\":3}"
    );
    assert!(read_framed_message(&mut reader, &mut buf).await.unwrap().is_none());

    let (mut client_w, mut server_r) = tokio::io::duplex(4096);
    write_framed_message(&mut client_w, b"{\"ping\":true}").await.unwrap();
    drop(client_w);
    let mut duplex_buf = Vec::new();
    assert_eq!(
        read_framed_message(&mut server_r, &mut duplex_buf).await.unwrap().unwrap(),
        b"{\"ping\":true}"
    );

    let oversized_hdr = vec![b'X'; MAX_HEADER_BYTES + 256];
    let mut hdr_reader = ChunkedReader {
        data: oversized_hdr,
        pos: 0,
        chunk_size: 4096,
    };
    let mut hdr_buf = Vec::new();
    let hdr_err = read_framed_message(&mut hdr_reader, &mut hdr_buf).await.unwrap_err();
    assert!(matches!(hdr_err, CodecError::HeaderTooLarge(_)));

    for len in [MAX_FRAME_BYTES + 1, 4_294_967_295] {
        let raw_over = format!("Content-Length: {len}\r\n\r\n");
        let mut cur = raw_over.as_bytes();
        let mut fbuf = Vec::new();
        let err = read_framed_message(&mut cur, &mut fbuf).await.unwrap_err();
        assert!(matches!(err, CodecError::FrameTooLarge { .. }));
    }
    assert_eq!(
        parse_content_length_header(format!("Content-Length: {MAX_FRAME_BYTES}").as_bytes()).unwrap(),
        MAX_FRAME_BYTES
    );

    let payload = b"{\"ok\":1}";
    let pad = "p".repeat(60 * 1024);
    let mut large_hdr_wire =
        format!("X-Pad: {pad}\r\nContent-Length: {}\r\n\r\n", payload.len()).into_bytes();
    large_hdr_wire.extend_from_slice(payload);
    let mut slow_reader = ChunkedReader {
        data: large_hdr_wire,
        pos: 0,
        chunk_size: 17,
    };
    let mut slow_buf = Vec::new();
    assert_eq!(
        read_framed_message(&mut slow_reader, &mut slow_buf).await.unwrap().unwrap(),
        payload
    );

    let mut lf_reader = ChunkedReader {
        data: b"content-length: 5\nContent-Type: application/vscode-jsonrpc\n\nhello".to_vec(),
        pos: 0,
        chunk_size: 1,
    };
    let mut lf_buf = Vec::new();
    assert_eq!(
        read_framed_message(&mut lf_reader, &mut lf_buf).await.unwrap().unwrap(),
        b"hello"
    );

    let mut bad_missing = b"Content-Type: application/json\r\n\r\n{}".to_vec();
    assert!(matches!(
        decode_framed_message(&mut bad_missing),
        Err(CodecError::MissingContentLength)
    ));
    let mut bad_neg = b"Content-Length: -5\r\n\r\n{}".to_vec();
    assert!(matches!(
        decode_framed_message(&mut bad_neg),
        Err(CodecError::InvalidContentLength(_))
    ));
    let mut bad_alpha = b"Content-Length: abc\r\n\r\n{}".to_vec();
    assert!(matches!(
        decode_framed_message(&mut bad_alpha),
        Err(CodecError::InvalidContentLength(_))
    ));
    let mut bad_plus = b"Content-Length: +5\r\n\r\nhello".to_vec();
    assert!(matches!(
        decode_framed_message(&mut bad_plus),
        Err(CodecError::InvalidContentLength(_))
    ));
    let mut bad_dup = b"Content-Length: 2\r\nContent-Length: 999\r\n\r\n{}".to_vec();
    assert!(decode_framed_message(&mut bad_dup).is_err());
    assert!(matches!(
        parse_content_length_header(b"Content-Length: +5\r\n"),
        Err(CodecError::InvalidContentLength(_))
    ));
    assert!(parse_content_length_header(b"Content-Length: 2\r\nContent-Length: 999\r\n").is_err());
    let mut bad_utf8 = b"X-Bad: \xFF\xFE\r\nContent-Length: 2\r\n\r\n{}".to_vec();
    assert!(matches!(
        decode_framed_message(&mut bad_utf8),
        Err(CodecError::InvalidHeader(_))
    ));
    let mut truncated = b"\r\nContent-Length: 10\r\n\r\nhi".as_slice();
    let mut tbuf = Vec::new();
    let eof_err = read_framed_message(&mut truncated, &mut tbuf).await.unwrap_err();
    assert!(matches!(
        eof_err,
        CodecError::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::UnexpectedEof
    ));
}

#[test]
fn geometry_font_metrics_and_scene_bounds() {
    let bounds = Rect::from_xywh(10.0, 20.0, 100.0, 50.0);
    assert!(bounds.is_finite_positive());
    assert!(!Rect::from_xywh(0.0, 0.0, 0.0, 10.0).is_finite_positive());

    for bad in [
        Rect::new(Point::new(f32::NAN, 0.0), Size::new(10.0, 10.0)),
        Rect::new(Point::new(0.0, f32::INFINITY), Size::new(10.0, 10.0)),
        Rect::new(Point::new(0.0, f32::NEG_INFINITY), Size::new(10.0, 10.0)),
        Rect::new(Point::new(1.0e16, 0.0), Size::new(10.0, 10.0)),
    ] {
        assert!(!bad.is_finite());
        let clamped = bad.clamp_to_bounds(bounds);
        assert!(clamped.is_finite());
        assert!(clamped.min_x() <= clamped.max_x());
        assert!(clamped.min_y() <= clamped.max_y());
    }

    let larger = Rect::from_xywh(0.0, 0.0, 500.0, 500.0);
    assert_eq!(larger.clamp_to_bounds(bounds), bounds);

    let font = FontMetrics::default_monospace();
    assert!(font.is_finite());
    assert!(!(FontMetrics { line_height: 0.0, ..font.clone() }).is_finite());
    assert!(!(FontMetrics { char_width: -1.0, ..font.clone() }).is_finite());
    assert!(!(FontMetrics { font_size: f32::NAN, ..font }).is_finite());

    let mut scene = Scene::new();
    scene.push_finite_quad(Quad::new(Rect::new(
        Point::new(f32::NAN, 0.0),
        Size::new(10.0, 10.0),
    )));
    scene.push_finite_text(GlyphRun::new(
        "bad".to_string(),
        Point::zero(),
        bounds,
        Rgba::black(),
        -2.0,
    ));
    scene.push_finite_shadow(Shadow {
        bounds,
        offset: Point::new(f32::INFINITY, 0.0),
        blur: 4.0,
        spread: 0.0,
        color: Rgba::black(),
    });
    assert!(scene.is_empty());

    scene.push_finite_quad(Quad::new(bounds).with_background(Rgba::white()));
    scene.push_finite_text(GlyphRun::new(
        "ok".to_string(),
        Point::new(12.0, 22.0),
        bounds,
        Rgba::black(),
        14.0,
    ));
    scene.push_finite_shadow(Shadow {
        bounds,
        offset: Point::new(0.0, 2.0),
        blur: 4.0,
        spread: 0.0,
        color: Rgba::black(),
    });
    assert_eq!(scene.nodes().len(), 3);
}

#[tokio::test]
async fn multi_root_explorer_sync_projections_and_context_key_char_class() {
    let root = repo_root();

    for rel in [
        "crates/rustcode-platform/Cargo.toml",
        "crates/rustcode-workbench/Cargo.toml",
        "crates/rustcode-app/Cargo.toml",
    ] {
        let toml = std::fs::read_to_string(root.join(rel)).unwrap();
        assert!(!toml.contains("gpui ="), "Stale `gpui` feature in {rel}");
    }

    let pt_src =
        std::fs::read_to_string(root.join("crates/rustcode-editor/src/model/piece_table.rs"))
            .unwrap();
    if pt_src.contains("fn rotate_left") || pt_src.contains("fn rotate_right") {
        assert!(
            pt_src.contains("fn rebalance")
                && pt_src.contains("Self::rotate_left(")
                && pt_src.contains("Self::rotate_right(")
        );
    }

    let ws = TempWorkspace::new();
    let dir_a = ws.mkdir_all("alpha");
    let dir_b = ws.mkdir_all("beta");
    ws.write_file("alpha/one.rs", "fn one() {}\n");
    ws.write_file("beta/two.rs", "fn two() {}\n");

    let mut win = E2eWindow::new();
    let mut multi_ws = Workspace::from_folder(dir_a.clone());
    multi_ws.add_folder(dir_b.clone(), None);
    win.window.view.workspace = multi_ws;
    win.window
        .view
        .explorer
        .model
        .sync_from_workspace(&win.window.view.workspace);
    assert_eq!(win.window.view.explorer.model.roots.len(), 2);
    win.window.view.explorer.model.toggle_expanded(&dir_a);
    win.window.view.explorer.model.toggle_expanded(&dir_b);
    assert!(win.window.view.explorer.model.find_node(&dir_a.join("one.rs")).is_some());
    assert!(win.window.view.explorer.model.find_node(&dir_b.join("two.rs")).is_some());

    let bridge = win.window.language_bridge.clone().unwrap();
    bridge.status_bar_manager.set_item(ExtStatusBarItem {
        id: "ext.sync.status".to_string(),
        text: "Sync Status".to_string(),
        tooltip: None,
        command: None,
        alignment: 2,
        priority: 5,
        visible: true,
    });
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.createController",
            &json!({ "id": "sync-ctrl", "label": "Sync Suite" }),
        )
        .unwrap();
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.updateItems",
            &json!({
                "controllerId": "sync-ctrl",
                "items": [{ "id": "t1", "label": "test_fail", "uri": "file:///a.rs" }]
            }),
        )
        .unwrap();
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "r1", "controllerId": "sync-ctrl" }),
        )
        .unwrap();
    bridge
        .test_manager
        .handle_rpc_call(
            "tests.updateTestState",
            &json!({ "runId": "r1", "testId": "t1", "state": "failed" }),
        )
        .unwrap();
    let rpc_res = bridge
        .handle_rpc_message(
            "window.showInformationMessage",
            &json!({ "message": "Sync Toast" }),
        )
        .await;
    assert!(rpc_res.is_some());

    win.window.sync_status_bar();
    win.window.sync_window_manager();
    win.window.sync_test_manager();
    assert!(win
        .window
        .view
        .status_bar
        .model
        .right_items()
        .iter()
        .any(|i| i.id == "ext.sync.status"));
    assert_eq!(win.window.view.testing_view.failed_count(), 1);
    let rendered = win.render();
    assert!(rendered.contains_text("Sync Status"));
    assert!(rendered.contains_text("Sync Toast"));

    // ContextKey `[^]/]` and `[]a]` leading-bracket regex char classes
    let ctx = ContextKeyService::new();
    ctx.set("resourceFilename", json!("hello_world.rs"));
    ContextKeyExpr::parse("resourceFilename =~ /^[^]/]+$/").unwrap();
    assert!(ctx.evaluate_expr("resourceFilename =~ /^[^]/]+$/"));

    ctx.set("resourceFilename", json!("dir/sub.rs"));
    assert!(!ctx.evaluate_expr("resourceFilename =~ /^[^]/]+$/"));

    ctx.set("name", json!("]"));
    ContextKeyExpr::parse("name =~ /[]a]/").unwrap();
    assert!(ctx.evaluate_expr("name =~ /[]a]/"));

    ctx.set("path", json!("abc/def"));
    ContextKeyExpr::parse(r"path =~ /^[a-z\/]+$/").unwrap();
    assert!(ctx.evaluate_expr(r"path =~ /^[a-z\/]+$/"));
}

#[test]
fn render_surface_quads_shadows_clip_stack_and_atlas() {
    let mut surface = MockRenderSurface::new(800.0, 600.0);
    surface.resize(0, 0, 2.0);
    assert_eq!(surface.size().width, 800.0);
    surface.resize(2560, 1600, 2.0);
    assert!((surface.size().width - 1280.0).abs() < 1e-3);
    assert!((surface.size().height - 800.0).abs() < 1e-3);

    let quad = Quad::new(Rect::from_xywh(10.0, 10.0, 40.0, 20.0))
        .with_background(Rgba::new(0.2, 0.4, 0.8, 1.0))
        .with_border_edges(Rgba::white(), Edges::new(1.0, 2.0, 3.0, 4.0))
        .with_corner_radius(50.0);
    let inst = QuadInstance::from_quad(&quad, 1.5).expect("valid quad");
    assert_eq!(inst.bounds, [15.0, 15.0, 60.0, 30.0]);
    assert_eq!(inst.border_widths, [1.5, 3.0, 4.5, 6.0]);
    assert!(inst.corner_radii.iter().all(|&r| (r - 15.0).abs() < 1e-3));
    assert!(QuadInstance::from_quad(&Quad::new(Rect::zero()), 1.0).is_none());

    let shadow = Shadow {
        bounds: Rect::from_xywh(10.0, 10.0, 100.0, 50.0),
        offset: Point::new(0.0, 4.0),
        blur: 0.0,
        spread: -2.0,
        color: Rgba::new(0.0, 0.0, 0.0, 0.5),
    };
    let sinst = ShadowInstance::from_shadow(&shadow, 1.0).expect("valid shadow");
    assert_eq!(sinst.shadow_rect, [12.0, 16.0, 96.0, 46.0]);

    let huge_blur = Shadow {
        bounds: Rect::from_xywh(10.0, 10.0, 100.0, 50.0),
        offset: Point::zero(),
        blur: f32::MAX,
        spread: 0.0,
        color: Rgba::black(),
    };
    if let Some(huge_inst) = ShadowInstance::from_shadow(&huge_blur, 2.0) {
        assert!(
            huge_inst.bounds.iter().all(|v| v.is_finite())
                && huge_inst.shadow_rect.iter().all(|v| v.is_finite())
                && huge_inst.params.iter().all(|v| v.is_finite())
        );
    }

    let mut clips = ClipStack::new(Rect::from_xywh(0.0, 0.0, 1000.0, 800.0));
    clips.pop();
    clips.push(Rect::from_xywh(10.0, 10.0, 200.0, 200.0));
    clips.push(Rect::from_xywh(50.0, 50.0, 300.0, 300.0));
    assert_eq!(clips.current(), Rect::from_xywh(50.0, 50.0, 160.0, 160.0));
    assert_eq!(clips.scissor_rect(1.25, 1250, 1000), Some([62, 62, 201, 201]));
    clips.pop();
    assert_eq!(clips.current(), Rect::from_xywh(10.0, 10.0, 200.0, 200.0));

    let mut unbalanced_scene = Scene::new();
    unbalanced_scene.pop_clip();
    unbalanced_scene.push_clip(Rect::from_xywh(10.0, 10.0, 100.0, 100.0));
    unbalanced_scene.push_quad(
        Quad::new(Rect::from_xywh(20.0, 20.0, 30.0, 30.0)).with_background(Rgba::white()),
    );
    let batch = SceneBatchBuilder::build_non_text(
        &unbalanced_scene,
        Rect::from_xywh(0.0, 0.0, 800.0, 600.0),
        1.0,
        800,
        600,
    );
    assert_eq!(batch.stats.quad_count, 1);

    let mut atlas = GlyphAtlasAllocator::new(64, 64);
    atlas.begin_frame();
    let k1 = GlyphCacheKey {
        font_id: 1,
        glyph_id: 42,
        font_size_bits: 14.0_f32.to_bits(),
        x_bin: 0,
        y_bin: 0,
        flags: 0,
    };
    assert!(matches!(
        atlas.insert(k1, 16, 16, 0, 12, false),
        AtlasInsertResult::Allocated(_)
    ));
    atlas.begin_frame();
    assert!(matches!(
        atlas.insert(k1, 16, 16, 0, 12, false),
        AtlasInsertResult::Hit(_)
    ));
    assert_eq!(atlas.hit_count(), 1);
    let mut saw_reset = false;
    for gid in 100..140u16 {
        let key = GlyphCacheKey {
            font_id: 1,
            glyph_id: gid,
            font_size_bits: 14.0_f32.to_bits(),
            x_bin: 0,
            y_bin: 0,
            flags: 0,
        };
        if matches!(
            atlas.insert(key, 20, 20, 0, 12, false),
            AtlasInsertResult::AllocatedAfterReset(_)
        ) {
            saw_reset = true;
            break;
        }
    }
    assert!(saw_reset);
    assert_eq!(
        atlas.insert(k1, 128, 128, 0, 0, false),
        AtlasInsertResult::TooLarge
    );
    for huge_dim in [u32::MAX, u32::MAX - 1] {
        assert_eq!(
            atlas.insert(k1, huge_dim, 10, 0, 0, false),
            AtlasInsertResult::TooLarge
        );
        assert_eq!(
            atlas.insert(k1, 10, huge_dim, 0, 0, false),
            AtlasInsertResult::TooLarge
        );
    }

    #[cfg(feature = "desktop")]
    {
        let mut shaper = TextShaper::new();
        for sample in [
            "fn main() -> Result<(), ()> { a !== b && c === d }",
            "你好世界 日本語",
            "e\u{0301}",
            "👨‍👩‍👧‍👦 🚀",
        ] {
            let run = GlyphRun::new(
                sample.to_string(),
                Point::new(0.0, 0.0),
                Rect::from_xywh(0.0, 0.0, 600.0, 24.0),
                Rgba::white(),
                14.0,
            );
            let shaped = shaper.shape_run(&run, 1.5);
            assert!(shaped.total_advance_width >= 0.0 && shaped.total_advance_width.is_finite());
            let _ = std::mem::size_of::<GlyphInstance>();
            let _ = Corners::zero();
        }

        for bad_origin in [
            Point::new(f32::NAN, f32::INFINITY),
            Point::new(1.0e20, 1.0e20),
            Point::new(-1.0e20, f32::NEG_INFINITY),
        ] {
            let bad_run = GlyphRun::new(
                "hello".to_string(),
                bad_origin,
                Rect::from_xywh(0.0, 0.0, 600.0, 24.0),
                Rgba::white(),
                14.0,
            );
            let shaped_bad = shaper.shape_run(&bad_run, 1.5);
            assert!(shaped_bad.total_advance_width.is_finite());
        }

        let zero = safe_logical_bounds(0, 0, 2.0);
        assert_eq!(zero.width(), 0.0);
        let hidpi = safe_logical_bounds(2560, 1600, 2.0);
        assert!((hidpi.width() - 1280.0).abs() < 1e-3);

        let key_ev = translate_winit_key_event(
            &winit::keyboard::Key::Named(winit::keyboard::NamedKey::F12),
            None,
            None,
            winit::event::ElementState::Pressed,
            Modifiers::none(),
        )
        .unwrap();
        assert!(matches!(key_ev, InputEvent::KeyDown(k) if k.key == KeyCode::F12));

        let ime_ev = translate_winit_ime(&winit::event::Ime::Commit("你好".to_string())).unwrap();
        assert_eq!(ime_ev, InputEvent::ImeCommit("你好".to_string()));

        let wheel = translate_winit_mouse_wheel(
            winit::event::MouseScrollDelta::LineDelta(0.0, -1.0),
            Point::new(10.0, 10.0),
            Modifiers::none(),
            20.0,
            1.0,
        );
        assert!(matches!(wheel, InputEvent::ScrollWheel(_)));
    }
}

#[test]
fn cli_parser_disk_resources_and_sqlite_storage() {
    let zero_opts = match parse_cli_args(Vec::<&str>::new()).unwrap() {
        CliAction::Run(o) => o,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(zero_opts.startup_mode(true), StartupMode::Desktop);

    let goto_win = parse_goto_spec(r"C:\dir\file with spaces\main.rs:15:3").unwrap();
    assert_eq!(
        goto_win.path,
        PathBuf::from(r"C:\dir\file with spaces\main.rs")
    );
    assert_eq!(goto_win.line_zero_based(), 14);
    assert_eq!(goto_win.col_zero_based(), 2);

    let short_goto = parse_goto_spec("a:15:2").unwrap();
    assert_eq!(short_goto.path, PathBuf::from("a"));
    assert_eq!(short_goto.line, 15);
    assert_eq!(short_goto.column, 2);
    let parsed_short = match parse_cli_args(["--goto", "a:15:2"]).unwrap() {
        CliAction::Run(o) => o,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(parsed_short.goto, vec![short_goto]);

    assert_eq!(
        parse_cli_args(["--bogus-flag"]).unwrap_err(),
        CliError::UnknownFlag("--bogus-flag".to_string())
    );
    assert_eq!(
        parse_cli_args(["--goto"]).unwrap_err(),
        CliError::MissingValue("--goto".to_string())
    );

    let ws = TempWorkspace::new();
    let user_data = ws.mkdir_all("user-data");
    let custom_exts = ws.mkdir_all("custom-exts");
    let workspace = ws.mkdir_all("project");

    ws.write_file(
        "user-data/settings.json",
        "\u{FEFF}{\n// user setting\n\"editor.fontSize\": 19,\n\"editor.tabSize\": 4,\n\"workbench.colorTheme\": \"Default Light+\",\n}",
    );
    ws.write_file("project/.vscode/settings.json", "{ \"editor.tabSize\": 2 }");
    ws.write_file(
        "user-data/keybindings.json",
        "[{ \"key\": \"ctrl+alt+k\", \"command\": \"e2e.customKey\" }]",
    );
    ws.write_file(
        "outside-theme.json",
        r##"{ "name": "Evil Escape", "type": "dark", "colors": { "editor.background": "#000000" } }"##,
    );
    ws.write_file(
        "outside.tmLanguage.json",
        r#"{ "name": "Evil", "scopeName": "source.evil", "patterns": [] }"#,
    );
    ws.write_file(
        "custom-exts/my-theme/package.json",
        r#"{
            "name": "my-theme",
            "publisher": "TestPub",
            "version": "1.0.0",
            "contributes": {
                "themes": [
                    { "label": "E2E Solar", "uiTheme": "vs-dark", "path": "./solar.json" },
                    { "label": "Evil Escape", "uiTheme": "vs-dark", "path": "../../outside-theme.json" }
                ]
            }
        }"#,
    );
    ws.write_file(
        "custom-exts/my-theme/solar.json",
        r##"{ "name": "E2E Solar", "type": "dark", "colors": { "editor.background": "#112233" } }"##,
    );
    let target_rs = ws.write_file("project/src/app.rs", "line1\nline2 target\nline3\n");

    let goto_spec = format!("{}:2:7", target_rs.display());
    let opts = match parse_cli_args([
        "--headless",
        "--user-data-dir",
        user_data.to_str().unwrap(),
        "--extensions-dir",
        custom_exts.to_str().unwrap(),
        "--goto",
        &goto_spec,
        workspace.to_str().unwrap(),
    ])
    .unwrap()
    {
        CliAction::Run(o) => o,
        other => panic!("unexpected: {other:?}"),
    };

    let mut app = bootstrap_app(&opts, false).unwrap();
    assert_eq!(app.context.config.get::<u32>("editor.fontSize"), Some(19));
    assert_eq!(app.context.config.get::<usize>("editor.tabSize"), Some(2));
    assert_eq!(
        app.window.theme.current().kind,
        rustcode_platform::ThemeKind::Light
    );
    assert!(app.window.theme.get_theme("E2E Solar").is_some());
    assert!(app.window.theme.get_theme("Evil Escape").is_none());
    assert!(load_textmate_contribution(
        &custom_exts.join("my-theme"),
        &GrammarContribution {
            language: Some("evil".to_string()),
            scope_name: "source.evil".to_string(),
            path: "../../outside.tmLanguage.json".to_string(),
        },
        &["evil"],
    )
    .is_err());
    assert_eq!(
        app.context
            .keybindings
            .lookup_keybinding("e2e.customKey")
            .as_deref(),
        Some("Ctrl+Alt+K")
    );
    assert_eq!(app.context.ext_loader.loaded_extensions().len(), 1);
    assert_eq!(
        app.window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .primary_position(),
        Position::new(1, 6)
    );
    app.runtime_loop.shutdown(&mut app.window);

    let no_ext_opts = match parse_cli_args([
        "--headless",
        "--user-data-dir",
        user_data.to_str().unwrap(),
        "--extensions-dir",
        custom_exts.to_str().unwrap(),
        "--disable-extensions",
        workspace.to_str().unwrap(),
    ])
    .unwrap()
    {
        CliAction::Run(o) => o,
        other => panic!("unexpected: {other:?}"),
    };
    let mut no_ext_app = bootstrap_app(&no_ext_opts, false).unwrap();
    assert!(no_ext_app.context.ext_loader.loaded_extensions().is_empty());
    no_ext_app.runtime_loop.shutdown(&mut no_ext_app.window);

    #[cfg(feature = "desktop")]
    {
        let db_path = ws.path().join("state/rustcode.db");
        {
            let sqlite = Arc::new(SqliteStorageService::open(&db_path).unwrap());
            sqlite.add_recent_workspace(&ws.mkdir_all("ws_one")).unwrap();
            sqlite.add_recent_workspace(&ws.mkdir_all("ws_two")).unwrap();
            sqlite.add_recent_workspace(&ws.mkdir_all("ws_one")).unwrap();
            assert_eq!(sqlite.recent_workspaces().unwrap().len(), 2);

            let mut ctx = RustCodeContext::new();
            let _ = ctx.theme.register_builtin_themes(None);
            let mut win = ctx
                .create_window()
                .with_storage_backend(Arc::clone(&sqlite) as Arc<dyn StorageBackend>);
            win.open_workspace(&workspace);
            win.open_path(&target_rs, false);
            if let Some(ed) = win.view.editor_area.active_editor_mut() {
                ed.set_primary_position(Position::new(1, 4));
                ed.scroll_top = 18.0;
            }
            win.view.layout.mutate(|l| {
                l.sidebar_visible = false;
                l.panel_visible = true;
            });
            let _ = win.theme.set_theme_by_name("Default Light+");
            save_workbench_state(&win).unwrap();

            memento_update(
                sqlite.as_ref(),
                MementoScope::Global,
                "pub.ext",
                "token",
                Some(json!({ "nested": [1, true, "ok"] })),
            )
            .unwrap();
            memento_update(
                sqlite.as_ref(),
                MementoScope::Workspace(workspace.to_string_lossy().into_owned()),
                "pub.ext",
                "count",
                Some(json!(42)),
            )
            .unwrap();
        }

        let reopened = Arc::new(SqliteStorageService::open(&db_path).unwrap());
        let recent = reopened.recent_workspaces().unwrap();
        assert_eq!(recent.len(), 3);
        let mut ctx2 = RustCodeContext::new();
        let _ = ctx2.theme.register_builtin_themes(None);
        let mut win2 = ctx2
            .create_window()
            .with_storage_backend(Arc::clone(&reopened) as Arc<dyn StorageBackend>);
        win2.open_workspace(&workspace);
        assert!(restore_workbench_state(&mut win2, Some(&workspace)).unwrap());
        assert!(!win2.view.layout.sidebar_visible);
        assert!(win2.view.layout.panel_visible);
        assert_eq!(
            win2.view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position(),
            Position::new(1, 4)
        );
        assert_eq!(
            memento_get(reopened.as_ref(), MementoScope::Global, "pub.ext", "token").unwrap(),
            Some(json!({ "nested": [1, true, "ok"] }))
        );
        memento_update(
            reopened.as_ref(),
            MementoScope::Global,
            "pub.ext",
            "token",
            None,
        )
        .unwrap();
        assert_eq!(
            memento_get(reopened.as_ref(), MementoScope::Global, "pub.ext", "token").unwrap(),
            None
        );

        let corrupt_db = ws.write_file("corrupt.db", "not an sqlite file at all");
        assert!(SqliteStorageService::open(&corrupt_db).is_err());
        assert!(SqliteStorageService::open(ws.path()).is_err());
        let _ = PersistedTabState::default();
        let _ = PersistedWorkspaceState::default();
    }

    let clip = InMemoryClipboardBackend::new();
    clip.write_text("copied").unwrap();
    assert_eq!(clip.read_text().unwrap(), "copied");
    let dialogs = MockFileDialogBackend::new();
    dialogs.push_open_file(Some(target_rs.clone()));
    assert_eq!(
        dialogs.pick_open_file(&FileDialogOptions::default()).unwrap(),
        target_rs
    );
}

#[test]
fn portable_pty_interactive_shell_echo_cwd_and_exit() {
    let ws = TempWorkspace::new();
    let sub_dir = ws.mkdir_all("sub_cwd");
    ws.write_file("sub_cwd/e2e_cwd_marker.txt", "marker");
    assert!(sub_dir.is_dir());

    let mut mgr = TerminalManager::new();
    mgr.create_pty_terminal(
        Some("E2E PTY"),
        None,
        Some(ws.path().to_path_buf()),
        24,
        100,
    )
    .expect("PortablePtyBackend shell spawn must succeed");
    let term_id = mgr.active_terminal().unwrap().id.clone();
    assert!(mgr.terminal(&term_id).unwrap().has_pty());

    let newline = if cfg!(windows) { "\r\n" } else { "\n" };
    let (echo_cmd, cwd_cmd) = if cfg!(windows) {
        (
            "echo RUSTCODE_PTY_^OK",
            "if exist e2e_cwd_marker.txt echo RUSTCODE_CWD_^OK",
        )
    } else {
        (
            "echo RUSTCODE_PTY_\"\"OK",
            "test -f e2e_cwd_marker.txt && echo RUSTCODE_CWD_\"\"OK",
        )
    };

    let wait_for = |mgr: &mut TerminalManager, needle: &str, timeout: Duration| -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            mgr.poll_all_ptys();
            let t = mgr.terminal(&term_id).unwrap();
            let joined = t.grid_snapshot().visible_lines().join("\n");
            let found = if needle.is_empty() {
                !joined.trim().is_empty()
            } else {
                joined.contains(needle)
            };
            if found {
                return true;
            }
            if t.exited {
                return false;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        false
    };

    assert!(wait_for(&mut mgr, "", Duration::from_secs(15)));

    let send = |mgr: &mut TerminalManager, line: &str| {
        mgr.terminal_mut(&term_id)
            .unwrap()
            .send_pty_str(&format!("{line}{newline}"))
            .unwrap();
    };

    send(&mut mgr, echo_cmd);
    assert!(wait_for(&mut mgr, "RUSTCODE_PTY_OK", Duration::from_secs(15)));

    send(&mut mgr, "cd sub_cwd");
    send(&mut mgr, cwd_cmd);
    assert!(wait_for(&mut mgr, "RUSTCODE_CWD_OK", Duration::from_secs(15)));

    send(&mut mgr, "exit");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_exit = false;
    while Instant::now() < deadline {
        mgr.poll_all_ptys();
        if mgr.terminal(&term_id).unwrap().exited {
            saw_exit = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(saw_exit);
}

#[test]
fn vt100_ansi_sgr_truecolor_alt_screen_and_resize() {
    let mut term = TerminalInstance::new("t1", "VT", "sh", ".".into());
    term.resize(0, 0).unwrap();
    term.resize(12, 60).unwrap();

    term.feed_vt_bytes(b"\x1b[31mRED\x1b[0m ");
    term.feed_vt_bytes(b"\x1b[38;5;196mC256\x1b[0m ");
    term.feed_vt_bytes(b"\x1b[38;2;10;20;30mRGB\x1b[0m");
    let snap = term.grid_snapshot();
    assert_eq!(snap.rows, 12);
    assert_eq!(snap.cols, 60);
    let row0 = &snap.cells[0];
    assert_eq!(row0[0].ch, 'R');
    assert_ne!(row0[0].fg, [255, 255, 255, 255]);
    assert_eq!(row0[9].ch, 'R');
    assert_eq!(row0[9].fg, [10, 20, 30, 255]);

    term.feed_vt_bytes(b"\x1b[?1049hALT_ONLY");
    assert!(term.grid_snapshot().visible_lines().join("\n").contains("ALT_ONLY"));
    term.feed_vt_bytes(b"\x1b[?1049l");
    let main_lines = term.grid_snapshot().visible_lines().join("\n");
    assert!(main_lines.contains("RED") && !main_lines.contains("ALT_ONLY"));
    const { assert!(DEFAULT_MAX_SCROLLBACK >= 1000); };

    let rpc = Arc::new(RpcBridge::new());
    let registry = Arc::new(ProviderRegistry::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp));
    bridge
        .terminal_manager
        .create_terminal("ext_pty", "ExtPTY", None, vec![], None);
    bridge
        .terminal_manager
        .send_text("ext_pty", "echo EXT_SYNC", true)
        .unwrap();
    bridge
        .terminal_manager
        .show_terminal("ext_pty", false)
        .unwrap();

    let mut window = WorkbenchWindow::default().with_language_bridge(bridge.clone());
    window.sync_ext_terminals();
    let local_id = window
        .view
        .terminal_panel
        .manager
        .active_terminal()
        .unwrap()
        .id
        .clone();
    let pty = HeadlessPtyBackend::new(24, 80);
    pty.push_output_str("\x1b[38;2;25;150;220mVT_SCENE_CELL\x1b[0m\r\n");
    {
        let local_term = window
            .view
            .terminal_panel
            .manager
            .terminal_mut(&local_id)
            .unwrap();
        local_term.attach_pty(Box::new(pty));
        local_term.resize(28, 90).unwrap();
    }
    window.poll_runtime_events();

    let ext_state = bridge.terminal_manager.get_terminal("ext_pty").unwrap();
    assert_eq!(ext_state.rows, Some(28));
    assert_eq!(ext_state.cols, Some(90));

    let mut surface = MockRenderSurface::new(1024.0, 768.0);
    let scene = window.render(&mut surface);
    assert!(scene.contains_text("VT_SCENE_CELL"));
}

#[test]
fn webview_and_custom_editor_postmessage_and_wry_contract() {
    let rpc = Arc::new(RpcBridge::new());
    let registry = Arc::new(ProviderRegistry::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp));

    bridge.webview_manager.create_panel(
        "p_wv",
        "e2e.webview",
        "E2E Webview",
        WebviewOptions {
            enable_scripts: false,
            local_resource_roots: vec![],
        },
    );
    bridge
        .webview_manager
        .set_html("p_wv", "<h1>Safe</h1><script>alert(1)</script>");
    bridge
        .webview_manager
        .post_message_to_webview("p_wv", json!({ "type": "init", "n": 1 }))
        .unwrap();

    let ctx = RustCodeContext::new();
    let mut window = ctx.create_window().with_language_bridge(bridge.clone());
    window.sync_webviews();

    let wv = window
        .view
        .editor_area
        .webviews
        .get_mut("webview://p_wv")
        .unwrap();
    assert!(!wv.backend.current_html().contains("<script>"));
    assert_eq!(wv.inbound_messages, vec![json!({ "type": "init", "n": 1 })]);

    let mut mock_backend = HeadlessWebviewBackend::with_html("<h1>Safe</h1>");
    mock_backend.inject_outbound_message(json!({ "type": "ack", "ok": true }));
    wv.set_backend(Box::new(mock_backend));
    window.sync_webview_outbound_messages();
    let inbound = bridge.webview_manager.take_inbound_messages("p_wv");
    assert_eq!(inbound, vec![json!({ "type": "ack", "ok": true })]);

    bridge.custom_editor_manager.register_provider(
        "e2e.jsonView",
        WebviewOptions {
            enable_scripts: true,
            local_resource_roots: vec![],
        },
        true,
    );
    window.register_custom_editor_contribution(CustomEditorContribution {
        view_type: "e2e.jsonView".to_string(),
        display_name: "JSON View".to_string(),
        selector: vec![CustomEditorSelector {
            filename_pattern: "*.e2ejson".to_string(),
            ..Default::default()
        }],
        priority: Some("default".to_string()),
    });
    let ce_uri = "file:///ws/data.e2ejson";
    window.open_file(ce_uri, "data.e2ejson", "{}", false);
    let session = bridge
        .custom_editor_manager
        .find_session_by_uri(ce_uri, Some("e2e.jsonView"))
        .unwrap();
    bridge
        .webview_manager
        .set_html(&session.panel_id, "<div>Custom</div>");
    window.sync_webviews();
    assert!(window.view.editor_area.webviews[ce_uri].html.contains("Custom"));

    window.dispatch_event(
        &InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('w'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        )),
        Rect::from_xywh(0.0, 0.0, 1024.0, 768.0),
    );
    assert!(bridge.webview_manager.get_panel(&session.panel_id).unwrap().is_disposed);
    assert!(bridge.custom_editor_manager.get_session(&session.id).unwrap().is_closed);

    #[cfg(feature = "desktop")]
    {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<WryWebviewBackend>();
        let mut wry_backend = WryWebviewBackend::new();
        wry_backend.load_html("<p>Wry Ready</p>");
        wry_backend.post_message(&json!({ "ping": 1 })).unwrap();
        wry_backend.set_bounds(Rect::from_xywh(0.0, 0.0, 640.0, 480.0));
        wry_backend.set_visible(true);
        assert_eq!(wry_backend.current_html(), "<p>Wry Ready</p>");
        let _ = WebviewEditorView::new(
            "wry",
            "wry.view",
            "Wry",
            "<html></html>",
            WebviewOptions::default(),
            None,
        );
    }
}

// ============================================================================
// Chrome Layout, Drag & Drop, Multi-Window & Single-Instance IPC
// ============================================================================

#[test]
fn secondary_sidebar_panel_positions_titlebar_context_menu_zoom_zen() {
    let (ctx, mut win) = create_test_window();
    let ws = TempWorkspace::with_prefix("e2e_chrome");
    let rs_file = ws.write_file("src/app.rs", "fn alpha() {}\nstruct Beta { v: i32 }\n");
    win.open_workspace(ws.path());
    win.open_path(&rs_file, false);

    let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
    let mods_ctrl = Modifiers {
        ctrl: true,
        shift: false,
        alt: false,
        meta: false,
    };

    exec_cmd(&ctx, &mut win, "workbench.action.toggleMenuBar");
    exec_cmd(&ctx, &mut win, "workbench.action.toggleAuxiliaryBar");
    exec_cmd(&ctx, &mut win, "workbench.action.togglePanel");
    exec_cmd(&ctx, &mut win, "workbench.action.positionPanelRight");
    assert!(win.view.layout.title_bar_visible);
    assert!(win.view.layout.secondary_sidebar_visible);
    assert_eq!(win.view.layout.panel_position, PanelPosition::Right);

    let reg = win.view.compute_regions(bounds);
    assert_eq!(reg.title_bar.height(), TitleBarView::HEIGHT);
    assert!(reg.secondary_sidebar.min_x() >= reg.panel.max_x() - 0.1);
    assert!(reg.panel.min_x() >= reg.editor_area.max_x() - 0.1);

    let scene = render_window_scene(&win, 1280.0, 800.0);
    assert!(scene.contains_text("OUTLINE"));
    assert!(scene.contains_text("alpha"));
    assert!(scene.contains_text("Beta"));
    assert!(scene.contains_text("File"));

    let mut menus = HashMap::new();
    menus.insert(
        "editor/context".to_string(),
        vec![MenuContribution {
            command: "ext.customAction".to_string(),
            when: Some("editorTextFocus".to_string()),
            group: Some("navigation@0".to_string()),
            alt: None,
            submenu: None,
        }],
    );
    let mut titles = HashMap::new();
    titles.insert("ext.customAction".to_string(), "Custom Context Action".to_string());
    win.view.context_menu_registry.register_contributions(&menus, &titles);

    let ed_pt = Point::new(reg.editor_area.min_x() + 60.0, reg.editor_area.min_y() + 80.0);
    dispatch(&mut win, &mouse_down(ed_pt, MouseButton::Right), bounds);
    assert!(win.view.context_menu.is_open);
    let menu_scene = render_window_scene(&win, 1280.0, 800.0);
    assert!(menu_scene.contains_text("Custom Context Action"));
    dispatch(&mut win, &key_down(KeyCode::Escape, Modifiers::none()), bounds);
    assert!(!win.view.context_menu.is_open);

    dispatch(&mut win, &key_down(KeyCode::Char('='), mods_ctrl), bounds);
    assert!(win.view.layout.zoom_factor() > 1.0);
    // VS Code: Ctrl+0 focuses the Primary Side Bar; Ctrl+Numpad0 resets zoom.
    dispatch(&mut win, &key_down(KeyCode::Char('0'), mods_ctrl), bounds);
    assert_eq!(win.view.focused_region, FocusedRegion::Sidebar);
    assert!(win.view.layout.zoom_factor() > 1.0);
    win.dispatch_event_with_scan_code(
        &key_down(KeyCode::Char('0'), mods_ctrl),
        Some("Numpad0"),
        bounds,
    );
    assert_eq!(win.view.layout.zoom_factor(), 1.0);

    dispatch(&mut win, &key_down(KeyCode::Char('k'), mods_ctrl), bounds);
    dispatch(&mut win, &key_down(KeyCode::Char('z'), Modifiers::none()), bounds);
    assert!(win.view.layout.zen_mode);
    assert!(win.view.layout.centered_layout.enabled);
    let zen_regions = win.view.compute_regions(bounds);
    let (_, expected_zen_editor, _) = win.view.layout.centered_layout.apply(bounds);
    assert_eq!(zen_regions.editor_area, expected_zen_editor);
    assert_eq!(zen_regions.title_bar, Rect::zero());
    assert_eq!(zen_regions.activity_bar, Rect::zero());
    assert_eq!(zen_regions.sidebar, Rect::zero());
    assert_eq!(zen_regions.secondary_sidebar, Rect::zero());
    assert_eq!(zen_regions.panel, Rect::zero());
    assert_eq!(zen_regions.status_bar, Rect::zero());
    dispatch(&mut win, &key_down(KeyCode::Char('k'), mods_ctrl), bounds);
    dispatch(&mut win, &key_down(KeyCode::Char('z'), Modifiers::none()), bounds);
    assert!(!win.view.layout.zen_mode);
    assert!(win.view.layout.sidebar_visible);
    assert!(win.view.layout.secondary_sidebar_visible);
    assert!(win.view.layout.panel_visible);
    assert!(win.view.layout.title_bar_visible);
}

#[test]
fn tab_dnd_explorer_dnd_and_persistence_roundtrip() {
    let ws = TempWorkspace::with_prefix("e2e_dnd");
    let dir_target = ws.mkdir_all("pkg");
    let f1 = ws.write_file("one.rs", "pub fn one() {}\n");
    let f2 = ws.write_file("two.rs", "pub fn two() {}\n");

    let (ctx, mut win) = create_test_window();
    let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
    win = win.with_storage_backend(Arc::clone(&storage));
    win.open_workspace(ws.path());
    win.open_path(&f1, false);
    win.open_path(&f2, false);

    let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
    let ed_bounds = win.view.compute_regions(bounds).editor_area;
    let font = FontMetrics::default_monospace();
    let rects = win.view.editor_area.tab_rects_for_group(0, ed_bounds, &font);
    let start = Point::new(rects[0].1.min_x() + 15.0, rects[0].1.min_y() + 15.0);
    let right_split = Point::new(ed_bounds.max_x() - 25.0, ed_bounds.min_y() + 200.0);
    dispatch(&mut win, &mouse_down(start, MouseButton::Left), bounds);
    dispatch(&mut win, &mouse_move(right_split), bounds);
    dispatch(&mut win, &mouse_up(right_split, MouseButton::Left), bounds);
    assert_eq!(win.view.editor_area.model.groups.len(), 2);

    let moved = win.view.explorer.move_entry(&f1, &dir_target).unwrap();
    assert_eq!(moved, dir_target.join("one.rs"));
    assert!(moved.exists());

    win.view.layout.mutate(|l| {
        l.toggle_secondary_sidebar();
        l.set_panel_position(PanelPosition::Left);
        l.panel_visible = true;
        l.panel_width = 315.0;
        l.toggle_title_bar();
        l.zoom_in();
    });
    save_workbench_state(&win).unwrap();

    let mut win2 = ctx.create_window().with_storage_backend(storage);
    win2.open_workspace(ws.path());
    assert!(restore_workbench_state(&mut win2, Some(ws.path())).unwrap());
    assert!(win2.view.layout.secondary_sidebar_visible);
    assert_eq!(win2.view.layout.panel_position, PanelPosition::Left);
    assert_eq!(win2.view.layout.panel_width, 315.0);
    assert!(win2.view.layout.title_bar_visible);
    assert_eq!(win2.view.layout.zoom_level, 1.0);
}

#[test]
fn multi_window_cli_and_single_instance_ipc() {
    let ws = TempWorkspace::with_prefix("e2e_ipc");
    let opts = match parse_cli_args(["--new-window", "--reuse-window", "main.rs"]).unwrap() {
        CliAction::Run(o) => o,
        other => panic!("unexpected cli action: {other:?}"),
    };
    assert!(opts.new_window);
    assert!(opts.reuse_window);
    assert_eq!(opts.startup_mode(true), StartupMode::Desktop);

    let zero = match parse_cli_args::<[&str; 0], &str>([]).unwrap() {
        CliAction::Run(o) => o,
        other => panic!("unexpected cli action: {other:?}"),
    };
    assert_eq!(zero.startup_mode(true), StartupMode::Desktop);

    let mut mgr = WindowManager::new();
    let root_a = ws.mkdir_all("proj_a");
    let id1 = mgr.register_window(vec![root_a.clone()]);
    let routed = mgr.route_request(OpenRequest {
        paths: vec![root_a.join("src/lib.rs")],
        goto: Vec::new(),
        new_window: false,
        reuse_window: false,
    });
    assert!(matches!(
        routed,
        WindowRouteDecision::OpenInExisting { window_id, .. } if window_id == id1
    ));

    let ipc_dir = ws.mkdir_all("ipc");
    let initial = OpenRequest::from_cli(&CliOptions::default());
    let server = match SingleInstanceIpc::try_bind_or_forward(&ipc_dir, &initial, None).unwrap() {
        SingleInstanceBind::Leader(s) => s,
        SingleInstanceBind::Forwarded => panic!("expected leader"),
    };
    let forward_req = OpenRequest {
        paths: vec![PathBuf::from("forwarded.rs")],
        goto: Vec::new(),
        new_window: true,
        reuse_window: false,
    };
    assert!(matches!(
        SingleInstanceIpc::try_bind_or_forward(&ipc_dir, &forward_req, None).unwrap(),
        SingleInstanceBind::Forwarded
    ));
    let drained = server.drain_requests();
    assert_eq!(drained, vec![forward_req.with_absolute_paths()]);
    drop(server);
}

#[test]
fn adversarial_explorer_cycle_guard_nan_bounds_and_zen_zoom_churn() {
    let ws = TempWorkspace::with_prefix("e2e_guards");
    let folder = ws.mkdir_all("parent");
    let nested = ws.mkdir_all("parent/child/grandchild");
    let file_a = ws.write_file("parent/a.txt", "hello");

    let (ctx, mut win) = create_test_window();
    win.open_workspace(ws.path());

    assert!(win.view.explorer.move_entry(&folder, &folder).is_err());
    assert!(win.view.explorer.move_entry(&folder, &nested).is_err());
    assert!(win.view.explorer.move_entry(&file_a, &folder).is_err());

    let zero_rect = Rect::zero();
    let nan_rect = Rect::from_xywh(f32::NAN, 0.0, f32::INFINITY, 600.0);
    dispatch(
        &mut win,
        &mouse_down(Point::new(f32::NAN, f32::NEG_INFINITY), MouseButton::Left),
        zero_rect,
    );
    dispatch(
        &mut win,
        &mouse_move(Point::new(f32::INFINITY, 200.0)),
        nan_rect,
    );
    dispatch(
        &mut win,
        &mouse_up(Point::new(10.0, 10.0), MouseButton::Left),
        zero_rect,
    );

    let initial_sb = win.view.layout.sidebar_visible;
    exec_cmd(&ctx, &mut win, "workbench.action.toggleAuxiliaryBar");
    exec_cmd(&ctx, &mut win, "workbench.action.toggleMenuBar");
    for _ in 0..20 {
        exec_cmd(&ctx, &mut win, "workbench.action.zoomIn");
        exec_cmd(&ctx, &mut win, "workbench.action.positionPanelLeft");
        exec_cmd(&ctx, &mut win, "workbench.action.toggleZenMode");
        exec_cmd(&ctx, &mut win, "workbench.action.toggleZenMode");
        exec_cmd(&ctx, &mut win, "workbench.action.positionPanelRight");
    }
    exec_cmd(&ctx, &mut win, "workbench.action.zoomReset");
    assert_eq!(win.view.layout.sidebar_visible, initial_sb);
    assert!(win.view.layout.secondary_sidebar_visible);
    assert!(win.view.layout.title_bar_visible);
    assert_eq!(win.view.layout.zoom_level, 0.0);
    let _ = render_window_scene(&win, 1280.0, 800.0);
}
