//! Extension Host RPC, `commands.*`, `window.*`, `workspace.*`, `env.*`, `extensions.*`,
//! `fs.*`, `process.*`, Node compat polyfills, VFS/SecretStorage/WebviewView/LogOutput,
//! contribution points, and OSC 633 shell integration E2E tests.

use rustcode_app::RustCodeContext;
use rustcode_base::context_key::ContextKeyService;
use rustcode_e2e::{create_bridge_with_root, repo_root, run_node_script, E2eWindow, TempWorkspace};
use rustcode_ext_host::manifest::{
    JsonValidationRegistry, MenuContribution, SubmenuContribution, ViewWelcomeContribution,
};
use rustcode_ext_host::output::{ExtHostOutputManager, ExtLogLevel};
use rustcode_ext_host::provider::{
    DiagnosticCollectionManager, TreeItemCheckbox, TreeItemCollapsibleState, TreeViewOptionsMeta,
};
use rustcode_ext_host::tasks::{
    ExtHostTaskManager, ExtTaskEvent, ProblemMatcherContribution, ProblemMatcherRegistry,
    ProblemPattern, ProblemPatternSpec,
};
use rustcode_ext_host::webview::ExtHostWebviewViewManager;
use rustcode_ext_host::{
    ExtHostEnvManager, ExtHostSecretManager, ExtHostVfsManager, ExtHostWindowManager,
    ExtPromptKind, ExtensionLoader, LanguageFeatureBridge, NotificationSeverity, ProviderRegistry,
    ProviderType, RpcBridge, RpcMessage,
};
use rustcode_platform::configuration::ConfigurationTarget;
use rustcode_platform::fs::{
    file_uri_to_path, is_file_uri, path_starts_with, path_strip_prefix, path_to_file_uri,
    paths_equivalent, strip_windows_verbatim_prefix, FileSystemService,
};
use rustcode_platform::keybindings::Modifiers;
use rustcode_platform::render::KeyCode;
use rustcode_platform::theme::ThemeService;
use rustcode_protocols::lsp::{DiagnosticSeverity, LspClientManager};
use rustcode_terminal::shell_integration::{Osc633Parser, ShellIntegrationEvent};
use rustcode_terminal::TerminalInstance;
use rustcode_workbench::context_menu::ContextMenuRegistry;
use rustcode_workbench::explorer::{
    ContributedTreeNode, ContributedViewDescriptor, ContributedViewState,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ============================================================================
// Rust <-> JS RPC Transport
// ============================================================================

#[test]
fn rpc_message_json_roundtrip_request_response_notification() {
    let req = RpcMessage::Request {
        id: 7,
        method: "workspace.getConfiguration".to_string(),
        params: json!({ "section": "editor" }),
    };
    let req_json = req.to_json().expect("request to_json");
    assert_eq!(RpcMessage::from_json(&req_json).expect("from_json"), req);

    let resp = RpcMessage::Response {
        id: 7,
        result: Some(json!({ "fontSize": 14 })),
        error: None,
    };
    let resp_json = resp.to_json().expect("response to_json");
    assert_eq!(RpcMessage::from_json(&resp_json).expect("from_json"), resp);

    let notif = RpcMessage::Notification {
        channel: "workspace.onDidChangeConfiguration".to_string(),
        data: json!({ "affectedKeys": ["editor.fontSize"] }),
    };
    let notif_json = notif.to_json().expect("notification to_json");
    assert_eq!(
        RpcMessage::from_json(&notif_json).expect("from_json"),
        notif
    );
}

#[test]
fn rpc_message_msgpack_binary_roundtrip_preserves_unicode_and_nested_params() {
    let msg = RpcMessage::Request {
        id: 101,
        method: "window.showInformationMessage".to_string(),
        params: json!({
            "message": "café 🚀 rustcode",
            "items": [{ "title": "Save" }, { "title": "Cancel" }]
        }),
    };
    let bytes = msg.to_msgpack().expect("to_msgpack");
    let decoded = RpcMessage::from_msgpack(&bytes).expect("from_msgpack");
    assert_eq!(decoded, msg);
}

#[tokio::test]
async fn rpc_bridge_concurrent_requests_correlate_out_of_order_responses() {
    let rpc = RpcBridge::new();
    let (req1, rx1) = rpc.create_request("m1", json!({ "n": 1 }));
    let (req2, rx2) = rpc.create_request("m2", json!({ "n": 2 }));
    assert_eq!(rpc.pending_count(), 2);

    let id1 = match req1 {
        RpcMessage::Request { id, .. } => id,
        _ => panic!("expected request"),
    };
    let id2 = match req2 {
        RpcMessage::Request { id, .. } => id,
        _ => panic!("expected request"),
    };

    assert!(rpc.handle_incoming_response(id2, Some(json!("second")), None));
    assert!(rpc.handle_incoming_response(id1, Some(json!("first")), None));
    assert_eq!(rpc.pending_count(), 0);
    assert_eq!(rx1.await.unwrap().unwrap(), json!("first"));
    assert_eq!(rx2.await.unwrap().unwrap(), json!("second"));
}

#[test]
fn rpc_bridge_notification_does_not_increment_pending_count() {
    let rpc = RpcBridge::new();
    let msg = rpc.create_notification("extensions.onDidChange", json!([]));
    assert_eq!(rpc.pending_count(), 0);
    assert!(matches!(msg, RpcMessage::Notification { .. }));
}

#[test]
fn js_ext_host_rpc_roundtrip_via_node_subprocess() {
    let root = repo_root();
    let script = r#"
const assert = require('assert/strict');
const calls = [];
globalThis.Deno = {
  core: {
    ops: {
      op_rpc_call: async (method, raw) => {
        calls.push({ method, params: JSON.parse(raw) });
        if (method === 'env.clipboardRead') return JSON.stringify('ok-clip');
        return JSON.stringify(null);
      },
      op_rpc_call_sync: (method) => {
        if (method === 'extensions.getAll') return JSON.stringify([]);
        return JSON.stringify({});
      }
    }
  }
};
const rpc = require('./ext-host-js/rpc-bridge.js');
const vscode = require('./ext-host-js/vscode-api/index.js');
(async () => {
  const disp = vscode.commands.registerCommand('node.ping', (x) => `pong:${x}`);
  const out = await rpc.handleIncomingRequest('commands.executeCommand', { command: 'node.ping', args: [7] });
  assert.equal(out, 'pong:7');
  assert.equal(await vscode.env.clipboard.readText(), 'ok-clip');
  disp.dispose();
  console.log('NODE_RPC_OK');
})();
"#;
    let output = run_node_script(script, &root);
    assert!(
        output.status.success(),
        "node script failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("NODE_RPC_OK"));
}

// ============================================================================
// RPC Error Propagation
// ============================================================================

#[tokio::test]
async fn rpc_fs_read_file_returns_content_on_success() {
    let ws = TempWorkspace::new();
    ws.write_file("hello.txt", "hello rustcode");
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("fs.readFile", &json!({ "path": "hello.txt", "encoding": "utf8" }))
        .await;
    assert_eq!(res, Some(json!("hello rustcode")));
}

#[tokio::test]
async fn rpc_fs_missing_file_returns_structured_enoent_error() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("fs.readFile", &json!({ "path": "does_not_exist.txt" }))
        .await
        .expect("structured { error } required");
    assert_eq!(res["error"]["code"], json!("ENOENT"));
    assert!(res["error"]["message"].as_str().is_some_and(|m| !m.is_empty()));
}

#[tokio::test]
async fn rpc_commands_unknown_returns_structured_error() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "commands.executeCommand",
            &json!({ "command": "no.such.command", "args": [] }),
        )
        .await
        .expect("structured { error } for unknown command");
    assert!(res.get("error").is_some());
    assert!(res["error"]["message"].as_str().is_some_and(|s| !s.is_empty()));
}

#[tokio::test]
async fn rpc_env_clipboard_write_missing_value_returns_structured_error() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("env.clipboardWrite", &json!({}))
        .await
        .expect("structured { error } on missing clipboard value");
    assert!(res.get("error").is_some());
    assert!(res["error"]["code"].as_str().is_some());
}

#[tokio::test]
async fn rpc_extensions_missing_id_returns_structured_error() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("extensions.getExtension", &json!({}))
        .await
        .expect("structured { error } on missing extension id");
    assert!(res.get("error").is_some());
}

// ============================================================================
// RustCodeContext & WorkbenchWindow Bridge Wiring
// ============================================================================

#[test]
fn create_window_attaches_language_bridge_with_shared_services() {
    let app = RustCodeContext::new();
    let window = app.create_window();
    let bridge = window
        .language_bridge
        .as_ref()
        .expect("create_window() must attach language_bridge");

    app.config
        .update("editor.fontSize", json!(20), ConfigurationTarget::User)
        .expect("config update");
    assert_eq!(
        bridge.configuration_service().get::<i64>("editor.fontSize"),
        Some(20)
    );

    let mut disp = app
        .commands
        .register("e2e.sharedCmd", |_| Ok(json!({ "shared": true })));
    assert!(bridge.command_registry().has_command("e2e.sharedCmd"));
    disp.dispose();
}

#[test]
fn create_window_hydrates_extensions_from_context_loader() {
    let mut app = RustCodeContext::new();
    let sample_dir = repo_root().join("resources/sample-extensions/hello-world");
    app.ext_loader
        .load_from_dir(&sample_dir)
        .expect("load sample hello-world extension");

    let window = app.create_window();
    let bridge = window
        .language_bridge
        .as_ref()
        .expect("create_window must attach language_bridge");
    let loaded = bridge.env_manager().list_extensions();
    assert!(loaded
        .iter()
        .any(|e| e.id.eq_ignore_ascii_case("rustcode.sample-hello-world")));
}

