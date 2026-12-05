//! Extension-host RPC namespace lifecycle tests (output channels, terminal, SCM, debug,
//! tasks, tests, authentication, custom editors/webviews, window, workspace, commands,
//! env/extensions, node fs, validation & error propagation).

use crate::common::{fixtures_dir, TempDirGuard};
use rustcode_ext_host::manifest::ExtensionLoader;
use rustcode_ext_host::provider::{
    LanguageFeatureBridge, ProviderType, TreeItemCollapsibleState,
};
use rustcode_ext_host::rpc::RpcBridge;
use rustcode_protocols::lsp::LspClientManager;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

#[tokio::test]
async fn test_compat_output_channel_rpc_lifecycle() {
    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry, rpc, lsp);

    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let events_clone = events.clone();
    bridge.output_manager.on_output_event(move |ev| {
        events_clone.lock().push(ev.clone());
    });

    let created = bridge
        .handle_rpc_message(
            "window.createOutputChannel",
            &serde_json::json!({
                "id": "out_1",
                "name": "RustCode Build",
                "languageId": "log",
                "log": false
            }),
        )
        .await
        .unwrap();
    assert_eq!(created["created"], true);
    assert_eq!(
        bridge.output_manager.active_channel_id().as_deref(),
        Some("out_1")
    );

    assert!(bridge
        .handle_rpc_message(
            "window.appendOutputChannel",
            &serde_json::json!({ "id": "out_1", "value": "step 1: " })
        )
        .await
        .is_some());
    assert!(bridge
        .handle_rpc_message(
            "window.appendOutputChannel",
            &serde_json::json!({ "id": "out_1", "value": "ok\nstep 2\n" })
        )
        .await
        .is_some());

    let state = bridge.output_manager.get_channel("out_1").unwrap();
    assert_eq!(state.lines(), vec!["step 1: ok", "step 2"]);

    assert!(bridge
        .handle_rpc_message(
            "window.replaceOutputChannel",
            &serde_json::json!({ "id": "out_1", "value": "fresh line\n" })
        )
        .await
        .is_some());
    assert_eq!(
        bridge.output_manager.get_channel("out_1").unwrap().lines(),
        vec!["fresh line"]
    );

    assert!(bridge
        .handle_rpc_message(
            "window.showOutputChannel",
            &serde_json::json!({ "id": "out_1", "preserveFocus": true })
        )
        .await
        .is_some());
    let shown = bridge.output_manager.get_channel("out_1").unwrap();
    assert!(shown.is_visible);
    assert!(shown.preserve_focus);

    assert!(bridge
        .handle_rpc_message("window.hideOutputChannel", &serde_json::json!({ "id": "out_1" }))
        .await
        .is_some());
    assert!(!bridge.output_manager.get_channel("out_1").unwrap().is_visible);

    assert!(bridge
        .handle_rpc_message("window.clearOutputChannel", &serde_json::json!({ "id": "out_1" }))
        .await
        .is_some());
    assert!(bridge
        .output_manager
        .get_channel("out_1")
        .unwrap()
        .lines()
        .is_empty());

    assert!(bridge
        .handle_rpc_message("window.disposeOutputChannel", &serde_json::json!({ "id": "out_1" }))
        .await
        .is_some());
    assert!(bridge.output_manager.get_channel("out_1").unwrap().is_disposed);
    assert!(bridge.output_manager.list_channels().is_empty());
    let err_out = bridge
        .handle_rpc_message(
            "window.appendOutputChannel",
            &serde_json::json!({ "id": "out_1", "value": "ignored" }),
        )
        .await
        .unwrap();
    assert_eq!(err_out["error"]["code"], "INVALID_STATE");
    assert_eq!(
        bridge
            .handle_rpc_message_result(
                "window.appendOutputChannel",
                &serde_json::json!({ "id": "out_1", "value": "ignored" }),
            )
            .await
            .unwrap_err()
            .code,
        "INVALID_STATE"
    );
    assert_eq!(events.lock().len(), 8);
}

#[tokio::test]
async fn test_compat_terminal_rpc_lifecycle() {
    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry, rpc, lsp);

    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let events_clone = events.clone();
    bridge.terminal_manager.on_terminal_event(move |ev| {
        events_clone.lock().push(ev.clone());
    });

    let created = bridge
        .handle_rpc_message(
            "window.createTerminal",
            &serde_json::json!({
                "id": "term_1",
                "name": "Ext Shell",
                "shellPath": "/bin/sh",
                "cwd": "/tmp"
            }),
        )
        .await
        .unwrap();
    assert_eq!(created["created"], true);
    assert_eq!(bridge.terminal_manager.list_terminals().len(), 1);

    assert!(bridge
        .handle_rpc_message(
            "window.showTerminal",
            &serde_json::json!({ "id": "term_1", "preserveFocus": false })
        )
        .await
        .is_some());
    assert!(bridge.terminal_manager.get_terminal("term_1").unwrap().is_visible);

    assert!(bridge
        .handle_rpc_message(
            "window.sendTerminalText",
            &serde_json::json!({ "id": "term_1", "text": "echo hi", "addNewLine": true })
        )
        .await
        .is_some());
    assert!(bridge
        .handle_rpc_message(
            "window.sendTerminalText",
            &serde_json::json!({ "id": "term_1", "text": "partial", "addNewLine": false })
        )
        .await
        .is_some());
    assert_eq!(
        bridge.terminal_manager.get_terminal("term_1").unwrap().sent_texts,
        vec!["echo hi\n", "partial"]
    );

    assert!(bridge
        .handle_rpc_message(
            "window.disposeTerminal",
            &serde_json::json!({ "id": "term_1" })
        )
        .await
        .is_some());
    assert!(bridge.terminal_manager.get_terminal("term_1").unwrap().is_disposed);
    assert!(bridge.terminal_manager.list_terminals().is_empty());
    assert_eq!(events.lock().len(), 5);
}

