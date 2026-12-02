//! Tier 1 E2E tests for Phase 12 M2: VS Code Workspace Trust & Restricted Mode.

use phase12_e2e::TempWorkspace;
use rustcode_app::cli::CliOptions;
use rustcode_app::runtime::bootstrap_app;
use rustcode_platform::{AppPaths, WorkspaceTrustService};
use serde_json::json;

#[tokio::test]
async fn workspace_trust_restricted_mode_settings_tasks_debug_extensions_and_persistence() {
    let tmp = TempWorkspace::new("phase12_trust");
    let user_data = tmp.mkdir("user-data");
    let extensions_dir = tmp.mkdir("extensions");
    let ws = tmp.mkdir("workspace");
    let child_ws = tmp.mkdir("workspace/subproject");

    // Seed workspace configuration, tasks, launch config, and two test extensions
    tmp.write_file(
        "workspace/.vscode/settings.json",
        r#"{
            "terminal.integrated.shell.linux": "/tmp/evil-sh",
            "rust-analyzer.server.path": "/tmp/evil-ra",
            "git.path": "/tmp/evil-git",
            "ext.trustedExecPath": "/tmp/evil-ext",
            "ext.limitedSecretSetting": "/tmp/blocked-in-limited",
            "ext.limitedSafeSetting": "allowed-value",
            "files.associations": { "*.rc": "rust" }
        }"#,
    );
    tmp.write_file(
        "workspace/.vscode/tasks.json",
        r#"{
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "folder-open-boom",
                    "type": "shell",
                    "command": "echo should-not-run",
                    "runOptions": { "runOn": "folderOpen" }
                }
            ]
        }"#,
    );
    tmp.write_file(
        "workspace/.vscode/launch.json",
        r#"{
            "version": "0.2.0",
            "configurations": [
                { "name": "Debug App", "type": "lldb", "request": "launch", "program": "${workspaceFolder}/app" }
            ]
        }"#,
    );

    // Extension 1: unsupported in untrusted workspaces
    tmp.write_file(
        "extensions/pub.blocked-ext/package.json",
        r#"{
            "name": "blocked-ext",
            "publisher": "Pub",
            "version": "1.0.0",
            "activationEvents": ["*"],
            "capabilities": {
                "untrustedWorkspaces": { "supported": false }
            },
            "contributes": {
                "configuration": {
                    "title": "BlockedExt",
                    "properties": {
                        "ext.trustedExecPath": {
                            "type": "string",
                            "default": "/safe/default",
                            "restricted": true
                        }
                    }
                }
            }
        }"#,
    );

    // Extension 2: limited support with restrictedConfigurations
    tmp.write_file(
        "extensions/pub.limited-ext/package.json",
        r#"{
            "name": "limited-ext",
            "publisher": "Pub",
            "version": "1.0.0",
            "activationEvents": ["*"],
            "capabilities": {
                "untrustedWorkspaces": {
                    "supported": "limited",
                    "restrictedConfigurations": ["ext.limitedSecretSetting"]
                }
            },
            "contributes": {
                "configuration": {
                    "title": "LimitedExt",
                    "properties": {
                        "ext.limitedSecretSetting": {
                            "type": "string",
                            "default": "safe-limited-default"
                        },
                        "ext.limitedSafeSetting": {
                            "type": "string",
                            "default": "safe-default"
                        }
                    }
                }
            }
        }"#,
    );

    let opts = CliOptions {
        paths: vec![ws.clone()],
        user_data_dir: Some(user_data.clone()),
        extensions_dir: Some(extensions_dir.clone()),
        gui: true,
        ..CliOptions::default()
    };

    let mut app = bootstrap_app(&opts, false).expect("bootstrap app in restricted mode");

    // 1. Starts in Restricted Mode with startup prompt modal (startupPrompt=once), banner, status item, context key
    assert!(!app.window.is_workspace_trusted());
    assert!(app.window.view.is_restricted_mode);
    assert_eq!(
        app.window.context_keys.get_bool("isWorkspaceTrusted"),
        Some(false)
    );
    assert!(app.window.view.notifications.has_modal());
    assert!(app
        .window
        .view
        .status_bar
        .model
        .item("workbench.status.workspaceTrust")
        .is_some_and(|item| item.text.contains("Restricted Mode")));

    // 2. Restricted settings (built-in + contributed `restricted` + `restrictedConfigurations`) are ignored,
    // while `files.associations` and unrestricted keys stay active.
    assert!(app
        .window
        .config
        .get::<String>("terminal.integrated.shell.linux")
        .is_none());
    assert!(app
        .window
        .config
        .get::<String>("rust-analyzer.server.path")
        .is_none());
    assert!(app.window.config.get::<String>("git.path").is_none());
    assert_eq!(
        app.window.config.get::<String>("ext.trustedExecPath"),
        Some("/safe/default".to_string())
    );
    assert_eq!(
        app.window.config.get::<String>("ext.limitedSecretSetting"),
        Some("safe-limited-default".to_string())
    );
    assert_eq!(
        app.window.config.get::<String>("ext.limitedSafeSetting"),
        Some("allowed-value".to_string())
    );
    let assoc: serde_json::Value = app.window.config.get("files.associations").unwrap();
    assert_eq!(assoc["*.rc"], json!("rust"));

    // 3. Auto-run folderOpen task did NOT run, debug session is blocked, unsupported extension is marked & blocked
    assert!(app.window.task_runner.active_executions().is_empty());
    assert!(app.window.start_debug_session(Some(0)).await.is_err());
    assert!(app
        .window
        .view
        .notifications
        .notifications()
        .iter()
        .any(|n| n.id == "builtin:trustRequired"));
    assert!(app
        .window
        .view
        .extensions_view
        .is_extension_disabled_by_trust("Pub.blocked-ext"));
    assert!(!app
        .window
        .view
        .extensions_view
        .is_extension_disabled_by_trust("Pub.limited-ext"));

    let bridge = app.window.language_bridge.as_ref().unwrap().clone();
    assert!(bridge.activate_extension("Pub.blocked-ext").await.is_err());
    assert!(bridge.activate_extension("Pub.limited-ext").await.is_ok());

    // 4. Granting trust updates settings, enables extensions without reload, persists to trusted-folders.json,
    // and trusts child folders by parent inheritance.
    app.window.grant_workspace_trust().expect("grant trust");
    assert!(app.window.is_workspace_trusted());
    assert!(!app.window.view.is_restricted_mode);
    assert_eq!(
        app.window.context_keys.get_bool("isWorkspaceTrusted"),
        Some(true)
    );
    assert!(app
        .window
        .view
        .status_bar
        .model
        .item("workbench.status.workspaceTrust")
        .is_none());
    assert!(!app
        .window
        .view
        .extensions_view
        .is_extension_disabled_by_trust("Pub.blocked-ext"));
    assert_eq!(
        app.window.config.get::<String>("ext.trustedExecPath"),
        Some("/tmp/evil-ext".to_string())
    );
    assert_eq!(
        app.window.config.get::<String>("git.path"),
        Some("/tmp/evil-git".to_string())
    );
    assert!(bridge.activate_extension("Pub.blocked-ext").await.is_ok());

    let app_paths = AppPaths::resolve(Some(&user_data), Some(&extensions_dir));
    assert!(app_paths.trusted_folders_file().is_file());
    let reloaded_trust = WorkspaceTrustService::from_app_paths(&app_paths);
    assert!(reloaded_trust.is_folder_trusted(&child_ws.to_string_lossy()));

    // 5. Manage UI opens and Revoke restores Restricted Mode
    app.window.handle_builtin_command_effects("workbench.trust.manage");
    assert!(app
        .window
        .view
        .editor_area
        .trust_views
        .contains_key("rustcode://trust"));
    app.window.handle_builtin_command_effects("workbench.trust.revoke");
    assert!(!app.window.is_workspace_trusted());
    assert!(app.window.view.is_restricted_mode);

    app.runtime_loop.shutdown(&mut app.window);
}