#[tokio::test]
async fn window_document_lifecycle_open_edit_close_syncs_bridge() {
    let ws = TempWorkspace::new();
    let file_path = ws.write_file("main.rs", "fn main() {}\n");
    let uri = path_to_file_uri(&file_path);

    let mut win = E2eWindow::with_temp_workspace(&ws);
    assert!(win.window.language_bridge.is_some());

    win.open_file_from_disk("main.rs");
    win.type_text("// edited\n");
    let _ = win.render();

    let bridge = win.window.language_bridge.as_ref().unwrap().clone();
    let opened = bridge
        .handle_rpc_message("workspace.openTextDocument", &json!({ "uri": uri }))
        .await
        .expect("openTextDocument should return document snapshot");
    let text = opened["text"].as_str().unwrap_or("");
    assert!(text.contains("// edited"));

    win.dispatch_ctrl_char('w');
    let _ = win.render();
}

#[test]
fn rustcode_context_sync_helpers_do_not_panic_and_render_scene() {
    let mut win = E2eWindow::new();
    win.window.sync_output_channels();
    win.window.sync_ext_terminals();
    win.window.sync_custom_editors();
    win.window.sync_webviews();
    let scene = win.render();
    assert!(scene.contains_text("EXPLORER") && !scene.glyph_runs().is_empty());
}

// ============================================================================
// Bidirectional commands.* Routing
// ============================================================================

#[test]
fn builtin_toggle_sidebar_via_command_registry_mutates_window_layout() {
    let mut win = E2eWindow::new();
    let initial = win.window.view.layout.sidebar_visible;

    let res = win
        .app
        .commands
        .execute("workbench.action.toggleSidebar", None)
        .expect("toggleSidebar command registered");
    assert!(res.is_object());
    let _ = win.render();

    assert_ne!(win.window.view.layout.sidebar_visible, initial);
}

#[test]
fn builtin_toggle_panel_and_open_settings_via_command_registry_mutate_window() {
    let mut win = E2eWindow::new();
    let initial_panel = win.window.view.layout.panel_visible;

    win.app
        .commands
        .execute("workbench.action.togglePanel", None)
        .expect("togglePanel");
    win.app
        .commands
        .execute("workbench.action.openSettings", None)
        .expect("openSettings");
    let scene = win.render();

    assert_ne!(win.window.view.layout.panel_visible, initial_panel);
    assert!(scene.contains_text("Settings"));
}

#[tokio::test]
async fn js_command_registration_and_request_execute_command_roundtrip() {
    let ws = TempWorkspace::new();
    let (bridge, rpc) = create_bridge_with_root(ws.path());

    let reg = bridge
        .handle_rpc_message(
            "commands.registerCommand",
            &json!({ "command": "ext.greet" }),
        )
        .await
        .expect("registerCommand");
    assert_eq!(reg["registered"], json!(true));

    let bridge_clone = Arc::clone(&bridge);
    let task = tokio::spawn(async move {
        bridge_clone
            .request_execute_command("ext.greet", vec![json!("RustCode")])
            .await
    });

    tokio::task::yield_now().await;
    assert_eq!(rpc.pending_count(), 1);
    assert!(rpc.handle_incoming_response(1, Some(json!("Hello, RustCode!")), None));

    let result = task.await.unwrap().expect("request_execute_command");
    assert_eq!(result, json!("Hello, RustCode!"));
}

#[tokio::test]
async fn commands_execute_command_rpc_invokes_rust_command_and_returns_result() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());
    let _disp = bridge.command_registry().register("rust.sum", |args| {
        let arr = args
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let sum: i64 = arr.iter().filter_map(|x| x.as_i64()).sum();
        Ok(json!(sum))
    });

    let res = bridge
        .handle_rpc_message(
            "commands.executeCommand",
            &json!({ "command": "rust.sum", "args": [10, 15, 17] }),
        )
        .await;
    assert_eq!(res, Some(json!(42)));
}

#[tokio::test]
async fn commands_get_commands_filters_internal_underscore_commands() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());
    let _d1 = bridge
        .command_registry()
        .register("public.action", |_| Ok(json!(true)));
    let _d2 = bridge
        .command_registry()
        .register("_internal.hidden", |_| Ok(json!(true)));

    let all = bridge
        .handle_rpc_message("commands.getCommands", &json!({ "filterInternal": false }))
        .await
        .unwrap();
    let filtered = bridge
        .handle_rpc_message("commands.getCommands", &json!({ "filterInternal": true }))
        .await
        .unwrap();

    let all_arr = all.as_array().unwrap();
    let filt_arr = filtered.as_array().unwrap();
    assert!(all_arr.iter().any(|v| v == "_internal.hidden"));
    assert!(!filt_arr.iter().any(|v| v == "_internal.hidden"));
    assert!(filt_arr.iter().any(|v| v == "public.action"));
}

// ============================================================================
// window.* Prompts, Editors & TreeDataProvider
// ============================================================================

#[tokio::test]
async fn window_show_messages_record_severity_and_resolve_chosen_action() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());
    bridge
        .window_manager()
        .set_notification_responder(|notif| Some(json!(notif.items[0].title)));

    let info = bridge
        .handle_rpc_message(
            "window.showInformationMessage",
            &json!({ "message": "Info msg", "items": ["Ack"] }),
        )
        .await;
    assert_eq!(info, Some(json!("Ack")));

    let warn = bridge
        .handle_rpc_message(
            "window.showWarningMessage",
            &json!({ "message": "Warn msg", "items": ["Fix"] }),
        )
        .await;
    assert_eq!(warn, Some(json!("Fix")));

    let err = bridge
        .handle_rpc_message(
            "window.showErrorMessage",
            &json!({ "message": "Err msg", "items": ["Retry"] }),
        )
        .await;
    assert_eq!(err, Some(json!("Retry")));

    let all = bridge.window_manager().list_notifications();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].severity, NotificationSeverity::Info);
    assert_eq!(all[1].severity, NotificationSeverity::Warning);
    assert_eq!(all[2].severity, NotificationSeverity::Error);
}

#[tokio::test]
async fn window_show_quick_pick_single_and_multi_select() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());
    bridge
        .window_manager()
        .set_prompt_responder(|prompt| match &prompt.kind {
            ExtPromptKind::QuickPick { can_pick_many, .. } => {
                if *can_pick_many {
                    Some(json!(["A", "C"]))
                } else {
                    Some(json!("B"))
                }
            }
            _ => None,
        });

    let single = bridge
        .handle_rpc_message(
            "window.showQuickPick",
            &json!({ "items": ["A", "B", "C"], "options": {} }),
        )
        .await
        .unwrap();
    assert_eq!(single["label"], json!("B"));

    let multi = bridge
        .handle_rpc_message(
            "window.showQuickPick",
            &json!({ "items": ["A", "B", "C"], "options": { "canPickMany": true } }),
        )
        .await
        .unwrap();
    let arr = multi.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["label"], json!("A"));
    assert_eq!(arr[1]["label"], json!("C"));
}

#[tokio::test]
async fn window_show_input_box_distinguishes_empty_string_from_cancel() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    bridge
        .window_manager()
        .set_prompt_responder(|_| Some(json!("")));
    let empty_ok = bridge
        .handle_rpc_message(
            "window.showInputBox",
            &json!({ "options": { "prompt": "Filter" } }),
        )
        .await;
    assert_eq!(empty_ok, Some(json!("")));

    bridge.window_manager().set_prompt_responder(|_| None);
    let cancelled = bridge
        .handle_rpc_message(
            "window.showInputBox",
            &json!({ "options": { "prompt": "Filter" } }),
        )
        .await;
    assert_eq!(cancelled, Some(Value::Null));
}

#[tokio::test]
async fn tree_data_provider_and_alias_register_and_fetch_children() {
    let ws = TempWorkspace::new();
    let (bridge, rpc) = create_bridge_with_root(ws.path());

    let r1 = bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeDataProvider", "id": "view.one" }),
        )
        .await;
    assert_eq!(r1.unwrap()["registered"], json!(true));

    let r2 = bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeData", "id": "view.two" }),
        )
        .await;
    assert_eq!(r2.unwrap()["registered"], json!(true));
    assert!(bridge
        .provider_registry
        .has_provider_with_id(ProviderType::TreeData, "view.one"));
    assert!(bridge
        .provider_registry
        .has_provider_with_id(ProviderType::TreeData, "view.two"));

    let b = Arc::clone(&bridge);
    let task = tokio::spawn(async move { b.request_tree_children("view.one", None).await });
    tokio::task::yield_now().await;
    assert!(rpc.handle_incoming_response(
        1,
        Some(json!([{ "id": "root", "label": "src", "collapsibleState": 1 }])),
        None
    ));
    let items = task.await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].label, "src");
}

#[tokio::test]
async fn window_show_text_document_rpc_opens_and_returns_editor_state() {
    let ws = TempWorkspace::new();
    let file_path = ws.write_file("hello.rs", "fn hello() {}\n");
    let uri = path_to_file_uri(&file_path);
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("window.showTextDocument", &json!({ "uri": uri }))
        .await
        .expect("window.showTextDocument RPC handler");
    assert_eq!(res["document"]["languageId"], json!("rust"));
    assert!(res["document"]["text"]
        .as_str()
        .is_some_and(|t| t.contains("fn hello")));
}

// ============================================================================
// workspace.* Hydration, Config & Events
// ============================================================================