#[tokio::test]
async fn test_compat_scm_rpc_lifecycle() {
    let reg = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(reg.clone(), rpc, lsp);

    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let events_clone = events.clone();
    bridge.scm_manager().on_scm_event(move |ev| {
        events_clone.lock().push(ev.clone());
    });

    let reg_res = bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({
                "type": "SourceControl",
                "id": "git",
                "selector": "git"
            }),
        )
        .await
        .unwrap();
    assert_eq!(reg_res["registered"], true);
    assert_eq!(
        reg.get_providers_for_language(ProviderType::SourceControl, "git")
            .len(),
        1
    );

    let rev0 = bridge.scm_manager().revision();
    bridge
        .handle_rpc_message(
            "scm.createSourceControl",
            &json!({ "id": "git", "label": "Git", "rootUri": "file:///workspace/demo" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "scm.updateInputBox",
            &json!({ "sourceControlId": "git", "value": "chore: phase 6 m2" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "scm.createResourceGroup",
            &json!({ "sourceControlId": "git", "id": "index", "label": "Staged Changes" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "scm.createResourceGroup",
            &json!({ "sourceControlId": "git", "id": "workingTree", "label": "Changes" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "scm.updateResourceGroup",
            &json!({
                "sourceControlId": "git",
                "id": "index",
                "resourceStates": [{
                    "resourceUri": "file:///workspace/demo/Cargo.toml",
                    "decorations": { "tooltip": "Added" }
                }]
            }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "scm.updateResourceGroup",
            &json!({
                "sourceControlId": "git",
                "id": "workingTree",
                "resourceStates": [{
                    "resourceUri": "file:///workspace/demo/src/main.rs",
                    "decorations": { "tooltip": "Modified" }
                }]
            }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "scm.updateSourceControl",
            &json!({ "id": "git", "count": 2, "hasQuickDiffProvider": true }),
        )
        .await
        .unwrap();

    let repo = bridge.scm_manager().to_scm_repository("git").unwrap();
    assert_eq!(repo.staged.len(), 1);
    assert_eq!(repo.changes.len(), 1);
    assert!(bridge.scm_manager().revision() > rev0);

    bridge
        .handle_rpc_message(
            "scm.disposeResourceGroup",
            &json!({ "sourceControlId": "git", "id": "workingTree" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message("scm.disposeSourceControl", &json!({ "id": "git" }))
        .await
        .unwrap();
    assert!(bridge.scm_manager().list_source_controls().is_empty());
    let scm_err = bridge
        .handle_rpc_message(
            "scm.updateInputBox",
            &json!({ "sourceControlId": "git", "value": "after dispose" }),
        )
        .await
        .unwrap();
    assert_eq!(scm_err["error"]["code"], "INVALID_STATE");
    assert_eq!(
        bridge
            .handle_rpc_message_result(
                "scm.updateInputBox",
                &json!({ "sourceControlId": "git", "value": "after dispose" }),
            )
            .await
            .unwrap_err()
            .code,
        "INVALID_STATE"
    );

    bridge
        .handle_rpc_message("extHost.unregisterProvider", &json!({ "id": "git" }))
        .await
        .unwrap();
    assert!(reg
        .get_providers_for_language(ProviderType::SourceControl, "git")
        .is_empty());
    assert_eq!(events.lock().len(), 9);
    assert_eq!(bridge.scm_manager().take_pending_events().len(), 9);
}

#[tokio::test]
async fn test_compat_debug_rpc_lifecycle() {
    let reg = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(reg.clone(), rpc, lsp);

    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let events_clone = events.clone();
    bridge.debug_manager().on_debug_event(move |ev| {
        events_clone.lock().push(ev.clone());
    });

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "DebugConfiguration", "id": "cfg_lldb", "selector": "lldb" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "DebugAdapterFactory", "id": "adp_lldb", "selector": "lldb" }),
        )
        .await
        .unwrap();
    assert_eq!(
        reg.get_providers_for_language(ProviderType::DebugConfiguration, "lldb")
            .len(),
        1
    );
    assert_eq!(
        reg.get_providers_for_language(ProviderType::DebugAdapterFactory, "lldb")
            .len(),
        1
    );

    bridge
        .handle_rpc_message(
            "debug.registerConfigurationProvider",
            &json!({ "id": "cfg_lldb", "debugType": "lldb", "triggerKind": 1 }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "debug.registerAdapterDescriptorFactory",
            &json!({ "id": "adp_lldb", "debugType": "lldb" }),
        )
        .await
        .unwrap();

    let started = bridge
        .handle_rpc_message(
            "debug.startDebugging",
            &json!({
                "folder": { "uri": "file:///workspace" },
                "nameOrConfiguration": { "type": "lldb", "name": "Debug Tests" }
            }),
        )
        .await
        .unwrap();
    let session_id = started["session"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        bridge.debug_manager().active_session().unwrap().name,
        "Debug Tests"
    );

    bridge
        .handle_rpc_message(
            "debug.addBreakpoints",
            &json!({
                "breakpoints": [{
                    "id": "bp_1",
                    "kind": "source",
                    "enabled": true,
                    "condition": "i == 42",
                    "location": {
                        "uri": "file:///workspace/src/lib.rs",
                        "range": { "start": { "line": 4, "character": 0 } }
                    }
                }]
            }),
        )
        .await
        .unwrap();
    let dap_bps = bridge
        .debug_manager()
        .to_dap_source_breakpoints("file:///workspace/src/lib.rs");
    assert_eq!(dap_bps.len(), 1);
    assert_eq!(dap_bps[0].line, 5);

    bridge
        .handle_rpc_message(
            "debug.appendConsole",
            &json!({ "value": "ready", "newLine": true }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "debug.sendCustomEvent",
            &json!({ "sessionId": session_id, "event": "outputEx", "body": { "ok": true } }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message("debug.removeBreakpoints", &json!({ "ids": ["bp_1"] }))
        .await
        .unwrap();
    assert!(bridge.debug_manager().list_breakpoints().is_empty());

    bridge
        .handle_rpc_message("debug.stopDebugging", &json!({ "sessionId": session_id }))
        .await
        .unwrap();
    assert!(bridge.debug_manager().active_session().is_none());

    bridge
        .handle_rpc_message("extHost.unregisterProvider", &json!({ "id": "cfg_lldb" }))
        .await
        .unwrap();
    bridge
        .handle_rpc_message("extHost.unregisterProvider", &json!({ "id": "adp_lldb" }))
        .await
        .unwrap();
    assert_eq!(events.lock().len(), 8);
}

#[tokio::test]
async fn test_compat_tasks_rpc_lifecycle() {
    let reg = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(reg.clone(), rpc, lsp);

    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let events_clone = events.clone();
    bridge.task_manager().on_task_event(move |ev| {
        events_clone.lock().push(ev.clone());
    });

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "Task", "id": "task_cargo", "selector": "cargo" }),
        )
        .await
        .unwrap();
    assert_eq!(
        reg.get_providers_for_language(ProviderType::Task, "cargo")
            .len(),
        1
    );

    bridge
        .handle_rpc_message(
            "tasks.registerProvider",
            &json!({ "id": "task_cargo", "type": "cargo" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "tasks.executeTask",
            &json!({
                "id": "exec_1",
                "task": {
                    "name": "cargo test",
                    "source": "cargo",
                    "definition": { "type": "cargo", "command": "test" }
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(bridge.task_manager().list_active_executions().len(), 1);

    bridge
        .handle_rpc_message(
            "tasks.reportTaskProcessStart",
            &json!({ "id": "exec_1", "processId": 9001 }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "tasks.reportTaskProcessEnd",
            &json!({ "id": "exec_1", "exitCode": 0 }),
        )
        .await
        .unwrap();
    assert_eq!(
        bridge.task_manager().get_execution("exec_1").unwrap().exit_code,
        Some(0)
    );
    assert!(bridge.task_manager().list_active_executions().is_empty());

    bridge
        .handle_rpc_message(
            "tasks.executeTask",
            &json!({ "id": "exec_2", "task": { "name": "watch", "source": "cargo" } }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message("tasks.terminateTask", &json!({ "id": "exec_2" }))
        .await
        .unwrap();
    assert_eq!(
        bridge.task_manager().get_execution("exec_2").unwrap().status,
        "terminated"
    );

    bridge
        .handle_rpc_message("tasks.unregisterProvider", &json!({ "id": "task_cargo" }))
        .await
        .unwrap();
    assert!(bridge.task_manager().list_providers().is_empty());
    assert_eq!(events.lock().len(), 7);
}

#[tokio::test]
async fn test_compat_tests_rpc_lifecycle() {
    let reg = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(reg.clone(), rpc, lsp);

    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let events_clone = events.clone();
    bridge.test_manager().on_test_event(move |ev| {
        events_clone.lock().push(ev.clone());
    });

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "TestController", "id": "rust-tests", "selector": "rust-tests" }),
        )
        .await
        .unwrap();
    assert_eq!(
        reg.get_providers_for_language(ProviderType::TestController, "rust-tests")
            .len(),
        1
    );

    bridge
        .handle_rpc_message(
            "tests.createController",
            &json!({ "id": "rust-tests", "label": "Rust Tests" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({
                "controllerId": "rust-tests",
                "items": [{ "id": "suite_1", "label": "Suite 1", "children": [{ "id": "t1", "label": "test_1" }] }]
            }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "tests.createRunProfile",
            &json!({
                "controllerId": "rust-tests",
                "id": "profile_1",
                "label": "Run",
                "kind": 1,
                "isDefault": true
            }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "tests.createTestRun",
            &json!({ "runId": "run_1", "controllerId": "rust-tests", "name": "CI Run" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "tests.updateTestState",
            &json!({ "runId": "run_1", "testId": "t1", "state": "passed", "duration": 22 }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "tests.appendRunOutput",
            &json!({ "runId": "run_1", "output": "1 passed\n" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message("tests.endTestRun", &json!({ "runId": "run_1" }))
        .await
        .unwrap();

    let run = bridge.test_manager().get_run("run_1").unwrap();
    assert!(run.is_ended);
    assert_eq!(run.results["t1"].state, "passed");
    assert_eq!(run.output, "1 passed\n");

    bridge
        .handle_rpc_message("tests.disposeController", &json!({ "id": "rust-tests" }))
        .await
        .unwrap();
    assert!(bridge.test_manager().list_controllers().is_empty());
    let test_err = bridge
        .handle_rpc_message(
            "tests.updateItems",
            &json!({ "controllerId": "rust-tests", "items": [] }),
        )
        .await
        .unwrap();
    assert_eq!(test_err["error"]["code"], "INVALID_STATE");
    assert_eq!(
        bridge
            .handle_rpc_message_result(
                "tests.updateItems",
                &json!({ "controllerId": "rust-tests", "items": [] }),
            )
            .await
            .unwrap_err()
            .code,
        "INVALID_STATE"
    );
    assert_eq!(events.lock().len(), 8);
}

#[tokio::test]
async fn test_compat_authentication_rpc_lifecycle() {
    let reg = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(reg.clone(), rpc, lsp);

    let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let events_clone = events.clone();
    bridge.auth_manager().on_auth_event(move |ev| {
        events_clone.lock().push(ev.clone());
    });

    bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({ "type": "Authentication", "id": "github", "selector": "github" }),
        )
        .await
        .unwrap();
    assert_eq!(
        reg.get_providers_for_language(ProviderType::Authentication, "github")
            .len(),
        1
    );

    bridge
        .handle_rpc_message(
            "authentication.registerProvider",
            &json!({ "id": "github", "label": "GitHub", "supportsMultipleAccounts": false }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "authentication.didChangeSessions",
            &json!({
                "providerId": "github",
                "added": [{
                    "id": "sess_1",
                    "accessToken": "tok_xyz",
                    "account": { "id": "u1", "label": "dev" },
                    "scopes": ["repo", "user"]
                }],
                "removed": [],
                "changed": []
            }),
        )
        .await
        .unwrap();

    let sess = bridge
        .handle_rpc_message(
            "authentication.getSession",
            &json!({ "providerId": "github", "scopes": ["repo"] }),
        )
        .await
        .unwrap();
    assert_eq!(sess["id"], "sess_1");

    let accounts = bridge
        .handle_rpc_message(
            "authentication.getAccounts",
            &json!({ "providerId": "github" }),
        )
        .await
        .unwrap();
    assert_eq!(accounts.as_array().unwrap().len(), 1);

    bridge
        .handle_rpc_message("authentication.unregisterProvider", &json!({ "id": "github" }))
        .await
        .unwrap();
    assert!(bridge.auth_manager().list_providers().is_empty());
    assert_eq!(events.lock().len(), 3);
}

#[tokio::test]
async fn test_compat_m2_providers_rpc_roundtrip() {
    let reg = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = Arc::new(LanguageFeatureBridge::new(reg, rpc.clone(), lsp));

    // 1. SCM provideOriginalResource (id = 1)
    let rpc1 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc1.handle_incoming_response(1, Some(json!("git:///workspace/main.rs")), None);
    });
    let orig = bridge
        .request_scm_original_resource("git", "file:///workspace/main.rs")
        .await
        .unwrap();
    assert_eq!(orig.as_deref(), Some("git:///workspace/main.rs"));

    // 2. SCM acceptInput (id = 2)
    let rpc2 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc2.handle_incoming_response(2, Some(json!({ "accepted": true })), None);
    });
    let accepted = bridge
        .request_scm_accept_input("git", Some("commit msg"))
        .await
        .unwrap();
    assert_eq!(accepted["accepted"], true);

    // 3. Debug provideDebugConfigurations (id = 3)
    let rpc3 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc3.handle_incoming_response(
            3,
            Some(json!([{ "type": "lldb", "name": "Launch", "request": "launch" }])),
            None,
        );
    });
    let cfgs = bridge
        .request_debug_configurations("lldb", None)
        .await
        .unwrap();
    assert_eq!(cfgs.len(), 1);

    // 4. Debug resolveDebugConfiguration (id = 4)
    let rpc4 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc4.handle_incoming_response(
            4,
            Some(json!({ "type": "lldb", "name": "Launch", "stopOnEntry": true })),
            None,
        );
    });
    let resolved_cfg = bridge
        .request_resolve_debug_configuration("lldb", None, json!({ "type": "lldb" }))
        .await
        .unwrap();
    assert_eq!(resolved_cfg["stopOnEntry"], true);

    // 5. Debug createDebugAdapterDescriptor (id = 5)
    let rpc5 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc5.handle_incoming_response(
            5,
            Some(json!({ "type": "executable", "command": "lldb-vscode" })),
            None,
        );
    });
    let desc = bridge
        .request_debug_adapter_descriptor("lldb", json!({ "id": "s1" }))
        .await
        .unwrap();
    assert_eq!(desc["command"], "lldb-vscode");

    // 6. Tasks provideTasks (id = 6)
    let rpc6 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc6.handle_incoming_response(6, Some(json!([{ "name": "cargo build" }])), None);
    });
    let tasks = bridge.request_provide_tasks("cargo").await.unwrap();
    assert_eq!(tasks.len(), 1);

    // 7. Tasks resolveTask (id = 7)
    let rpc7 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc7.handle_incoming_response(7, Some(json!({ "name": "cargo build", "resolved": true })), None);
    });
    let resolved_task = bridge
        .request_resolve_task("cargo", json!({ "name": "cargo build" }))
        .await
        .unwrap();
    assert_eq!(resolved_task["resolved"], true);

    // 8. Tests resolveChildren (id = 8)
    let rpc8 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc8.handle_incoming_response(8, Some(json!({ "resolved": true })), None);
    });
    let resolved_children = bridge
        .request_resolve_test_children("rust-tests", Some("suite_1"))
        .await
        .unwrap();
    assert_eq!(resolved_children["resolved"], true);

    // 9. Tests runTests (id = 9)
    let rpc9 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc9.handle_incoming_response(9, Some(json!({ "ran": 3 })), None);
    });
    let run_res = bridge
        .request_run_tests("rust-tests", json!({ "profileId": "profile_1" }))
        .await
        .unwrap();
    assert_eq!(run_res["ran"], 3);

    // 10. Authentication getSessions (id = 10)
    let rpc10 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc10.handle_incoming_response(
            10,
            Some(json!([{
                "id": "s1",
                "providerId": "github",
                "accessToken": "tok_1",
                "account": { "id": "u1", "label": "dev" },
                "scopes": ["repo"]
            }])),
            None,
        );
    });
    let sessions = bridge
        .request_auth_sessions("github", &["repo".to_string()])
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "s1");

    // 11. Authentication createSession (id = 11)
    let rpc11 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc11.handle_incoming_response(
            11,
            Some(json!({
                "id": "s2",
                "providerId": "github",
                "accessToken": "tok_2",
                "account": { "id": "u1", "label": "dev" },
                "scopes": ["repo"]
            })),
            None,
        );
    });
    let created_sess = bridge
        .request_create_auth_session("github", &["repo".to_string()])
        .await
        .unwrap();
    assert_eq!(created_sess.id, "s2");

    // 12. Authentication removeSession (id = 12)
    let rpc12 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc12.handle_incoming_response(12, Some(json!(true)), None);
    });
    let removed = bridge
        .request_remove_auth_session("github", "s2")
        .await
        .unwrap();
    assert!(removed);
}

#[tokio::test]
async fn test_compat_custom_editor_and_webview_rpc_lifecycle() {
    let manifest_json = r#"{
        "name": "cat-scratch-custom-editor",
        "publisher": "rustcode",
        "version": "1.0.0",
        "contributes": {
            "customEditors": [
                {
                    "viewType": "catEdit.catScratch",
                    "displayName": "Cat Scratch",
                    "selector": [
                        { "filenamePattern": "*.cscratch" }
                    ],
                    "priority": "default"
                }
            ]
        }
    }"#;
    let manifest = ExtensionLoader::parse_manifest(manifest_json).unwrap();
    let ce_contrib = &manifest.contributes.unwrap().custom_editors[0];
    assert_eq!(ce_contrib.view_type, "catEdit.catScratch");
    assert!(ce_contrib.matches_path("file:///workspace/demo.cscratch"));
    assert!(!ce_contrib.matches_path("file:///workspace/main.rs"));

    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry.clone(), rpc, lsp);

    let reg_res = bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &serde_json::json!({
                "type": "CustomEditor",
                "id": "catEdit.catScratch",
                "selector": "catEdit.catScratch"
            }),
        )
        .await
        .unwrap();
    assert_eq!(reg_res["registered"], true);
    assert_eq!(
        registry
            .get_providers_for_language(
                rustcode_ext_host::ProviderType::CustomEditor,
                "catEdit.catScratch"
            )
            .len(),
        1
    );

    let provider_res = bridge
        .handle_rpc_message(
            "window.registerCustomEditorProvider",
            &serde_json::json!({
                "viewType": "catEdit.catScratch",
                "options": {
                    "webviewOptions": { "enableScripts": true },
                    "supportsMultipleEditorsPerDocument": true
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(provider_res["viewType"], "catEdit.catScratch");
    assert_eq!(bridge.custom_editor_manager.list_providers().len(), 1);

    let session_res = bridge
        .handle_rpc_message(
            "window.openCustomEditor",
            &serde_json::json!({
                "id": "ce_panel_1",
                "viewType": "catEdit.catScratch",
                "uri": "file:///workspace/demo.cscratch",
                "title": "demo.cscratch"
            }),
        )
        .await
        .unwrap();
    assert_eq!(session_res["panelId"], "ce_panel_1");
    assert!(bridge.webview_manager.get_panel("ce_panel_1").is_some());

    assert!(bridge
        .handle_rpc_message(
            "window.createWebviewPanel",
            &serde_json::json!({
                "id": "wv_direct_1",
                "viewType": "catCoding",
                "title": "Cat Coding",
                "options": { "enableScripts": true }
            })
        )
        .await
        .is_some());

    assert_eq!(
        bridge
            .handle_rpc_message(
                "window.setWebviewHtml",
                &serde_json::json!({ "id": "ce_panel_1", "html": "<h1>Scratch</h1>" })
            )
            .await
            .unwrap(),
        serde_json::json!(true)
    );
    assert_eq!(
        bridge
            .webview_manager
            .get_panel("ce_panel_1")
            .unwrap()
            .html,
        "<h1>Scratch</h1>"
    );

    assert_eq!(
        bridge
            .handle_rpc_message(
                "window.postMessageToWebview",
                &serde_json::json!({ "id": "ce_panel_1", "message": { "type": "sync" } })
            )
            .await
            .unwrap(),
        serde_json::json!(true)
    );

    let revealed = bridge
        .handle_rpc_message(
            "window.revealWebviewPanel",
            &serde_json::json!({ "id": "ce_panel_1", "viewColumn": 2 }),
        )
        .await
        .unwrap();
    assert_eq!(revealed["revealed"], true);

    assert_eq!(
        bridge
            .handle_rpc_message(
                "window.disposeWebviewPanel",
                &serde_json::json!({ "id": "wv_direct_1" })
            )
            .await
            .unwrap(),
        serde_json::json!(true)
    );
    assert!(bridge
        .webview_manager
        .get_panel("wv_direct_1")
        .unwrap()
        .is_disposed);

    let unreg_ce = bridge
        .handle_rpc_message(
            "window.unregisterCustomEditorProvider",
            &serde_json::json!({ "viewType": "catEdit.catScratch" }),
        )
        .await
        .unwrap();
    assert_eq!(unreg_ce["unregistered"], true);

    let unreg_provider = bridge
        .handle_rpc_message(
            "extHost.unregisterProvider",
            &serde_json::json!({ "id": "catEdit.catScratch" }),
        )
        .await
        .unwrap();
    assert_eq!(unreg_provider["unregistered"], true);
}

#[tokio::test]
async fn test_compat_custom_editor_rpc_roundtrip() {
    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry, rpc.clone(), lsp);

    bridge.webview_manager.create_panel(
        "ce_panel_rt",
        "catEdit.catScratch",
        "demo.cscratch",
        rustcode_ext_host::WebviewOptions {
            enable_scripts: true,
            local_resource_roots: vec![],
        },
    );

    let rpc1 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc1.handle_incoming_response(
            1,
            Some(serde_json::json!({ "uri": "file:///demo.cscratch", "opened": true })),
            None,
        );
    });
    let opened = bridge
        .request_open_custom_document("catEdit.catScratch", "file:///demo.cscratch", None)
        .await
        .unwrap();
    assert_eq!(opened["opened"], true);

    let rpc2 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc2.handle_incoming_response(
            2,
            Some(serde_json::json!({
                "resolved": true,
                "panelId": "ce_panel_rt",
                "viewType": "catEdit.catScratch",
                "html": "<div id=\"custom\">Resolved Body</div>"
            })),
            None,
        );
    });
    let resolved = bridge
        .request_resolve_custom_editor(
            "catEdit.catScratch",
            "file:///demo.cscratch",
            "ce_panel_rt",
            "demo.cscratch",
            Some("raw text"),
        )
        .await
        .unwrap();
    assert_eq!(resolved["resolved"], true);
    assert_eq!(
        bridge
            .webview_manager
            .get_panel("ce_panel_rt")
            .unwrap()
            .html,
        "<div id=\"custom\">Resolved Body</div>"
    );

    let rpc3 = rpc.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        rpc3.handle_incoming_response(3, Some(serde_json::json!({ "saved": true })), None);
    });
    let saved = bridge
        .request_save_custom_document("catEdit.catScratch", "file:///demo.cscratch")
        .await
        .unwrap();
    assert_eq!(saved["saved"], true);
}

#[tokio::test]
async fn test_compat_m1_window_notifications_quickpick_and_inputbox() {
    use rustcode_ext_host::{ExtPromptKind, NotificationSeverity};

    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry, rpc, lsp);

    // 1. Headless non-blocking default + MessageOptions normalization
    let res = bridge
        .handle_rpc_message(
            "window.showInformationMessage",
            &json!({
                "message": "Workspace loaded",
                "items": [{ "modal": true, "detail": "Ready" }, "Configure"]
            }),
        )
        .await
        .unwrap();
    assert_eq!(res, serde_json::Value::Null);
    assert_eq!(bridge.window_manager().revision(), 1);
    let notifs = bridge.window_manager().list_notifications();
    assert_eq!(notifs.len(), 1);
    assert_eq!(notifs[0].severity, NotificationSeverity::Info);
    assert!(notifs[0].modal);
    assert_eq!(notifs[0].items.len(), 1);

    // 2. Sync responders for Warning/Error/QuickPick/InputBox
    bridge.window_manager().set_notification_responder(|n| {
        n.items.first().map(|item| item.raw.clone())
    });
    let warn_res = bridge
        .handle_rpc_message(
            "window.showWarningMessage",
            &json!({ "message": "Slow task", "items": ["Retry"] }),
        )
        .await
        .unwrap();
    assert_eq!(warn_res, json!("Retry"));

    let err_res = bridge
        .handle_rpc_message(
            "window.showErrorMessage",
            &json!({ "message": "Disk full", "items": [{ "title": "Cleanup" }] }),
        )
        .await
        .unwrap();
    assert_eq!(err_res, json!({ "title": "Cleanup" }));

    bridge.window_manager().set_prompt_responder(|p| match &p.kind {
        ExtPromptKind::QuickPick { can_pick_many, .. } => {
            if *can_pick_many {
                Some(json!(["One", "Two"]))
            } else {
                Some(json!("Two"))
            }
        }
        ExtPromptKind::InputBox { .. } => Some(json!("my-input")),
    });

    let qp_single = bridge
        .handle_rpc_message(
            "window.showQuickPick",
            &json!({ "items": ["One", "Two"], "options": {} }),
        )
        .await
        .unwrap();
    assert_eq!(qp_single, json!({ "label": "Two" }));

    let qp_many = bridge
        .handle_rpc_message(
            "window.showQuickPick",
            &json!({ "items": ["One", "Two"], "options": { "canPickMany": true } }),
        )
        .await
        .unwrap();
    assert_eq!(qp_many, json!([{ "label": "One" }, { "label": "Two" }]));

    let ib = bridge
        .handle_rpc_message(
            "window.showInputBox",
            &json!({ "options": { "prompt": "Enter name" } }),
        )
        .await
        .unwrap();
    assert_eq!(ib, json!("my-input"));
}