#[tokio::test]
async fn workspace_get_configuration_and_inspect_across_scopes() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());
    bridge
        .configuration_service()
        .update("editor.tabSize", json!(2), ConfigurationTarget::Workspace)
        .unwrap();

    let cfg = bridge
        .handle_rpc_message("workspace.getConfiguration", &json!({ "section": "editor" }))
        .await
        .unwrap();
    assert_eq!(cfg["tabSize"], json!(2));

    let inspect = bridge
        .handle_rpc_message(
            "workspace.inspectConfiguration",
            &json!({ "key": "editor.tabSize" }),
        )
        .await
        .unwrap();
    assert_eq!(inspect["defaultValue"], json!(4));
    assert_eq!(inspect["workspaceValue"], json!(2));
}

#[tokio::test]
async fn workspace_update_configuration_mutates_service_and_fires_event() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_clone = Arc::clone(&seen);
    let mut disp = bridge
        .configuration_service()
        .on_did_change
        .event()
        .attach(move |ev| {
            seen_clone.lock().unwrap().extend(ev.affected_keys.clone());
        });

    let res = bridge
        .handle_rpc_message(
            "workspace.updateConfiguration",
            &json!({ "key": "editor.minimap.enabled", "value": false, "target": 1 }),
        )
        .await
        .unwrap();
    assert_eq!(res["updated"], json!(true));
    assert_eq!(
        bridge
            .configuration_service()
            .get::<bool>("editor.minimap.enabled"),
        Some(false)
    );
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .any(|k| k == "editor.minimap.enabled"));
    disp.dispose();
}

#[tokio::test]
async fn workspace_open_text_document_disk_crlf_and_untitled() {
    let ws = TempWorkspace::new();
    let file_path = ws.write_file("crlf.rs", "line1\r\nline2\r\n");
    let uri = path_to_file_uri(&file_path);
    let (bridge, _) = create_bridge_with_root(ws.path());

    let disk_doc = bridge
        .handle_rpc_message("workspace.openTextDocument", &json!({ "uri": uri }))
        .await
        .unwrap();
    assert_eq!(disk_doc["languageId"], json!("rust"));
    assert_eq!(disk_doc["eol"], json!(2));
    assert_eq!(disk_doc["lineCount"], json!(3));

    let untitled = bridge
        .handle_rpc_message(
            "workspace.openTextDocument",
            &json!({ "language": "json", "content": "{}" }),
        )
        .await
        .unwrap();
    assert_eq!(untitled["isUntitled"], json!(true));
    assert_eq!(untitled["languageId"], json!("json"));
    assert_eq!(untitled["text"], json!("{}"));
}

#[tokio::test]
async fn workspace_open_text_document_registers_doc_in_open_documents() {
    let ws = TempWorkspace::new();
    let file_path = ws.write_file("tracked.txt", "v1");
    let uri = path_to_file_uri(&file_path);
    let (bridge, _) = create_bridge_with_root(ws.path());

    let first = bridge
        .handle_rpc_message("workspace.openTextDocument", &json!({ "uri": uri }))
        .await
        .unwrap();
    assert_eq!(first["text"], json!("v1"));

    std::fs::write(&file_path, "disk-overwrite").unwrap();
    let second = bridge
        .handle_rpc_message("workspace.openTextDocument", &json!({ "uri": uri }))
        .await
        .unwrap();
    assert_eq!(second["text"], json!("v1"));
}

#[tokio::test]
async fn workspace_get_workspace_folders_rpc_returns_hydrated_folders() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("workspace.getWorkspaceFolders", &json!({}))
        .await
        .expect("workspace.getWorkspaceFolders RPC handler");
    assert!(res.is_array());
}

// ============================================================================
// env.* & extensions.* Backends
// ============================================================================

#[tokio::test]
async fn env_clipboard_write_and_read_roundtrip_unicode() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let wr = bridge
        .handle_rpc_message("env.clipboardWrite", &json!({ "value": "RustCode 📋 café" }))
        .await
        .unwrap();
    assert_eq!(wr["written"], json!(true));

    let rd = bridge
        .handle_rpc_message("env.clipboardRead", &json!({}))
        .await
        .unwrap();
    assert_eq!(rd, json!("RustCode 📋 café"));
}

#[tokio::test]
async fn env_open_external_accepts_allowlisted_schemes() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    for uri in [
        "https://rustcode.dev/docs",
        "http://localhost:3000",
        "mailto:dev@rustcode.dev",
        "file:///workspace/README.md",
        "vscode://settings/editor.fontSize",
        "rustcode://open/sample",
    ] {
        let ok = bridge
            .handle_rpc_message("env.openExternal", &json!({ "uri": uri }))
            .await
            .unwrap();
        assert_eq!(ok, json!(true), "expected valid URI allowed: {uri}");
    }
    assert_eq!(bridge.env_manager().opened_external_uris().len(), 6);
}

#[tokio::test]
async fn extensions_activate_syncs_extension_loader_and_case_insensitive_lookup() {
    let sample_dir = repo_root().join("resources/sample-extensions/hello-world");
    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&sample_dir).unwrap();

    let registry = Arc::new(ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry, rpc, lsp).with_extension_loader(&loader);

    let ext = bridge
        .handle_rpc_message(
            "extensions.getExtension",
            &json!({ "id": "RUSTCODE.SAMPLE-HELLO-WORLD" }),
        )
        .await
        .unwrap();
    assert_eq!(ext["id"], json!("rustcode.sample-hello-world"));
    assert_eq!(ext["isActive"], json!(false));

    let act = bridge
        .handle_rpc_message(
            "extensions.activate",
            &json!({ "id": "rustcode.sample-hello-world" }),
        )
        .await
        .unwrap();
    assert_eq!(act["activated"], json!(true));

    let all = bridge
        .handle_rpc_message("extensions.getAll", &json!({}))
        .await
        .unwrap();
    assert_eq!(all[0]["isActive"], json!(true));
}

#[tokio::test]
async fn env_get_environment_rpc_returns_cross_platform_metadata() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let env_info = bridge
        .handle_rpc_message("env.getEnvironment", &json!({}))
        .await
        .expect("env.getEnvironment RPC handler");
    assert!(env_info["appRoot"]
        .as_str()
        .is_some_and(|s| !s.is_empty() && s != "/rustcode"));
    assert!(env_info["shell"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(env_info["uriScheme"], json!("rustcode"));
}

#[test]
fn env_manager_hydrate_from_loader_populates_snapshots_and_events() {
    let sample_dir = repo_root().join("resources/sample-extensions/hello-world");
    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&sample_dir).unwrap();

    let mgr = ExtHostEnvManager::new();
    mgr.hydrate_from_loader(&loader);
    assert_eq!(mgr.list_extensions().len(), 1);
    assert!(!mgr.take_pending_events().is_empty());
}

// ============================================================================
// fs.* RPC & Platform FS Helpers
// ============================================================================

#[test]
fn platform_fs_uri_and_path_helpers_cross_platform_roundtrip() {
    let ws = TempWorkspace::new();
    let file = ws.write_file("sub/file with space.rs", "fn x() {}");
    let uri = path_to_file_uri(&file);
    assert!(is_file_uri(&uri));
    let decoded = file_uri_to_path(&uri);
    assert!(paths_equivalent(&decoded, &file));
    assert!(path_starts_with(&file, ws.path()));
    let rel = path_strip_prefix(&file, ws.path()).expect("strip_prefix");
    assert_eq!(rel, PathBuf::from("sub").join("file with space.rs"));
    let _ = strip_windows_verbatim_prefix(file);
}

#[tokio::test]
async fn fs_rpc_write_read_stat_unlink_and_change_event() {
    let ws = TempWorkspace::new();

    let fs_svc = FileSystemService::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_cl = Arc::clone(&events);
    let mut disp = fs_svc.on_did_change.event().attach(move |ev| {
        events_cl.lock().unwrap().push(ev.path.clone());
    });
    let bridge = LanguageFeatureBridge::new(
        Arc::new(ProviderRegistry::new()),
        Arc::new(RpcBridge::new()),
        Arc::new(LspClientManager::new()),
    )
    .with_file_system_service(Arc::new(fs_svc))
    .with_fs_root(ws.path());

    let wr = bridge
        .handle_fs_rpc("fs.writeFile", &json!({ "path": "a.txt", "data": "abc" }))
        .await
        .unwrap();
    assert_eq!(wr["written"], json!(true));
    assert!(!events.lock().unwrap().is_empty());

    let rd = bridge
        .handle_fs_rpc("fs.readFile", &json!({ "path": "a.txt", "encoding": "utf8" }))
        .await
        .unwrap();
    assert_eq!(rd, json!("abc"));

    let st = bridge
        .handle_fs_rpc("fs.stat", &json!({ "path": "a.txt" }))
        .await
        .unwrap();
    assert_eq!(st["isFile"], json!(true));
    assert_eq!(st["size"], json!(3));

    bridge
        .handle_fs_rpc("fs.unlink", &json!({ "path": "a.txt" }))
        .await
        .unwrap();
    assert!(!ws.exists("a.txt"));
    disp.dispose();
}

#[tokio::test]
async fn fs_rpc_readdir_supports_with_file_types_dirents() {
    let ws = TempWorkspace::new();
    ws.write_file("dir/sub/inner.txt", "hi");
    ws.write_file("dir/root.txt", "hello");
    let (bridge, _) = create_bridge_with_root(ws.path());

    let entries = bridge
        .handle_fs_rpc(
            "fs.readdir",
            &json!({ "path": "dir", "withFileTypes": true }),
        )
        .await
        .unwrap();
    let arr = entries.as_array().expect("expected array");
    assert_eq!(arr.len(), 2);
    assert!(arr
        .iter()
        .any(|e| e["name"] == "sub" && e["isDirectory"] == true));
}

#[tokio::test]
async fn fs_rpc_mkdir_recursive_creates_nested_directories() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    bridge
        .handle_fs_rpc(
            "fs.mkdir",
            &json!({ "path": "nested/deep/dir", "options": { "recursive": true } }),
        )
        .await
        .unwrap();
    assert!(ws.path().join("nested").join("deep").join("dir").is_dir());
}

#[tokio::test]
async fn fs_rpc_binary_write_and_read_roundtrip() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let payload = [0u8, 1, 2, 127, 255];
    bridge
        .handle_fs_rpc("fs.writeFile", &json!({ "path": "bin.dat", "data": payload }))
        .await
        .unwrap();
    let read_back = bridge
        .handle_fs_rpc("fs.readFile", &json!({ "path": "bin.dat", "encoding": null }))
        .await
        .unwrap();
    assert_eq!(read_back, json!([0, 1, 2, 127, 255]));
}

// ============================================================================
// Node Compat Polyfills & Process RPCs
// ============================================================================

#[tokio::test]
async fn env_get_os_info_rpc_returns_valid_host_metadata() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let info = bridge
        .handle_rpc_message("env.getOsInfo", &json!({}))
        .await
        .expect("env.getOsInfo RPC handler");
    assert!(info["platform"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(info["arch"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(info["homedir"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(info["tmpdir"].as_str().is_some_and(|s| !s.is_empty()));
    let expected_eol = if cfg!(windows) { "\r\n" } else { "\n" };
    assert_eq!(info["eol"], json!(expected_eol));
}

#[tokio::test]
async fn process_exec_rpc_runs_cross_platform_command_and_captures_stdout() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "process.exec",
            &json!({ "command": "node -e \"console.log('e2e-exec-ok')\"", "cwd": ws.path() }),
        )
        .await
        .expect("process.exec RPC handler");
    assert_eq!(res["exitCode"], json!(0));
    assert!(res["stdout"]
        .as_str()
        .is_some_and(|s| s.contains("e2e-exec-ok")));
}

#[tokio::test]
async fn process_spawn_rpc_runs_with_args_and_env() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "process.spawn",
            &json!({
                "command": "node",
                "args": ["-e", "console.log(process.env.E2E_VAR)"],
                "cwd": ws.path(),
                "env": { "E2E_VAR": "spawn-env-42" }
            }),
        )
        .await
        .expect("process.spawn RPC handler");
    assert_eq!(res["exitCode"], json!(0));
    assert!(res["stdout"]
        .as_str()
        .is_some_and(|s| s.contains("spawn-env-42")));
}

#[tokio::test]
async fn process_spawn_sync_rpc_returns_status_and_stdout() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "process.spawnSync",
            &json!({
                "command": "node",
                "args": ["-e", "process.stdout.write('sync-ok')"],
                "cwd": ws.path()
            }),
        )
        .await
        .expect("process.spawnSync RPC handler");
    assert_eq!(res["status"], json!(0));
    assert_eq!(res["stdout"], json!("sync-ok"));
}

/// Verifies all 9 `ext-host-js/node-compat/*.js` modules exist on disk and load cleanly in Node.
#[test]
fn node_compat_all_nine_modules_exist_and_load_in_node() {
    let root = repo_root();
    let modules = [
        "events",
        "fs",
        "path",
        "buffer",
        "url",
        "util",
        "os",
        "crypto",
        "child_process",
    ];
    for name in modules {
        let p = root
            .join("ext-host-js/node-compat")
            .join(format!("{name}.js"));
        assert!(p.is_file(), "missing node-compat module: {}", p.display());
    }
    let script = r#"
const path = require('path');
for (const m of ['events', 'fs', 'path', 'buffer', 'url', 'util', 'os', 'crypto', 'child_process']) {
  require(path.resolve('ext-host-js/node-compat', m + '.js'));
}
console.log('ALL_9_LOADED');
"#;
    let out = run_node_script(script, &root);
    assert!(
        out.status.success(),
        "loading 9 node-compat modules failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ALL_9_LOADED"));
}

// ============================================================================
// Boundary, Negative & Sandbox Error Cases
// ============================================================================

#[tokio::test]
async fn rpc_bridge_timeout_cleans_up_pending_entry() {
    let ws = TempWorkspace::new();
    let (bridge, rpc) = create_bridge_with_root(ws.path());

    bridge
        .handle_rpc_message(
            "commands.registerCommand",
            &json!({ "command": "ext.slowNeverReplies" }),
        )
        .await
        .expect("registerCommand");

    let res = bridge
        .request_execute_command("ext.slowNeverReplies", vec![])
        .await;
    assert!(res.is_err());
    assert_eq!(rpc.pending_count(), 0);
}

#[test]
fn rpc_bridge_unknown_response_id_returns_false_without_mutating_pending() {
    let rpc = RpcBridge::new();
    let (_req, _rx) = rpc.create_request("m1", json!({}));
    assert_eq!(rpc.pending_count(), 1);
    assert!(!rpc.handle_incoming_response(999_999, Some(json!("nope")), None));
    assert_eq!(rpc.pending_count(), 1);
}

#[tokio::test]
async fn rpc_bridge_duplicate_response_id_returns_false_second_time() {
    let rpc = RpcBridge::new();
    let (req, rx) = rpc.create_request("m1", json!({}));
    let id = match req {
        RpcMessage::Request { id, .. } => id,
        _ => panic!("expected request"),
    };
    assert!(rpc.handle_incoming_response(id, Some(json!(1)), None));
    assert!(!rpc.handle_incoming_response(id, Some(json!(2)), None));
    assert_eq!(rx.await.unwrap().unwrap(), json!(1));
}

#[test]
fn rpc_message_from_json_rejects_malformed_and_truncated_frames() {
    for bad in [
        "",
        "{",
        "{\"type\":\"unknown\"}",
        "{\"type\":\"request\",\"id\":\"nan\"}",
    ] {
        assert!(RpcMessage::from_json(bad).is_err());
    }
}

#[test]
fn rpc_message_from_msgpack_rejects_corrupt_bytes() {
    for bad in [
        &[][..],
        &[0xc1][..],
        &[0x82, 0xa4, b't', b'y', b'p', b'e'][..],
    ] {
        assert!(RpcMessage::from_msgpack(bad).is_err());
    }
}

#[tokio::test]
async fn rpc_unknown_method_returns_structured_error() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("nonexistent.namespace.method", &json!({}))
        .await
        .expect("unknown RPC method must return structured { error }");
    assert!(res.get("error").is_some());
    assert!(res["error"]["message"].as_str().is_some_and(|m| !m.is_empty()));
}

#[tokio::test]
async fn rpc_fs_invalid_encoding_returns_einval() {
    let ws = TempWorkspace::new();
    ws.write_file("a.txt", "hello");
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "fs.readFile",
            &json!({ "path": "a.txt", "encoding": "latin99" }),
        )
        .await
        .expect("invalid encoding must return structured error");
    assert_eq!(res["error"]["code"], json!("EINVAL"));
}

#[tokio::test]
async fn rpc_fs_mkdir_existing_returns_eexist() {
    let ws = TempWorkspace::new();
    ws.write_file("existing/file.txt", "x");
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "fs.mkdir",
            &json!({ "path": "existing", "options": { "recursive": false } }),
        )
        .await
        .expect("existing dir must return EEXIST");
    assert_eq!(res["error"]["code"], json!("EEXIST"));
}

#[tokio::test]
async fn rpc_fs_unlink_missing_returns_enoent() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("fs.unlink", &json!({ "path": "ghost.txt" }))
        .await
        .expect("missing unlink must return ENOENT");
    assert_eq!(res["error"]["code"], json!("ENOENT"));
}

#[tokio::test]
async fn rpc_commands_register_empty_name_returns_error() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("commands.registerCommand", &json!({ "command": "   " }))
        .await
        .expect("empty command name must return error");
    assert!(res.get("error").is_some());
}

#[test]
fn create_window_with_empty_loader_still_attaches_functional_bridge() {
    let app = RustCodeContext::new();
    let window = app.create_window();
    let bridge = window
        .language_bridge
        .as_ref()
        .expect("create_window() must attach language_bridge even with zero extensions");
    assert!(bridge.env_manager().list_extensions().is_empty());
}

#[test]
fn two_windows_from_same_context_share_configuration_and_commands() {
    let app = RustCodeContext::new();
    let mut win1 = app.create_window();
    let mut win2 = app.create_window();

    app.config
        .update(
            "editor.minimap.enabled",
            json!(false),
            ConfigurationTarget::User,
        )
        .unwrap();
    win1.sync_configuration();
    win2.sync_configuration();

    assert_eq!(win1.config.get::<bool>("editor.minimap.enabled"), Some(false));
    assert_eq!(win2.config.get::<bool>("editor.minimap.enabled"), Some(false));

    let mut disp = app
        .commands
        .register("e2e.sharedTwo", |_| Ok(json!({ "ok": 2 })));
    assert!(win1.commands.has_command("e2e.sharedTwo"));
    assert!(win2.commands.has_command("e2e.sharedTwo"));
    disp.dispose();
}

#[test]
fn opening_unknown_extension_and_empty_uri_does_not_panic() {
    let mut win = E2eWindow::new();
    win.window.open_file("untitled:Empty", "Empty", "", false);
    win.window
        .open_file("file:///tmp/data.unknownext", "data.unknownext", "hello", true);
    let scene = win.render();
    assert_eq!(win.read_doc("untitled:Empty").as_deref(), Some(""));
    assert_eq!(
        win.read_doc("file:///tmp/data.unknownext").as_deref(),
        Some("hello")
    );
    assert!(scene.contains_text("data.unknownext"));
}