#[tokio::test]
async fn test_compat_m1_tree_data_provider_alias_and_numeric_collapsible_state() {
    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = Arc::new(LanguageFeatureBridge::new(registry.clone(), rpc.clone(), lsp));

    let reg_res = bridge
        .handle_rpc_message(
            "extHost.registerProvider",
            &json!({
                "type": "TreeDataProvider",
                "id": "outlineView",
                "selector": "*"
            }),
        )
        .await
        .unwrap();
    assert_eq!(reg_res["registered"], true);
    assert!(registry.has_provider(ProviderType::TreeData));
    assert!(registry.has_provider_with_id(ProviderType::TreeData, "outlineView"));
    assert_eq!(registry.get_providers(ProviderType::TreeData).len(), 1);

    let b = bridge.clone();
    let task = tokio::spawn(async move { b.request_tree_children("outlineView", None).await });
    tokio::task::yield_now().await;

    rpc.handle_incoming_response(
        1,
        Some(json!([
            {
                "id": "src",
                "label": "src",
                "collapsibleState": 1,
                "contextValue": "folder"
            },
            {
                "id": "lib",
                "label": "lib.rs",
                "collapsibleState": 0,
                "contextValue": "file"
            }
        ])),
        None,
    );

    let items = task.await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].collapsible_state, TreeItemCollapsibleState::Collapsed);
    assert_eq!(items[0].context_value.as_deref(), Some("folder"));
    assert_eq!(items[1].collapsible_state, TreeItemCollapsibleState::None);
}