#[test]
fn closing_active_editor_when_no_editors_open_is_safe_noop() {
    let mut win = E2eWindow::new();
    win.dispatch_ctrl_char('w');
    let scene = win.render();
    assert!(win.active_editor().is_none());
    assert!(win
        .window
        .view
        .editor_area
        .model
        .current_group_ref()
        .tabs
        .is_empty());
    assert!(scene.contains_text("EXPLORER"));
}

#[test]
fn rustcode_context_loads_default_keybindings_on_startup() {
    let app = RustCodeContext::new();
    assert!(app
        .keybindings
        .lookup_keybinding("workbench.action.toggleSidebar")
        .is_some());
    assert!(app
        .keybindings
        .lookup_keybinding("workbench.action.showCommands")
        .is_some());
}

#[tokio::test]
async fn commands_reregistering_same_command_disposes_old_without_removing_new() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    bridge
        .handle_rpc_message("commands.registerCommand", &json!({ "command": "ext.dup" }))
        .await
        .unwrap();
    bridge
        .handle_rpc_message("commands.registerCommand", &json!({ "command": "ext.dup" }))
        .await
        .unwrap();
    assert!(bridge.command_registry().has_command("ext.dup"));

    let unreg = bridge
        .handle_rpc_message(
            "commands.unregisterCommand",
            &json!({ "command": "ext.dup" }),
        )
        .await
        .unwrap();
    assert_eq!(unreg["unregistered"], json!(true));
    assert!(!bridge.command_registry().has_command("ext.dup"));
}

#[tokio::test]
async fn commands_recursion_guard_prevents_loop_when_js_command_executed_via_rpc() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    bridge
        .handle_rpc_message("commands.registerCommand", &json!({ "command": "ext.jsOnly" }))
        .await
        .unwrap();

    let res = bridge
        .handle_rpc_message(
            "commands.executeCommand",
            &json!({ "command": "ext.jsOnly", "args": [] }),
        )
        .await;
    let val = res.expect("recursion guard must return structured error");
    assert_eq!(val["error"]["code"], json!("COMMAND_RECURSION"));
}

#[tokio::test]
async fn commands_request_execute_unknown_command_returns_err() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let err = bridge
        .request_execute_command("does.not.exist", vec![])
        .await
        .expect_err("expected unknown command error");
    assert!(!err.is_empty());
}

#[tokio::test]
async fn commands_unregister_unknown_command_returns_false_cleanly() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "commands.unregisterCommand",
            &json!({ "command": "never.registered" }),
        )
        .await
        .unwrap();
    assert_eq!(res["unregistered"], json!(false));
}

#[test]
fn command_registry_execute_builtin_without_window_does_not_panic_and_unknown_errs() {
    let app = RustCodeContext::new();
    assert!(app.commands.execute("definitely.missing", None).is_err());
    assert!(app
        .commands
        .execute("workbench.action.toggleSidebar", None)
        .is_ok());
}

#[tokio::test]
async fn window_manager_timeout_cleans_up_pending_waiter_and_resolves_null() {
    let mgr = ExtHostWindowManager::new();
    mgr.set_await_responses(true);
    mgr.set_response_timeout(Some(Duration::from_millis(25)));

    let res = mgr
        .handle_rpc_call(
            "window.showInformationMessage",
            &json!({ "message": "Timed out", "items": ["OK"] }),
        )
        .await
        .unwrap();
    assert_eq!(res, Value::Null);
    assert!(mgr.active_notifications().is_empty());
}

#[tokio::test]
async fn window_manager_post_resolution_respond_returns_false() {
    let mgr = ExtHostWindowManager::new();
    let res = mgr
        .handle_rpc_call(
            "window.showInformationMessage",
            &json!({ "message": "Once", "items": ["A", "B"] }),
        )
        .await
        .unwrap();
    assert_eq!(res, Value::Null);
    let notif = mgr.list_notifications().pop().unwrap();
    assert!(mgr.respond_notification(&notif.id, Some(json!("A"))));
    assert!(!mgr.respond_notification(&notif.id, Some(json!("B"))));
    assert!(!mgr.respond_notification("nonexistent_notif", Some(json!("A"))));
}

#[tokio::test]
async fn window_manager_unsupported_method_returns_err() {
    let mgr = ExtHostWindowManager::new();
    assert!(mgr
        .handle_rpc_call("window.unknownMethod", &json!({}))
        .await
        .is_err());
}

#[tokio::test]
async fn tree_data_provider_timeout_returns_empty_vec_and_unregister_removes() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TreeData", "id": "temp.tree" }),
        )
        .await
        .unwrap();
    assert!(bridge
        .provider_registry
        .has_provider_with_id(ProviderType::TreeData, "temp.tree"));

    bridge
        .handle_rpc_message("extHost.unregisterProvider", &json!({ "id": "temp.tree" }))
        .await
        .unwrap();
    assert!(!bridge
        .provider_registry
        .has_provider_with_id(ProviderType::TreeData, "temp.tree"));

    let items = bridge.request_tree_children("temp.tree", None).await;
    assert!(items.is_empty());
}

#[tokio::test]
async fn window_show_text_document_missing_file_does_not_succeed() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());
    let missing_uri = ws.file_uri("missing.rs");

    let res = bridge
        .handle_rpc_message("window.showTextDocument", &json!({ "uri": missing_uri }))
        .await;
    let val = res.expect("missing file must return structured error");
    assert!(val.get("error").is_some());
    let code = val["error"]["code"].as_str().unwrap_or("");
    assert_ne!(code, "METHOD_NOT_FOUND");
    assert!(matches!(
        code,
        "ENOENT" | "FS_ERROR" | "INVALID_PARAMS" | "RPC_ERROR"
    ));
}

#[tokio::test]
async fn workspace_update_configuration_invalid_target_and_empty_key_fail() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    for (key, target) in [("", json!(1)), ("editor.fontSize", json!(99))] {
        let res = bridge
            .handle_rpc_message(
                "workspace.updateConfiguration",
                &json!({ "key": key, "value": 12, "target": target }),
            )
            .await;
        let v = res.expect("invalid key/target must return structured error");
        assert!(v.get("error").is_some());
        assert_ne!(v["error"]["code"], json!("METHOD_NOT_FOUND"));
    }
}

#[tokio::test]
async fn workspace_mixed_nested_and_dotted_keys_resolve_consistently() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());
    bridge
        .configuration_service()
        .load_user_settings(r#"{ "myExt.a.b": 10, "myExt": { "a": { "other": 20 } } }"#)
        .unwrap();

    let cfg = bridge
        .handle_rpc_message("workspace.getConfiguration", &json!({ "section": "myExt" }))
        .await
        .unwrap();
    assert_eq!(cfg["a"]["other"], json!(20));

    let inspect = bridge
        .handle_rpc_message(
            "workspace.inspectConfiguration",
            &json!({ "key": "myExt.a.b" }),
        )
        .await
        .unwrap();
    assert_eq!(inspect["globalValue"], json!(10));
}

#[tokio::test]
async fn workspace_folder_target_without_scope_falls_back_to_workspace() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "workspace.updateConfiguration",
            &json!({ "key": "editor.tabSize", "value": 8, "target": 3 }),
        )
        .await
        .unwrap();
    assert_eq!(res["updated"], json!(true));
    assert_eq!(
        bridge.configuration_service().get::<i64>("editor.tabSize"),
        Some(8)
    );
}

#[tokio::test]
async fn workspace_open_text_document_percent_encoded_space_and_missing_file() {
    let ws = TempWorkspace::new();
    let file = ws.write_file("my file.rs", "fn spaced() {}");
    let uri = path_to_file_uri(&file).replace(' ', "%20");
    let (bridge, _) = create_bridge_with_root(ws.path());

    let doc = bridge
        .handle_rpc_message("workspace.openTextDocument", &json!({ "uri": uri }))
        .await
        .expect("should decode %20 in file URI");
    assert_eq!(doc["text"], json!("fn spaced() {}"));

    let missing = bridge
        .handle_rpc_message(
            "workspace.openTextDocument",
            &json!({ "uri": ws.file_uri("absent.rs") }),
        )
        .await;
    let v = missing.expect("missing file must return ENOENT error");
    assert_eq!(v["error"]["code"], json!("ENOENT"));
}

#[tokio::test]
async fn workspace_open_text_document_lf_vs_empty_file_eol() {
    let ws = TempWorkspace::new();
    let empty = ws.write_file("empty.txt", "");
    let lf = ws.write_file("lf.txt", "a\nb\n");
    let (bridge, _) = create_bridge_with_root(ws.path());

    let empty_doc = bridge
        .handle_rpc_message(
            "workspace.openTextDocument",
            &json!({ "uri": path_to_file_uri(&empty) }),
        )
        .await
        .unwrap();
    assert_eq!(empty_doc["eol"], json!(1));
    assert_eq!(empty_doc["text"], json!(""));

    let lf_doc = bridge
        .handle_rpc_message(
            "workspace.openTextDocument",
            &json!({ "uri": path_to_file_uri(&lf) }),
        )
        .await
        .unwrap();
    assert_eq!(lf_doc["eol"], json!(1));
}

#[test]
fn env_open_external_rejects_unsafe_schemes_and_control_characters() {
    let mgr = ExtHostEnvManager::new();
    for bad in [
        "",
        "   ",
        "javascript:alert(1)",
        "data:text/html,<script>1</script>",
        "vbscript:msgbox",
        "https://example.com/has space",
        "https://example.com\r\n",
        "https://example.com\n",
        "\thttps://example.com",
        "\u{000b}https://example.com",
        "https://",
        "mailto:invalid",
    ] {
        assert!(!mgr.open_external(bad), "expected rejection for {bad:?}");
    }
    assert!(mgr.opened_external_uris().is_empty());
}

#[test]
fn env_extensions_unknown_lookup_and_activate_return_null_or_none() {
    let mgr = ExtHostEnvManager::new();
    let missing = mgr
        .handle_rpc_call("extensions.getExtension", &json!({ "id": "no.such.ext" }))
        .unwrap();
    assert_eq!(missing, Value::Null);

    let act = mgr
        .handle_rpc_call("extensions.activate", &json!({ "id": "no.such.ext" }))
        .unwrap();
    assert_eq!(act["activated"], json!(false));
}

#[test]
fn env_missing_required_params_return_err() {
    let mgr = ExtHostEnvManager::new();
    assert!(mgr.handle_rpc_call("env.clipboardWrite", &json!({})).is_err());
    assert!(mgr.handle_rpc_call("extensions.getExtension", &json!({})).is_err());
    assert!(mgr.handle_rpc_call("extensions.activate", &json!({})).is_err());
    assert!(mgr.handle_rpc_call("env.unsupported", &json!({})).is_err());
}

#[test]
fn extensions_activate_syncs_extension_loader_activation_flag() {
    let sample_dir = repo_root().join("resources/sample-extensions/hello-world");
    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&sample_dir).unwrap();
    assert!(!loader.is_activated("sample-hello-world"));

    let bridge = LanguageFeatureBridge::new(
        Arc::new(ProviderRegistry::new()),
        Arc::new(RpcBridge::new()),
        Arc::new(LspClientManager::new()),
    )
    .with_extension_loader(&loader);

    let _ = bridge.env_manager().take_pending_events();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let res = rt
        .block_on(bridge.handle_rpc_message(
            "extensions.activate",
            &json!({ "id": "rustcode.sample-hello-world" }),
        ))
        .unwrap();
    assert_eq!(res["activated"], json!(true));
    assert!(!bridge.env_manager().take_pending_events().is_empty());
    let ext = rt
        .block_on(bridge.handle_rpc_message(
            "extensions.getExtension",
            &json!({ "id": "rustcode.sample-hello-world" }),
        ))
        .unwrap();
    assert_eq!(ext["isActive"], json!(true));
}

#[test]
fn env_open_external_rejects_relative_path_without_scheme() {
    let mgr = ExtHostEnvManager::new();
    assert!(!mgr.open_external("relative/path/index.html"));
    assert!(!mgr.open_external("C:\\Windows\\System32\\calc.exe"));
}

#[tokio::test]
async fn fs_sandbox_blocks_parent_traversal_and_nul_bytes() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    for bad in [
        "../outside.txt",
        "sub/../../outside.txt",
        "bad\0name.txt",
        "   ",
    ] {
        let err = bridge
            .handle_fs_rpc("fs.readFile", &json!({ "path": bad }))
            .await
            .expect_err("expected sandbox/path rejection");
        assert!(err.starts_with("EACCES") || err.starts_with("EINVAL"));
    }
}

#[tokio::test]
async fn fs_sandbox_blocks_drive_relative_paths_on_windows_and_root_escapes() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let outside = std::env::temp_dir().join("rustcode_outside_e2e_probe.txt");
    let err = bridge
        .handle_fs_rpc(
            "fs.readFile",
            &json!({ "path": outside.to_string_lossy().into_owned() }),
        )
        .await
        .expect_err("expected EACCES outside fs_root");
    assert!(err.starts_with("EACCES"));

    #[cfg(windows)]
    {
        let drive_rel = bridge
            .handle_fs_rpc("fs.readFile", &json!({ "path": "C:relative.txt" }))
            .await
            .expect_err("expected drive-relative EACCES on Windows");
        assert!(drive_rel.starts_with("EACCES"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn fs_sandbox_blocks_symlink_escape_outside_root() {
    let ws = TempWorkspace::new();
    let outside_dir = TempWorkspace::new();
    let outside_file = outside_dir.write_file("secret.txt", "secret");
    let link_path = ws.path().join("escape_link.txt");
    std::os::unix::fs::symlink(&outside_file, &link_path).unwrap();

    let (bridge, _) = create_bridge_with_root(ws.path());
    let err = bridge
        .handle_fs_rpc("fs.readFile", &json!({ "path": "escape_link.txt" }))
        .await
        .expect_err("expected symlink escape EACCES");
    assert!(err.starts_with("EACCES"));
}

#[tokio::test]
async fn fs_rpc_rejects_missing_path_and_invalid_byte_array_data() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let e1 = bridge
        .handle_fs_rpc("fs.readFile", &json!({}))
        .await
        .expect_err("expected EINVAL");
    assert!(e1.starts_with("EINVAL"));

    let e2 = bridge
        .handle_fs_rpc("fs.writeFile", &json!({ "path": "bad.bin", "data": [999] }))
        .await
        .expect_err("expected EINVAL for out-of-range u8");
    assert!(e2.starts_with("EINVAL"));
}

#[tokio::test]
async fn fs_rpc_missing_dir_and_unsupported_op_errors() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let dir_err = bridge
        .handle_fs_rpc("fs.readdir", &json!({ "path": "missing_dir" }))
        .await
        .expect_err("expected ENOENT for missing dir");
    assert!(dir_err.starts_with("ENOENT"));

    let stat_err = bridge
        .handle_fs_rpc("fs.stat", &json!({ "path": "missing_file.txt" }))
        .await
        .expect_err("expected ENOENT for missing file");
    assert!(stat_err.starts_with("ENOENT"));

    let op_err = bridge
        .handle_fs_rpc("fs.unknownOp", &json!({ "path": "anything.txt" }))
        .await
        .expect_err("expected METHOD_NOT_FOUND or EINVAL for unsupported fs op");
    assert!(op_err.starts_with("METHOD_NOT_FOUND") || op_err.starts_with("EINVAL"));
}

#[test]
fn platform_fs_helpers_handle_windows_verbatim_and_non_file_uris() {
    assert!(!is_file_uri("https://example.com"));
    assert!(!is_file_uri("C:\\local\\path"));
    let p = PathBuf::from(if cfg!(windows) {
        r"\\?\C:\Users\Dev\Project"
    } else {
        "/tmp/project"
    });
    let stripped = strip_windows_verbatim_prefix(p);
    if cfg!(windows) {
        assert_eq!(stripped, PathBuf::from(r"C:\Users\Dev\Project"));
        assert!(paths_equivalent(
            &stripped,
            PathBuf::from(r"c:\users\dev\project").as_path()
        ));
        assert!(path_starts_with(
            PathBuf::from(r"c:\users\dev\project\src").as_path(),
            &stripped
        ));
        assert!(path_strip_prefix(
            PathBuf::from(r"c:\users\dev\project\src\lib.rs").as_path(),
            &stripped
        )
        .is_some());
    } else {
        assert_eq!(
            file_uri_to_path("file:///tmp/a%20b.rs"),
            PathBuf::from("/tmp/a b.rs")
        );
    }
}

#[tokio::test]
async fn process_exec_non_zero_exit_captures_exit_code_and_stderr() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "process.exec",
            &json!({
                "command": "node -e \"console.error('err-line'); process.exit(3);\"",
                "cwd": ws.path()
            }),
        )
        .await
        .expect("process.exec RPC handler");
    assert_eq!(res["exitCode"], json!(3));
    assert!(res["stderr"].as_str().is_some_and(|s| s.contains("err-line")));
}

#[tokio::test]
async fn process_spawn_missing_executable_returns_error() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "process.spawn",
            &json!({ "command": "rustcode_nonexistent_binary_xyz_12345", "args": [] }),
        )
        .await
        .expect("process.spawn must return structured error");
    assert!(res.get("error").is_some());
    assert_ne!(res["error"]["code"], json!("METHOD_NOT_FOUND"));
    assert!(matches!(
        res["error"]["code"].as_str(),
        Some("ENOENT" | "SPAWN_ERROR" | "EIO" | "RPC_ERROR")
    ));
}

#[tokio::test]
async fn process_exec_enforces_timeout() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "process.exec",
            &json!({
                "command": "node -e \"setTimeout(() => {}, 5000)\"",
                "timeout": 100
            }),
        )
        .await
        .expect("process.exec timeout handling");
    if res.get("error").is_some() {
        assert_ne!(res["error"]["code"], json!("METHOD_NOT_FOUND"));
    }
    assert!(
        res["killed"] == json!(true)
            || res["timedOut"] == json!(true)
            || (res.get("error").is_some() && res["error"]["code"] != json!("METHOD_NOT_FOUND"))
    );
}

#[tokio::test]
async fn process_spawn_missing_command_param_returns_einval() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message("process.spawn", &json!({}))
        .await
        .expect("structured EINVAL error on missing command");
    assert!(res.get("error").is_some());
    assert!(
        res["error"]["code"] == json!("EINVAL")
            || res["error"]["code"] == json!("INVALID_PARAMS")
    );
}

#[tokio::test]
async fn process_spawn_sync_non_zero_exit_returns_status() {
    let ws = TempWorkspace::new();
    let (bridge, _) = create_bridge_with_root(ws.path());

    let res = bridge
        .handle_rpc_message(
            "process.spawnSync",
            &json!({
                "command": "node",
                "args": ["-e", "process.exit(7)"]
            }),
        )
        .await
        .expect("process.spawnSync RPC handler");
    assert_eq!(res["status"], json!(7));
}

// ============================================================================
// Cross-Feature Extension Host Workflows, VFS, Contributions & OSC 633
// ============================================================================