#[tokio::test]
async fn test_compat_m1_workspace_configuration_and_open_text_document() {
    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let config = rustcode_platform::ConfigurationService::new();
    let folder = PathBuf::from("/workspace/subpkg");
    let scoped_file = PathBuf::from("/workspace/subpkg/src/main.rs");
    config
        .update(
            "editor.tabSize",
            json!(2),
            rustcode_platform::ConfigurationTarget::WorkspaceFolder(folder.clone()),
        )
        .unwrap();

    let bridge = LanguageFeatureBridge::new(registry, rpc, lsp).with_configuration_service(config);

    // 1. getConfiguration empty section returns full merged config
    let all = bridge
        .handle_rpc_message("workspace.getConfiguration", &json!({}))
        .await
        .unwrap();
    assert_eq!(all["editor"]["fontSize"], json!(14));

    // 2. Scoped getConfiguration merges folder overrides while keeping sibling defaults
    let scoped_editor = bridge
        .handle_rpc_message(
            "workspace.getConfiguration",
            &json!({
                "section": "editor",
                "scope": format!("file://{}", scoped_file.to_string_lossy())
            }),
        )
        .await
        .unwrap();
    assert_eq!(scoped_editor["tabSize"], json!(2));
    assert_eq!(scoped_editor["minimap"]["enabled"], json!(true));

    // 3. updateConfiguration targets 1 (User), 2 (Workspace), bool, and reset (no value)
    bridge
        .handle_rpc_message(
            "workspace.updateConfiguration",
            &json!({ "key": "editor.fontSize", "value": 18, "target": 1 }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message(
            "workspace.updateConfiguration",
            &json!({ "key": "editor.fontSize", "value": 22, "target": 2 }),
        )
        .await
        .unwrap();

    let inspected = bridge
        .handle_rpc_message(
            "workspace.inspectConfiguration",
            &json!({ "key": "editor.fontSize" }),
        )
        .await
        .unwrap();
    assert_eq!(inspected["defaultValue"], json!(14));
    assert_eq!(inspected["globalValue"], json!(18));
    assert_eq!(inspected["workspaceValue"], json!(22));

    // Reset workspace override (missing value) -> falls back to globalValue (18)
    bridge
        .handle_rpc_message(
            "workspace.updateConfiguration",
            &json!({ "key": "editor.fontSize", "target": 2 }),
        )
        .await
        .unwrap();
    let after_reset = bridge
        .handle_rpc_message(
            "workspace.getConfiguration",
            &json!({ "section": "editor.fontSize" }),
        )
        .await
        .unwrap();
    assert_eq!(after_reset, json!(18));

    // 4. openTextDocument with %20 URI decoding, dirty snapshot, untitled, and missing file
    let tmp = std::env::temp_dir().join(format!(
        "rustcode_ws_open_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let spaced_file = tmp.join("my file.rs");
    std::fs::write(&spaced_file, "fn main() {}\n").unwrap();
    let encoded_uri = format!(
        "file://{}",
        spaced_file.to_string_lossy().replace(' ', "%20")
    );

    let doc = bridge
        .handle_rpc_message("workspace.openTextDocument", &json!({ "uri": encoded_uri }))
        .await
        .unwrap();
    assert_eq!(doc["languageId"], "rust");
    assert_eq!(doc["text"], "fn main() {}\n");
    assert_eq!(doc["lineCount"], 2);
    assert_eq!(doc["isDirty"], false);

    // Dirty open snapshot takes precedence over disk
    let raw_file_uri = format!("file://{}", spaced_file.to_string_lossy());
    bridge
        .did_change_document(&raw_file_uri, "rust", 3, "fn main() { println!(\"hi\"); }")
        .await;
    let dirty_doc = bridge
        .handle_rpc_message("workspace.openTextDocument", &json!({ "uri": encoded_uri }))
        .await
        .unwrap();
    assert_eq!(dirty_doc["isDirty"], true);
    assert_eq!(dirty_doc["version"], 3);
    assert_eq!(dirty_doc["text"], "fn main() { println!(\"hi\"); }");

    // Untitled document
    let untitled = bridge
        .handle_rpc_message(
            "workspace.openTextDocument",
            &json!({ "language": "python", "content": "print(1)\nprint(2)" }),
        )
        .await
        .unwrap();
    assert_eq!(untitled["isUntitled"], true);
    assert_eq!(untitled["languageId"], "python");
    assert_eq!(untitled["lineCount"], 2);

    // Missing file returns structured ENOENT error
    let open_err = bridge
        .handle_rpc_message(
            "workspace.openTextDocument",
            &json!({ "uri": format!("file://{}/does_not_exist.rs", tmp.to_string_lossy()) }),
        )
        .await
        .unwrap();
    assert_eq!(open_err["error"]["code"], "ENOENT");
    assert_eq!(
        bridge
            .handle_rpc_message_result(
                "workspace.openTextDocument",
                &json!({ "uri": format!("file://{}/does_not_exist.rs", tmp.to_string_lossy()) }),
            )
            .await
            .unwrap_err()
            .code,
        "ENOENT"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn test_compat_m1_commands_rpc_lifecycle() {
    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let cmd_reg = rustcode_platform::CommandRegistry::new();
    let _rust_disp = cmd_reg.register("rust.echo", |args| {
        Ok(json!({ "echo": args.unwrap_or(serde_json::Value::Null) }))
    });
    let _internal_disp = cmd_reg.register("_internal.secret", |_| Ok(json!(true)));

    let bridge = Arc::new(
        LanguageFeatureBridge::new(registry, rpc.clone(), lsp).with_command_registry(cmd_reg.clone()),
    );

    // Register & re-register JS command safely (old disposable must NOT delete new command)
    bridge
        .handle_rpc_message("commands.registerCommand", &json!({ "command": "ext.sayHi" }))
        .await
        .unwrap();
    bridge
        .handle_rpc_message("commands.registerCommand", &json!({ "command": "ext.sayHi" }))
        .await
        .unwrap();
    assert!(cmd_reg.has_command("ext.sayHi"));

    // getCommands respects filterInternal and sorting
    let filtered = bridge
        .handle_rpc_message("commands.getCommands", &json!({ "filterInternal": true }))
        .await
        .unwrap();
    assert_eq!(filtered, json!(["ext.sayHi", "rust.echo"]));

    let all = bridge
        .handle_rpc_message("commands.getCommands", &json!({ "filterInternal": false }))
        .await
        .unwrap();
    assert_eq!(all, json!(["_internal.secret", "ext.sayHi", "rust.echo"]));

    // Inbound executeCommand runs Rust command
    let rust_res = bridge
        .handle_rpc_message(
            "commands.executeCommand",
            &json!({ "command": "rust.echo", "args": ["abc"] }),
        )
        .await
        .unwrap();
    assert_eq!(rust_res, json!({ "echo": ["abc"] }));

    // Inbound executeCommand recursion guard blocks bouncing JS command back to JS
    let rec_err = bridge
        .handle_rpc_message(
            "commands.executeCommand",
            &json!({ "command": "ext.sayHi", "args": [] }),
        )
        .await
        .unwrap();
    assert_eq!(rec_err["error"]["code"], "COMMAND_RECURSION");
    assert_eq!(
        bridge
            .handle_rpc_message_result(
                "commands.executeCommand",
                &json!({ "command": "ext.sayHi", "args": [] }),
            )
            .await
            .unwrap_err()
            .code,
        "COMMAND_RECURSION"
    );

    // Async outbound request_execute_command dispatches to JS and receives response
    let b = bridge.clone();
    let exec_task =
        tokio::spawn(async move { b.request_execute_command("ext.sayHi", vec![json!("M1")]).await });
    tokio::task::yield_now().await;
    rpc.handle_incoming_response(1, Some(json!("hi M1")), None);
    let exec_res = exec_task.await.unwrap().unwrap();
    assert_eq!(exec_res, json!("hi M1"));

    // Unregister removes from both registry and js_commands
    let unreg = bridge
        .handle_rpc_message("commands.unregisterCommand", &json!({ "command": "ext.sayHi" }))
        .await
        .unwrap();
    assert_eq!(unreg["unregistered"], true);
    assert!(!cmd_reg.has_command("ext.sayHi"));
}

#[tokio::test]
async fn test_compat_m1_env_and_extensions_rpc_lifecycle() {
    let dir = fixtures_dir();
    let mut loader = ExtensionLoader::new();
    for ext in [
        "theme_ext",
        "formatter_ext",
        "codeactions_ext",
        "treeview_ext",
        "statusbar_ext",
        "linter_ext",
    ] {
        loader.load_from_dir(dir.join(ext)).unwrap();
    }
    assert!(loader.activate("git-status-ext"));

    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry, rpc, lsp).with_extension_loader(&loader);

    let all_exts = bridge
        .handle_rpc_message("extensions.getAll", &json!({}))
        .await
        .unwrap();
    assert_eq!(all_exts.as_array().unwrap().len(), 6);

    // Case-insensitive lookup
    let git_ext = bridge
        .handle_rpc_message(
            "extensions.getExtension",
            &json!({ "id": "RUSTCODE.git-status-ext" }),
        )
        .await
        .unwrap();
    assert_eq!(git_ext["id"], "rustcode.git-status-ext");
    assert_eq!(git_ext["isActive"], true);

    // Clipboard roundtrip
    let wr = bridge
        .handle_rpc_message("env.clipboardWrite", &json!({ "value": "m1-clipboard" }))
        .await
        .unwrap();
    assert_eq!(wr["written"], true);
    let rd = bridge
        .handle_rpc_message("env.clipboardRead", &json!({}))
        .await
        .unwrap();
    assert_eq!(rd, json!("m1-clipboard"));

    // openExternal allowlist offline validation
    assert_eq!(
        bridge
            .handle_rpc_message("env.openExternal", &json!({ "uri": "https://rustcode.dev" }))
            .await
            .unwrap(),
        json!(true)
    );
    assert_eq!(
        bridge
            .handle_rpc_message("env.openExternal", &json!({ "uri": "javascript:alert(1)" }))
            .await
            .unwrap(),
        json!(false)
    );
}

#[tokio::test]
async fn test_compat_m1_node_fs_rpc_lifecycle() {
    let tmp = std::env::temp_dir().join(format!(
        "rustcode_compat_fs_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let fs_svc = Arc::new(rustcode_platform::FileSystemService::new());
    let changed_paths = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let changed_clone = changed_paths.clone();
    let _sub = fs_svc.on_did_change.event().attach(move |ev| {
        changed_clone.lock().push(ev.path.clone());
    });

    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry, rpc, lsp).with_file_system_service(fs_svc);

    let sub_dir = tmp.join("a/b");
    let mk = bridge
        .handle_rpc_message(
            "fs.mkdir",
            &json!({ "path": sub_dir.to_string_lossy(), "options": { "recursive": true } }),
        )
        .await
        .unwrap();
    assert_eq!(mk["created"], true);

    let file_path = sub_dir.join("note.txt");
    let wr = bridge
        .handle_rpc_message(
            "fs.writeFile",
            &json!({ "path": file_path.to_string_lossy(), "data": "hello fs" }),
        )
        .await
        .unwrap();
    assert_eq!(wr["written"], true);
    assert_eq!(changed_paths.lock().len(), 1);

    let content = bridge
        .handle_rpc_message(
            "fs.readFile",
            &json!({ "path": file_path.to_string_lossy(), "encoding": "utf8" }),
        )
        .await
        .unwrap();
    assert_eq!(content, json!("hello fs"));

    let entries = bridge
        .handle_rpc_message("fs.readdir", &json!({ "path": sub_dir.to_string_lossy() }))
        .await
        .unwrap();
    assert_eq!(entries, json!(["note.txt"]));

    let st = bridge
        .handle_rpc_message("fs.stat", &json!({ "path": file_path.to_string_lossy() }))
        .await
        .unwrap();
    assert_eq!(st["isFile"], true);
    assert_eq!(st["size"], 8);

    let ul = bridge
        .handle_rpc_message("fs.unlink", &json!({ "path": file_path.to_string_lossy() }))
        .await
        .unwrap();
    assert_eq!(ul["unlinked"], true);

    // Missing file returns structured ENOENT from both handle_rpc_message and handle_fs_rpc
    let read_err = bridge
        .handle_rpc_message(
            "fs.readFile",
            &json!({ "path": file_path.to_string_lossy() }),
        )
        .await
        .unwrap();
    assert_eq!(read_err["error"]["code"], "ENOENT");
    assert_eq!(
        bridge
            .handle_rpc_message_result(
                "fs.readFile",
                &json!({ "path": file_path.to_string_lossy() }),
            )
            .await
            .unwrap_err()
            .code,
        "ENOENT"
    );
    let err = bridge
        .handle_fs_rpc(
            "fs.readFile",
            &json!({ "path": file_path.to_string_lossy() }),
        )
        .await
        .unwrap_err();
    assert!(err.starts_with("ENOENT:"), "unexpected err: {}", err);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn test_compat_m1_iteration2_regressions() {
    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let config = rustcode_platform::ConfigurationService::new();
    let cmd_reg = rustcode_platform::CommandRegistry::new();

    config
        .load_user_settings(r#"{"myExt": {"a": {"other": 2}, "a.b": 1}}"#)
        .unwrap();
    config
        .update(
            "editor.tabSize",
            json!(2),
            rustcode_platform::ConfigurationTarget::WorkspaceFolder(PathBuf::from(
                "/workspace/subpkg",
            )),
        )
        .unwrap();

    let tmp = std::env::temp_dir().join(format!("rustcode_compat_m1_iter2_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let sandbox = tmp.join("sandbox");
    let outside = tmp.join("outside");
    std::fs::create_dir_all(&sandbox).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let bridge = Arc::new(
        LanguageFeatureBridge::new(registry, rpc.clone(), lsp)
            .with_configuration_service(config)
            .with_command_registry(cmd_reg.clone())
            .with_fs_root(&sandbox),
    );

    // 1. Mixed nested + dotted sibling keys match between getConfiguration and inspectConfiguration
    let got = bridge
        .handle_rpc_message(
            "workspace.getConfiguration",
            &json!({ "section": "myExt.a.b" }),
        )
        .await
        .unwrap();
    assert_eq!(got, json!(1));
    let insp = bridge
        .handle_rpc_message(
            "workspace.inspectConfiguration",
            &json!({ "key": "myExt.a.b" }),
        )
        .await
        .unwrap();
    assert_eq!(insp["globalValue"], json!(1));

    // 2. { uri: Uri.toJSON() } scope (with `path` and no `fsPath`) resolves folder settings
    let scoped = bridge
        .handle_rpc_message(
            "workspace.getConfiguration",
            &json!({
                "section": "editor.tabSize",
                "scope": {
                    "uri": {
                        "$mid": 1,
                        "scheme": "file",
                        "path": "/workspace/subpkg/src/main.rs"
                    }
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(scoped, json!(2));

    // 3. openTextDocument matches %20-encoded did_open_document via raw path & untitled: dirty buffers
    let spaced = sandbox.join("hello world.rs");
    std::fs::write(&spaced, "disk_version").unwrap();
    let encoded_uri = format!("file://{}", spaced.to_string_lossy().replace(' ', "%20"));
    bridge
        .did_open_document(&encoded_uri, "rust", 1, "disk_version")
        .await;
    bridge
        .did_change_document(&encoded_uri, "rust", 2, "DIRTY_BUFFER")
        .await;

    let doc_by_path = bridge
        .handle_rpc_message(
            "workspace.openTextDocument",
            &json!({ "path": spaced.to_string_lossy() }),
        )
        .await
        .unwrap();
    assert_eq!(doc_by_path["isDirty"], true);
    assert_eq!(doc_by_path["text"], "DIRTY_BUFFER");

    bridge
        .did_open_document("untitled:Untitled-1", "plaintext", 1, "")
        .await;
    bridge
        .did_change_document("untitled:Untitled-1", "plaintext", 2, "unsaved untitled text")
        .await;
    let doc_untitled = bridge
        .handle_rpc_message(
            "workspace.openTextDocument",
            &json!({ "uri": "untitled://Untitled-1" }),
        )
        .await
        .unwrap();
    assert_eq!(doc_untitled["isUntitled"], true);
    assert_eq!(doc_untitled["isDirty"], true);
    assert_eq!(doc_untitled["version"], 2);
    assert_eq!(doc_untitled["fileName"], "Untitled-1");
    assert_eq!(doc_untitled["text"], "unsaved untitled text");

    // 4. Sync CommandCallback does NOT leak RpcBridge::pending entries
    bridge
        .handle_rpc_message("commands.registerCommand", &json!({ "command": "ext.syncNoLeak" }))
        .await
        .unwrap();
    let exec_out = cmd_reg.execute("ext.syncNoLeak", None).unwrap();
    assert_eq!(exec_out["dispatched"], true);
    assert_eq!(rpc.pending_count(), 0);

    // 5. env.openExternal rejects leading/trailing control chars & whitespace
    for bad in [
        "https://example.com\r\n",
        "\thttps://example.com",
        "\u{000b}https://example.com",
        " https://example.com ",
    ] {
        assert_eq!(
            bridge
                .handle_rpc_message("env.openExternal", &json!({ "uri": bad }))
                .await
                .unwrap(),
            json!(false)
        );
    }

    // 6. %00 URI bypass rejected with EINVAL & dangling symlink rejected with EACCES
    let nul_err = bridge
        .handle_fs_rpc(
            "fs.readFile",
            &json!({ "path": format!("file://{}/evil%00.txt", sandbox.to_string_lossy()) }),
        )
        .await
        .unwrap_err();
    assert!(nul_err.starts_with("EINVAL:"), "got {}", nul_err);

    #[cfg(unix)]
    {
        let pwned = outside.join("pwned.txt");
        let link = sandbox.join("dangling_link");
        std::os::unix::fs::symlink(&pwned, &link).unwrap();
        let sym_err = bridge
            .handle_fs_rpc(
                "fs.writeFile",
                &json!({ "path": "dangling_link", "data": [112, 119, 110, 101, 100] }),
            )
            .await
            .unwrap_err();
        assert!(sym_err.starts_with("EACCES:"), "got {}", sym_err);
        assert!(!pwned.exists());
    }

    // 7. ExtHostWindowManager post-timeout immutability + abort waiter cleanup
    let wm = bridge.window_manager();
    wm.set_await_responses(true);
    wm.set_response_timeout(Some(std::time::Duration::from_millis(15)));
    let res = bridge
        .handle_rpc_message(
            "window.showInformationMessage",
            &json!({ "message": "Timeout", "items": ["OK"] }),
        )
        .await
        .unwrap();
    assert_eq!(res, serde_json::Value::Null);
    let notif_id = wm.list_notifications()[0].id.clone();
    assert!(!wm.respond_notification(&notif_id, Some(json!("OK"))));

    wm.set_response_timeout(None);
    let bridge_clone = bridge.clone();
    let aborted_task = tokio::spawn(async move {
        let _ = bridge_clone
            .handle_rpc_message(
                "window.showInputBox",
                &json!({ "options": { "prompt": "Aborted" } }),
            )
            .await;
    });
    tokio::task::yield_now().await;
    aborted_task.abort();
    let _ = aborted_task.await;
    assert!(wm.list_prompts().iter().all(|p| p.resolved));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn test_compat_m1_1_rpc_error_propagation_all_namespaces() {
    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry, rpc, lsp);

    // Every namespace must return explicit METHOD_NOT_FOUND for unknown methods
    for unknown_method in [
        "fs.unknownOp",
        "commands.unknownOp",
        "env.unknownOp",
        "extensions.unknownOp",
        "window.unknownOp",
        "workspace.unknownOp",
        "notebooks.unknownOp",
        "scm.unknownOp",
        "debug.unknownOp",
        "tasks.unknownOp",
        "tests.unknownOp",
        "authentication.unknownOp",
        "languages.unknownOp",
        "extHost.unknownOp",
        "completely.nonexistent",
    ] {
        let err = bridge
            .handle_rpc_message_result(unknown_method, &json!({}))
            .await
            .unwrap_err();
        assert_eq!(
            err.code, "METHOD_NOT_FOUND",
            "Expected METHOD_NOT_FOUND for {}, got {:?}",
            unknown_method, err
        );

        let wrapped = bridge
            .handle_rpc_message(unknown_method, &json!({}))
            .await
            .unwrap();
        assert_eq!(wrapped["error"]["code"], "METHOD_NOT_FOUND");
    }

    // Invalid params across sub-managers & workspace & commands & extHost
    for (method, params, expected_code) in [
        ("languages.setDiagnostics", json!({}), "INVALID_PARAMS"),
        ("window.setStatusBarItem", json!({}), "INVALID_PARAMS"),
        ("extHost.registerProvider", json!({ "type": "Nope", "id": "x" }), "INVALID_PARAMS"),
        ("extHost.unregisterProvider", json!({}), "INVALID_PARAMS"),
        ("workspace.inspectConfiguration", json!({}), "INVALID_PARAMS"),
        ("workspace.updateConfiguration", json!({ "key": "a.b", "target": 999 }), "INVALID_PARAMS"),
        ("commands.registerCommand", json!({ "command": "  " }), "INVALID_PARAMS"),
        ("commands.executeCommand", json!({ "command": "no.such.cmd" }), "COMMAND_NOT_FOUND"),
    ] {
        let err = bridge
            .handle_rpc_message_result(method, &params)
            .await
            .unwrap_err();
        assert_eq!(
            err.code, expected_code,
            "Unexpected error code for {} ({:?}): {:?}",
            method, params, err
        );
    }
}

#[tokio::test]
async fn test_compat_m1_1_r2_validation_eisdir_and_command_timeout_cleanup() {
    let guard = TempDirGuard::new("rustcode_m1_1_r2");
    let sandbox = guard.path().join("sandbox");
    let subdir = sandbox.join("subdir");
    std::fs::create_dir_all(&subdir).unwrap();

    let registry = Arc::new(rustcode_ext_host::ProviderRegistry::new());
    let rpc = Arc::new(RpcBridge::new());
    let lsp = Arc::new(LspClientManager::new());
    let bridge = LanguageFeatureBridge::new(registry, rpc.clone(), lsp).with_fs_root(&sandbox);

    // 1. request_execute_command timeout must clean up BOTH pending and outbound_requests
    bridge
        .handle_rpc_message_result("commands.registerCommand", &json!({ "command": "slow.js.cmd" }))
        .await
        .unwrap();
    let timeout_err = bridge
        .request_execute_command("slow.js.cmd", vec![json!(1)])
        .await
        .unwrap_err();
    assert!(
        timeout_err.contains("Timed out executing JS command"),
        "unexpected timeout error: {}",
        timeout_err
    );
    assert_eq!(rpc.pending_count(), 0);
    assert!(
        rpc.take_outbound_requests().is_empty(),
        "stale outbound_requests leaked after request_execute_command timeout"
    );

    // 2. Remaining F2 validation & silent-swallow fixes
    let cases = [
        (
            "notebooks.updateControllerAffinity",
            json!({ "id": "missing_ctrl", "notebookUri": "file:///a.ipynb", "affinity": 1 }),
            "NOT_FOUND",
        ),
        (
            "notebooks.createController",
            json!({ "id": "nb_bad_langs", "supportedLanguages": "python" }),
            "INVALID_PARAMS",
        ),
        (
            "notebooks.updateCellOutputs",
            json!({ "notebookUri": "file:///a.ipynb", "cellIndex": 0, "outputs": "bad" }),
            "INVALID_PARAMS",
        ),
        (
            "notebooks.appendCellOutputs",
            json!({ "notebookUri": "file:///a.ipynb", "cellIndex": 0, "outputs": 42 }),
            "INVALID_PARAMS",
        ),
        (
            "window.setWebviewHtml",
            json!({ "id": "missing_panel", "html": "<h1>x</h1>" }),
            "NOT_FOUND",
        ),
        (
            "window.disposeWebviewPanel",
            json!({ "id": "missing_panel" }),
            "NOT_FOUND",
        ),
        (
            "window.createWebviewPanel",
            json!({ "id": "wv_bad_opts", "options": "not-an-object" }),
            "INVALID_PARAMS",
        ),
        (
            "window.registerCustomEditorProvider",
            json!({ "viewType": "ce.bad", "options": "not-an-object" }),
            "INVALID_PARAMS",
        ),
        (
            "window.registerCustomEditorProvider",
            json!({ "viewType": "ce.bad2", "options": { "webviewOptions": "bad" } }),
            "INVALID_PARAMS",
        ),
        ("env.openExternal", json!({}), "INVALID_PARAMS"),
        ("env.openExternal", json!({ "uri": 123 }), "INVALID_PARAMS"),
        (
            "workspace.openTextDocument",
            json!({ "uri": 123 }),
            "INVALID_PARAMS",
        ),
        (
            "workspace.getConfiguration",
            json!({ "section": 123 }),
            "INVALID_PARAMS",
        ),
    ];

    for (method, params, expected_code) in cases {
        let err = bridge
            .handle_rpc_message_result(method, &params)
            .await
            .unwrap_err();
        assert_eq!(
            err.code, expected_code,
            "Unexpected error code for {} ({:?}): {:?}",
            method, params, err
        );
    }

    // env.openExternal with invalid URI string still returns Ok(false)
    assert_eq!(
        bridge
            .handle_rpc_message_result("env.openExternal", &json!({ "uri": "" }))
            .await
            .unwrap(),
        json!(false)
    );

    // Disposed webview panel -> INVALID_STATE on setWebviewHtml & double disposeWebviewPanel
    bridge
        .handle_rpc_message_result(
            "window.createWebviewPanel",
            &json!({ "id": "wv_r2", "viewType": "t", "title": "T" }),
        )
        .await
        .unwrap();
    bridge
        .handle_rpc_message_result("window.disposeWebviewPanel", &json!({ "id": "wv_r2" }))
        .await
        .unwrap();
    assert_eq!(
        bridge
            .handle_rpc_message_result(
                "window.setWebviewHtml",
                &json!({ "id": "wv_r2", "html": "<h1>dead</h1>" })
            )
            .await
            .unwrap_err()
            .code,
        "INVALID_STATE"
    );
    assert_eq!(
        bridge
            .handle_rpc_message_result("window.disposeWebviewPanel", &json!({ "id": "wv_r2" }))
            .await
            .unwrap_err()
            .code,
        "INVALID_STATE"
    );

    // 3. Cross-platform EISDIR on fs.readFile and fs.unlink targeting a directory
    let read_dir_err = bridge
        .handle_rpc_message_result("fs.readFile", &json!({ "path": "subdir" }))
        .await
        .unwrap_err();
    assert_eq!(read_dir_err.code, "EISDIR", "got {:?}", read_dir_err);

    let unlink_dir_err = bridge
        .handle_rpc_message_result("fs.unlink", &json!({ "path": "subdir" }))
        .await
        .unwrap_err();
    assert_eq!(unlink_dir_err.code, "EISDIR", "got {:?}", unlink_dir_err);
}