#[tokio::test]
async fn os_info_process_exec_and_rpc_errors() {
    let ws = TempWorkspace::new();
    let (bridge, _rpc) = create_bridge_with_root(ws.path());

    let os_info = bridge
        .handle_rpc_message("env.getOsInfo", &json!({}))
        .await
        .expect("env.getOsInfo must return OS metadata");
    assert!(
        os_info.get("platform").and_then(|v| v.as_str()).is_some()
            && os_info.get("eol").and_then(|v| v.as_str()).is_some()
            && os_info.get("homedir").and_then(|v| v.as_str()).is_some()
    );

    let proc_res = bridge
        .handle_rpc_message(
            "process.exec",
            &json!({
                "command": "node -e \"console.log('e2e-process-ok')\"",
                "cwd": ws.path().to_string_lossy()
            }),
        )
        .await
        .expect("process.exec must return result payload");
    let stdout = proc_res
        .get("stdout")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let exit_code = proc_res
        .get("exitCode")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    assert_eq!(exit_code, 0);
    assert!(stdout.contains("e2e-process-ok"));

    let missing_file_res = bridge
        .handle_rpc_message("fs.readFile", &json!({ "path": "missing_404.txt" }))
        .await
        .expect("fs.readFile on missing file must return structured error");
    assert_eq!(
        missing_file_res
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(|v| v.as_str()),
        Some("ENOENT")
    );

    let unknown_res = bridge
        .handle_rpc_message("unknown.nonexistentMethod", &json!({}))
        .await
        .expect("Unknown RPC method must return structured error");
    assert!(unknown_res.get("error").is_some());
}

#[tokio::test]
async fn extension_activation_and_interactive_command_workflow() {
    let ext_src = repo_root().join("resources/sample-extensions/hello-world");
    let mut loader = ExtensionLoader::new();
    let loaded = loader
        .load_from_dir(&ext_src)
        .expect("sample hello-world extension must load");
    let ext_id = format!("{}.{}", loaded.manifest.publisher, loaded.manifest.name);
    assert_eq!(ext_id, "rustcode.sample-hello-world");

    let mut win = E2eWindow::new();
    let bridge = win.window.language_bridge.clone().unwrap();

    bridge.env_manager.hydrate_from_loader(&loader);
    let ext_info = bridge
        .handle_rpc_message("extensions.getExtension", &json!({ "id": ext_id }))
        .await
        .expect("extensions.getExtension must return snapshot");
    assert_eq!(
        ext_info.get("id").and_then(|v| v.as_str()),
        Some("rustcode.sample-hello-world")
    );
    let act_res = bridge
        .handle_rpc_message("extensions.activate", &json!({ "id": ext_id }))
        .await
        .expect("extensions.activate must succeed");
    assert_eq!(act_res.get("activated").and_then(|v| v.as_bool()), Some(true));

    let node_out = run_node_script(
        "const path = require('path'); \
         const { loadExtension, repoRoot } = require('./tests/js/helpers'); \
         const calls = []; \
         const ext = loadExtension(path.join(repoRoot(), 'resources/sample-extensions/hello-world'), { \
           mockRpc: (method, params) => { calls.push({ method, params }); return method === 'extensions.getAll' ? [] : 'OK'; } \
         }); \
         const ctx = { subscriptions: [] }; \
         ext.exports.activate(ctx); \
         ext.vscode.commands.executeCommand('sample.helloWorld').then(() => { \
           console.log(JSON.stringify(calls)); \
         });",
        &repo_root(),
    );
    assert!(
        node_out.status.success(),
        "Node hello-world execution failed: {}",
        String::from_utf8_lossy(&node_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&node_out.stdout);
    assert!(stdout.contains("Hello World from RustCode Extension Host!"));

    bridge
        .handle_rpc_message(
            "window.showInformationMessage",
            &json!({
                "message": "Hello World from RustCode Extension Host!",
                "items": ["Acknowledge"]
            }),
        )
        .await;
    win.dispatch_key(KeyCode::Escape, Modifiers::none(), None);
    let scene = win.render();
    let toast_text = "Hello World from RustCode Extension Host!";
    assert!(
        scene.all_text().contains(toast_text),
        "expected toast text (possibly wrapped across lines) {toast_text:?}, got: {}",
        scene.all_text()
    );
    assert!(win.click_a11y_node("Acknowledge") || win.click_scene_text("Acknowledge"));
    let dismissed_text = win.render().all_text();
    assert!(
        !dismissed_text.contains(toast_text)
            && !dismissed_text.contains("Hello World from RustCode")
            && !dismissed_text.contains("Acknowledge"),
        "expected toast to be dismissed after clicking Acknowledge, got: {dismissed_text}"
    );
}

#[tokio::test]
async fn cross_platform_extension_sandbox_and_node_polyfills() {
    let ws = TempWorkspace::new();
    let (bridge, _rpc) = create_bridge_with_root(ws.path());

    bridge
        .handle_rpc_message(
            "fs.mkdir",
            &json!({ "path": "sandbox_dir", "options": { "recursive": true } }),
        )
        .await;
    bridge
        .handle_rpc_message(
            "fs.writeFile",
            &json!({ "path": "sandbox_dir/hello.txt", "data": "sandbox-payload" }),
        )
        .await;
    let read_res = bridge
        .handle_rpc_message(
            "fs.readFile",
            &json!({ "path": "sandbox_dir/hello.txt", "encoding": "utf8" }),
        )
        .await;
    assert_eq!(read_res, Some(json!("sandbox-payload")));

    let esc = bridge
        .handle_rpc_message("fs.readFile", &json!({ "path": "../../etc/passwd" }))
        .await
        .expect("Escape attempt must return structured error");
    assert_eq!(
        esc.get("error")
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_str()),
        Some("EACCES")
    );

    let os_info = bridge
        .handle_rpc_message("env.getOsInfo", &json!({}))
        .await
        .expect("env.getOsInfo must return host OS info");
    assert!(os_info.get("platform").is_some());

    let root = repo_root();
    let root_norm = root.to_string_lossy().replace('\\', "/");
    let target_norm = ws
        .path()
        .join("sandbox_dir/hello.txt")
        .to_string_lossy()
        .replace('\\', "/");
    let script = format!(
        "const buf = require('{root_norm}/ext-host-js/node-compat/buffer');\n\
         const crypto = require('{root_norm}/ext-host-js/node-compat/crypto');\n\
         const url = require('{root_norm}/ext-host-js/node-compat/url');\n\
         const hash = crypto.createHash('sha256').update((buf.Buffer || buf).from('abc')).digest('hex');\n\
         const u = url.pathToFileURL({target_norm:?});\n\
         console.log(JSON.stringify({{ hash, href: u.href }}));\n"
    );
    ws.write_file("sandbox_dir/probe.js", &script);
    let proc_res = bridge
        .handle_rpc_message(
            "process.exec",
            &json!({ "command": "node sandbox_dir/probe.js", "cwd": ws.path() }),
        )
        .await
        .expect("process.exec must return result");
    assert_eq!(proc_res.get("exitCode").and_then(|v| v.as_i64()), Some(0));
    let out = proc_res.get("stdout").and_then(|v| v.as_str()).unwrap_or("");
    assert!(out.contains("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
    assert!(out.contains("file:///"));
}

#[test]
fn vfs_secrets_webview_log_tasks_and_tree_dnd() {
    let vfs = ExtHostVfsManager::new();
    vfs.register_file_system_provider("customfs", true, false)
        .unwrap();
    vfs.register_text_document_content_provider("virtualgit")
        .unwrap();
    assert!(vfs.has_file_system_scheme("customfs:///foo.rs"));
    assert!(vfs.has_text_content_scheme("virtualgit:///Cargo.toml"));

    let wv_views = ExtHostWebviewViewManager::new();
    wv_views.register_provider("sidebar.assistant", true);
    assert!(wv_views.has_provider("sidebar.assistant"));
    assert!(wv_views.set_html("sidebar.assistant", "<h2>Hello</h2>"));
    assert_eq!(
        wv_views.get_view("sidebar.assistant").unwrap().html,
        "<h2>Hello</h2>"
    );
    wv_views
        .post_message_to_view("sidebar.assistant", json!({ "ok": 1 }))
        .unwrap();
    assert_eq!(
        wv_views.drain_outbound_messages("sidebar.assistant"),
        vec![json!({ "ok": 1 })]
    );

    let out = ExtHostOutputManager::new();
    out.handle_rpc_call(
        "window.createOutputChannel",
        &json!({ "id": "log_e2e", "name": "E2ELog", "log": true }),
    )
    .unwrap();
    out.handle_rpc_call(
        "window.setOutputChannelLogLevel",
        &json!({ "id": "log_e2e", "logLevel": 4 }),
    )
    .unwrap();
    out.handle_rpc_call(
        "window.logOutputChannelMessage",
        &json!({ "id": "log_e2e", "level": 3, "message": "info-skip" }),
    )
    .unwrap();
    out.handle_rpc_call(
        "window.logOutputChannelMessage",
        &json!({ "id": "log_e2e", "level": 4, "message": "warn-keep" }),
    )
    .unwrap();
    let st = out.get_channel("log_e2e").unwrap();
    assert_eq!(st.log_level, ExtLogLevel::Warning);
    assert!(!st.content.contains("info-skip"));
    assert!(st.content.contains("[WARN] warn-keep"));

    let secrets = ExtHostSecretManager::new();
    secrets.store("ext.one", "k", "v1").unwrap();
    secrets.store("ext.two", "k", "v2").unwrap();
    assert_eq!(secrets.get("ext.one", "k").unwrap().as_deref(), Some("v1"));
    assert_eq!(secrets.get("ext.two", "k").unwrap().as_deref(), Some("v2"));

    let matchers = ProblemMatcherRegistry::new();
    let diags = DiagnosticCollectionManager::new();
    let total_rustc = matchers
        .apply_task_output_to_diagnostics(
            "$rustc",
            Some(&PathBuf::from("/ws")),
            "error[E0308]: mismatched types\n  --> src/lib.rs:10:5",
            &diags,
        )
        .unwrap();
    assert_eq!(total_rustc, 1);

    let total_gcc = matchers
        .apply_task_output_to_diagnostics(
            "$gcc",
            None,
            "src/main.c:42:9: warning: unused variable",
            &diags,
        )
        .unwrap();
    assert_eq!(total_gcc, 1);
    let gcc_diags = diags.get_diagnostics_for_uri("file://src/main.c");
    assert_eq!(gcc_diags[0].severity, Some(DiagnosticSeverity::Warning));

    matchers
        .register(ProblemMatcherContribution {
            name: Some("custom-matcher".to_string()),
            owner: Some("e2e".to_string()),
            pattern: Some(ProblemPatternSpec::Single(ProblemPattern {
                regexp: r"^WARN\s+([^:]+):(\d+):\s+(.*)$".to_string(),
                file: Some(1),
                line: Some(2),
                message: Some(3),
                ..Default::default()
            })),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        matchers
            .apply_task_output_to_diagnostics(
                "custom-matcher",
                None,
                "WARN lib/foo.rs:7: check style",
                &diags,
            )
            .unwrap(),
        1
    );

    let tasks = ExtHostTaskManager::new();
    tasks
        .handle_rpc_call(
            "tasks.executeTask",
            &json!({
                "id": "pty_task_1",
                "task": { "name": "PtyBuild", "source": "ext", "definition": { "type": "custom" } }
            }),
        )
        .unwrap();
    tasks
        .handle_rpc_call(
            "tasks.writeCustomExecution",
            &json!({ "id": "pty_task_1", "data": "compiling...\n" }),
        )
        .unwrap();
    tasks
        .handle_rpc_call(
            "tasks.closeCustomExecution",
            &json!({ "id": "pty_task_1", "exitCode": 0 }),
        )
        .unwrap();
    assert_eq!(
        tasks.execution_output("pty_task_1").as_deref(),
        Some("compiling...\n")
    );
    assert!(tasks.take_pending_events().iter().any(|e| matches!(
        e,
        ExtTaskEvent::CustomExecutionClose { id, exit_code: Some(0) } if id == "pty_task_1"
    )));

    let mut view_state = ContributedViewState::new(ContributedViewDescriptor {
        id: "e2e.tree".to_string(),
        name: "E2E Tree".to_string(),
        when: None,
    });
    view_state.welcome_views.push(ViewWelcomeContribution {
        view: "e2e.tree".to_string(),
        contents: "Click Initialize to begin.".to_string(),
        when: Some("e2eReady".to_string()),
        group: None,
    });
    let ck = ContextKeyService::new();
    assert!(view_state.active_welcome_contents(&ck).is_empty());
    ck.set_bool("e2eReady", true);
    assert_eq!(
        view_state.active_welcome_contents(&ck),
        vec!["Click Initialize to begin.".to_string()]
    );
    view_state.root_items.push(ContributedTreeNode {
        node_id: "n1".to_string(),
        rpc_element_id: "n1".to_string(),
        label: "Checkable".to_string(),
        description: None,
        tooltip: None,
        collapsible_state: TreeItemCollapsibleState::None,
        command: None,
        resource_uri: None,
        checkbox_state: Some(TreeItemCheckbox {
            state: 0,
            tooltip: Some("Check".to_string()),
        }),
    });
    assert_eq!(view_state.toggle_node_checkbox("n1"), Some(1));
    assert_eq!(view_state.toggle_node_checkbox("n1"), Some(0));
    view_state.options_meta = Some(TreeViewOptionsMeta {
        view_id: "e2e.tree".to_string(),
        show_collapse_all: true,
        can_select_many: false,
        drag_mime_types: vec!["text/plain".to_string()],
        drop_mime_types: vec!["text/plain".to_string()],
        manage_checkbox_state_manually: false,
    });

    assert_eq!(
        ProviderType::from_str_name("TreeDragAndDrop"),
        Some(ProviderType::TreeDragAndDrop)
    );
    assert_eq!(
        ProviderType::from_str_name("FileSystem"),
        Some(ProviderType::FileSystem)
    );
}

#[test]
fn contribs_themes_submenus_and_osc633_shell_integration() {
    let dir = TempWorkspace::with_prefix("e2e_contribs");

    let pkg_json = json!({
        "name": "all-contribs",
        "publisher": "acme",
        "version": "1.0.0",
        "activationEvents": ["*"],
        "contributes": {
            "viewsContainers": {
                "activitybar": [{ "id": "acme-container", "title": "Acme", "icon": "icon.svg" }]
            },
            "views": {
                "acme-container": [{ "id": "acme.view", "name": "Acme View", "type": "webview" }]
            },
            "viewsWelcome": [{ "view": "acme.view", "contents": "Welcome Acme!" }],
            "submenus": [{ "id": "acme.submenu", "label": "Acme Submenu" }],
            "menus": {
                "editor/context": [{ "submenu": "acme.submenu", "group": "acme@1" }]
            },
            "jsonValidation": [{ "fileMatch": ["*.acme.json"], "url": "./schemas/acme.json" }],
            "problemMatchers": [{ "name": "acme-lint", "base": "$tsc" }],
            "iconThemes": [{ "id": "acme-icons", "label": "Acme Icons", "path": "./icons.json" }],
            "productIconThemes": [{ "id": "acme-prod-icons", "label": "Acme Product", "path": "./prod.json" }]
        }
    })
    .to_string();
    let manifest = ExtensionLoader::parse_manifest(&pkg_json).unwrap();
    let contribs = manifest.contributes.as_ref().unwrap();
    assert_eq!(
        contribs.views_containers.as_ref().unwrap()["activitybar"][0].id,
        "acme-container"
    );
    assert_eq!(contribs.views_welcome.as_ref().unwrap().len(), 1);
    assert_eq!(contribs.submenus.as_ref().unwrap()[0].id, "acme.submenu");
    assert_eq!(contribs.json_validation.as_ref().unwrap().len(), 1);
    assert_eq!(contribs.problem_matchers.as_ref().unwrap().len(), 1);
    assert_eq!(contribs.icon_themes.as_ref().unwrap().len(), 1);
    assert_eq!(contribs.product_icon_themes.as_ref().unwrap().len(), 1);

    let mut jv = JsonValidationRegistry::new();
    jv.register(
        "acme.all-contribs",
        dir.path(),
        &contribs.json_validation.as_ref().unwrap()[0],
    )
    .unwrap();
    assert_eq!(jv.schemas_for_filename("cfg.acme.json").len(), 1);

    let mut cm = ContextMenuRegistry::new();
    cm.register_submenus(&[SubmenuContribution {
        id: "acme.submenu".to_string(),
        label: "Acme Submenu".to_string(),
        icon: None,
    }]);
    let mut menus_map = HashMap::new();
    menus_map.insert(
        "editor/context".to_string(),
        vec![MenuContribution {
            command: String::new(),
            submenu: Some("acme.submenu".to_string()),
            when: None,
            group: Some("acme@1".to_string()),
            alt: None,
        }],
    );
    cm.register_contributions(&menus_map, &HashMap::new());
    assert_eq!(cm.get_submenu("acme.submenu").unwrap().label, "Acme Submenu");

    let icon_path = dir.write_file(
        "icons.json",
        r##"{
            "iconDefinitions": {
                "_rs": { "iconPath": "./rs.svg" },
                "_folder": { "iconPath": "./folder.svg" }
            },
            "fileExtensions": { "rs": "_rs" },
            "folderNames": { "crates": "_folder" }
        }"##,
    );
    let prod_path = dir.write_file(
        "prod.json",
        r#"{
            "iconDefinitions": {
                "extensions-view-icon": { "fontCharacter": "\\eb01" }
            }
        }"#,
    );
    let mut theme = ThemeService::new();
    theme
        .load_icon_theme_from_disk("acme-icons", "Acme Icons", &icon_path)
        .unwrap();
    theme.set_icon_theme("acme-icons").unwrap();
    assert_eq!(
        theme.resolve_file_icon("foo.rs", Some("rust")).unwrap().0,
        "_rs"
    );
    assert_eq!(
        theme.resolve_folder_icon("crates", false).unwrap().0,
        "_folder"
    );
    theme
        .load_product_icon_theme_from_disk("acme-prod-icons", "Acme Product", &prod_path)
        .unwrap();
    theme.set_product_icon_theme("acme-prod-icons").unwrap();
    assert!(theme.resolve_product_icon("extensions-view-icon").is_some());

    let mut term = TerminalInstance::new("t1", "sh", "bash", PathBuf::from("/workspace"));
    let seq = b"\x1b]633;A\x07\x1b]633;P;Cwd=/workspace/src\x07\x1b]633;E;cargo test\x07\x1b]633;C\x07running tests\x1b]633;D;0\x07";
    let (left, right) = seq.split_at(seq.len() / 2);
    term.feed_vt_bytes(left);
    term.feed_vt_bytes(right);

    let sh = term.shell_integration();
    assert!(sh.active);
    assert_eq!(sh.cwd.as_deref(), Some("/workspace/src"));
    assert_eq!(sh.executions.len(), 1);
    assert_eq!(sh.executions[0].command_line, "cargo test");
    assert_eq!(sh.executions[0].exit_code, Some(0));

    let events = term.drain_shell_integration_events();
    assert!(events
        .iter()
        .any(|e| matches!(e, ShellIntegrationEvent::CommandFinished { exit_code: Some(0) })));
    let _ = Osc633Parser::default();
}
