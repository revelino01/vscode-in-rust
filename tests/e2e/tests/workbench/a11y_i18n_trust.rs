//! Accessibility, IME, High Contrast, i18n, Workspace Trust, Security Sandboxes,
//! Secret Storage Encryption, and VS Code Migration E2E tests.

use accesskit::{Action, ActionRequest, Node, NodeId, TreeId};
use rustcode_app::cli::{parse_cli_args, CliAction, CliOptions};
use rustcode_app::migration::{
    discover_installs, flatten_setting_keys, import_from, select_install, HostEnv, ImportOptions,
    ImportTarget,
};
use rustcode_app::runtime::bootstrap_app;
use rustcode_e2e::{headless_window, repo_root, TempWorkspace};
use rustcode_ext_host::manifest::ExtensionLoader;
use rustcode_ext_host::webview::resolve_webview_local_resource;
use rustcode_platform::accessibility::{
    map_role_to_accesskit, AccessKitBridge, AccessibilityAction, AccessibleNode, AccessibleRole,
};
use rustcode_platform::i18n::{
    locale_fallback_chain, read_argv_locale, resolve_locale_with_sources,
};
use rustcode_platform::render::{EventResult, InputEvent, Rect};
use rustcode_platform::theme::ThemeKind;
use rustcode_platform::{
    AppPaths, Localizer, OsKeyringSecretStorageBackend, SecretStorageBackend,
    WorkspaceTrustService,
};
use rustcode_remote::{RemoteClient, RemoteError, RemoteServer, ServerConfig};
use serde_json::json;
use std::collections::{HashMap, HashSet};

fn default_bounds() -> Rect {
    Rect::from_xywh(0.0, 0.0, 1280.0, 800.0)
}

fn collect_a11y_nodes<'a>(node: &'a AccessibleNode, out: &mut Vec<&'a AccessibleNode>) {
    out.push(node);
    for child in &node.children {
        collect_a11y_nodes(child, out);
    }
}

// ============================================================================
// AccessKit, IME, High Contrast & i18n
// ============================================================================

#[test]
fn accesskit_tree_matches_workbench_accessibility_tree() {
    let (_ctx, mut window, _rt) = headless_window();
    let ws = TempWorkspace::with_prefix("e2e_a11y");
    let file = ws.write_file("src/main.rs", "fn main() {\n    println!(\"a11y\");\n}\n");
    window.open_workspace(ws.path());
    assert!(window.open_path(&file, false));

    let tree = window.accessibility_tree(default_bounds());
    let mut nodes = Vec::new();
    collect_a11y_nodes(&tree.root, &mut nodes);
    let ids: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), nodes.len(), "accessibility node ids must be unique");

    let mut bridge = AccessKitBridge::new();
    let update = bridge.build_full_update(&tree);
    let by_id: HashMap<NodeId, &Node> = update.nodes.iter().map(|(id, n)| (*id, n)).collect();
    assert_eq!(
        update.tree.as_ref().map(|t| t.root),
        bridge.node_id_for(&tree.root.id)
    );

    for node in &nodes {
        let ak_id = bridge
            .node_id_for(&node.id)
            .expect("every node has an accesskit id");
        let ak = by_id.get(&ak_id).expect("every node is in the full update");
        assert_eq!(
            ak.role(),
            map_role_to_accesskit(node.role),
            "role of {}",
            node.id
        );
        if !node.name.is_empty() {
            assert_eq!(ak.label(), Some(node.name.as_str()), "label of {}", node.id);
        }
        let expected_children: Vec<NodeId> = node
            .children
            .iter()
            .map(|c| bridge.node_id_for(&c.id).unwrap())
            .collect();
        // Editors prepend generated text-run children before their semantic children.
        assert!(
            ak.children().ends_with(&expected_children),
            "children of {} diverge",
            node.id
        );
    }

    // The focused editor exposes its text through runs + a text selection.
    let editor = nodes
        .iter()
        .find(|n| n.role == AccessibleRole::TextEditor)
        .expect("editor node");
    assert!(editor.value.as_deref().unwrap_or_default().contains("println!"));
    let editor_ak = by_id[&bridge.node_id_for(&editor.id).unwrap()];
    assert!(editor_ak.text_selection().is_some());
    assert!(editor_ak.children().len() > editor.children.len());

    // Unchanged tree -> no update; a focus change -> small incremental update.
    assert!(bridge
        .build_update(&window.accessibility_tree(default_bounds()))
        .is_none());
    let search_id = "activityBar.workbench.view.search";
    let target = bridge
        .node_id_for(search_id)
        .expect("activity bar search item");
    let request = ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: target,
        data: None,
    };
    let action = bridge.map_action_request(&request).expect("mapped action");
    assert_eq!(
        action,
        AccessibilityAction::Click {
            target_id: search_id.to_string()
        }
    );
    assert!(window.dispatch_accessibility_action(action));
    let delta = bridge
        .build_update(&window.accessibility_tree(default_bounds()))
        .expect("incremental update after activating Search");
    assert!(
        delta.tree.is_none(),
        "incremental updates must not resend tree info"
    );
    assert!(delta.nodes.len() < update.nodes.len());
}

#[test]
fn ime_composition_commits_once_as_single_undo_step() {
    let (_ctx, mut window, _rt) = headless_window();
    let ws = TempWorkspace::with_prefix("e2e_ime");
    let file = ws.write_file("notes.txt", "ab");
    assert!(window.open_path(&file, false));
    let b = default_bounds();
    window.dispatch_event(&InputEvent::ImeEnabled, b);
    assert!(window.view.is_editable_focused());
    window.dispatch_event(
        &InputEvent::ImePreedit {
            text: "日本".to_string(),
            cursor: Some((0, "日本".len())),
        },
        b,
    );
    let editor = window.view.editor_area.active_editor().unwrap();
    assert_eq!(editor.text(), "ab", "preedit must not touch the buffer");
    assert!(editor.ime_composition.is_some());
    assert_eq!(
        window.dispatch_event(&InputEvent::ImeCommit("日本語".to_string()), b),
        EventResult::Consumed
    );
    let editor = window.view.editor_area.active_editor_mut().unwrap();
    assert!(editor.text().starts_with("日本語") || editor.text().ends_with("日本語"));
    assert_eq!(editor.text().matches("日本語").count(), 1);
    assert!(editor.undo());
    assert_eq!(editor.text(), "ab");
    window.dispatch_event(&InputEvent::ImeDisabled, b);
}

#[test]
fn high_contrast_themes_toggle_and_expose_contrast_borders() {
    let (ctx, mut window, _rt) = headless_window();
    let before = window.theme.current().kind;
    ctx.commands
        .execute("workbench.action.toggleHighContrast", None)
        .unwrap();
    window.drain_pending_command_effects();
    let hc = window.theme.current().clone();
    assert!(
        hc.kind.is_high_contrast(),
        "expected HC theme, got {:?}",
        hc.kind
    );
    assert!(hc.colors.contains_key("contrastBorder"));
    assert!(hc.colors.contains_key("contrastActiveBorder"));
    ctx.commands
        .execute("workbench.action.toggleHighContrast", None)
        .unwrap();
    window.drain_pending_command_effects();
    assert_eq!(window.theme.current().kind, before);
    assert!(matches!(before, ThemeKind::Dark | ThemeKind::Light));
}

#[test]
fn german_language_pack_localizes_core_ui_and_extension_nls() {
    let pack_dir = repo_root()
        .join("resources")
        .join("language-packs")
        .join("de");
    let mut loader = ExtensionLoader::new();
    let ext = loader
        .load_from_dir(&pack_dir)
        .expect("load de language pack");
    let packs = ext.localization_packs();
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].language_id, "de");

    let localizer = Localizer::new("de");
    localizer.register_language_pack(packs[0].clone());
    localizer
        .load_bundle_file("de", packs[0].vscode_translation_path.as_ref().unwrap())
        .unwrap();
    assert_eq!(localizer.t("activityBar.search", "Search"), "Suchen");
    assert_eq!(
        localizer.localize(
            "statusBar.problemsSummary",
            "{0} errors, {1} warnings",
            &["2", "1"]
        ),
        "2 Fehler, 1 Warnungen"
    );
    // Unknown keys fall back to the English default.
    assert_eq!(localizer.t("does.not.exist", "Fallback"), "Fallback");

    // Extension manifest `%key%` placeholders resolve from package.nls.<locale>.json.
    let ws = TempWorkspace::with_prefix("e2e_nls");
    ws.write_file(
        "package.json",
        r#"{"name":"nls-ext","publisher":"e2e","version":"1.0.0","engines":{"vscode":"^1.80.0"},
            "displayName":"%ext.displayName%",
            "contributes":{"commands":[{"command":"nls.hello","title":"%cmd.hello%"}]}}"#,
    );
    ws.write_file(
        "package.nls.json",
        r#"{"ext.displayName":"Hello Extension","cmd.hello":"Say Hello"}"#,
    );
    ws.write_file(
        "package.nls.de.json",
        r#"{"cmd.hello":{"message":"Hallo sagen","comment":["imperative"]}}"#,
    );
    let mut loader = ExtensionLoader::new();
    let ext = loader
        .load_from_dir_for_locale(ws.path(), "de")
        .expect("load localized extension");
    assert_eq!(
        ext.manifest.display_name.as_deref(),
        Some("Hello Extension")
    );
    let title = &ext
        .manifest
        .contributes
        .as_ref()
        .unwrap()
        .commands
        .as_ref()
        .unwrap()[0]
        .title;
    assert_eq!(title, "Hallo sagen");
}

#[test]
fn locale_resolution_precedence_and_corrupt_argv_json() {
    let ws = TempWorkspace::with_prefix("e2e_locale");
    let argv = ws.write_file("argv.json", "{ // comment\n \"locale\": \"de\" }");
    assert_eq!(read_argv_locale(&argv).as_deref(), Some("de"));
    let corrupt = ws.write_file("bad.json", "{ not json");
    assert_eq!(read_argv_locale(&corrupt), None);
    assert_eq!(
        resolve_locale_with_sources(Some("fr"), Some(&argv), Some("ja")),
        "fr"
    );
    assert_eq!(
        resolve_locale_with_sources(None, Some(&argv), Some("ja")),
        "de"
    );
    assert_eq!(
        resolve_locale_with_sources(None, Some(&corrupt), Some("ja")),
        "ja"
    );
    assert_eq!(resolve_locale_with_sources(None, None, None), "en");
    assert_eq!(locale_fallback_chain("zh-TW"), vec!["zh-tw", "zh", "en"]);
}

// ============================================================================
// Workspace Trust & Restricted Mode
// ============================================================================

#[tokio::test]
async fn workspace_trust_restricted_mode_settings_tasks_debug_extensions_and_persistence() {
    let tmp = TempWorkspace::with_prefix("e2e_trust");
    let user_data = tmp.mkdir_all("user-data");
    let extensions_dir = tmp.mkdir_all("extensions");
    let ws = tmp.mkdir_all("workspace");
    let child_ws = tmp.mkdir_all("workspace/subproject");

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

    // 1. Starts in Restricted Mode; non-interactive bootstrap suppresses the startup modal,
    //    while interactive desktop startup triggers `maybe_show_startup_trust_prompt()`.
    assert!(!app.window.is_workspace_trusted());
    assert!(app.window.view.is_restricted_mode);
    assert_eq!(
        app.window.context_keys.get_bool("isWorkspaceTrusted"),
        Some(false)
    );
    assert!(!app.window.view.notifications.has_modal());
    assert!(app.window.maybe_show_startup_trust_prompt());
    assert!(app.window.view.notifications.has_modal());
    assert!(app
        .window
        .view
        .status_bar
        .model
        .item("workbench.status.workspaceTrust")
        .is_some_and(|item| item.text.contains("Restricted Mode")));

    // 2. Restricted settings are ignored while built-in defaults and unrestricted keys stay active
    assert_eq!(
        app.window
            .config
            .get::<String>("terminal.integrated.shell.linux")
            .as_deref(),
        Some("/bin/bash")
    );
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

    // 3. Auto-run folderOpen task did NOT run, debug session is blocked, unsupported ext is blocked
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

    // 4. Granting trust updates settings, enables extensions, persists to trusted-folders.json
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
    app.window
        .handle_builtin_command_effects("workbench.trust.manage");
    assert!(app
        .window
        .view
        .editor_area
        .trust_views
        .contains_key("rustcode://trust"));
    app.window
        .handle_builtin_command_effects("workbench.trust.revoke");
    assert!(!app.window.is_workspace_trusted());
    assert!(app.window.view.is_restricted_mode);

    app.runtime_loop.shutdown(&mut app.window);
}

// ============================================================================
// Webview localResourceRoots, Remote fs.* Sandbox & Keyring Secret Storage
// ============================================================================

#[test]
fn webview_local_resource_roots_enforced() {
    let tmp = TempWorkspace::with_prefix("e2e_wv_sec");
    let root = tmp.mkdir_all("media");
    let asset = tmp.write_file("media/script.js", "console.log('ok');");
    tmp.write_file("outside/secret.txt", "top-secret");

    // Empty localResourceRoots denies all files
    assert!(resolve_webview_local_resource(&asset.to_string_lossy(), &[]).is_err());

    // Valid inside root succeeds
    let resolved = resolve_webview_local_resource(
        &asset.to_string_lossy(),
        std::slice::from_ref(&root),
    )
    .expect("file inside root resolves");
    assert!(
        rustcode_platform::fs::paths_equivalent(&resolved, &asset.canonicalize().unwrap()),
        "resolved path {} should match canonical asset {}",
        resolved.display(),
        asset.display()
    );

    // Traversal and ADS attempts rejected
    let traversal = format!("{}/../outside/secret.txt", root.display());
    assert!(resolve_webview_local_resource(&traversal, std::slice::from_ref(&root)).is_err());
    assert!(resolve_webview_local_resource(
        "file:///media/%2e%2e/outside/secret.txt",
        std::slice::from_ref(&root),
    )
    .is_err());
    assert!(resolve_webview_local_resource("file:///media/script.js:ads", &[root]).is_err());
}

#[tokio::test]
async fn remote_server_fs_roots_sandbox_blocks_outside_and_symlink_escape() {
    let tmp = TempWorkspace::with_prefix("e2e_remote_sec");
    let allowed = tmp.mkdir_all("allowed");
    let _outside = tmp.mkdir_all("outside");
    let inside_file = tmp.write_file("allowed/hello.txt", "remote-ok");
    let outside_file = tmp.write_file("outside/secret.txt", "do-not-read");

    let cfg = ServerConfig {
        fs_roots: vec![allowed.clone()],
        ..Default::default()
    };
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let session = RemoteServer::new(cfg).serve(sr, sw);
    tokio::spawn(session.wait());
    let (cr, cw) = tokio::io::split(client_io);
    let client = RemoteClient::connect_io(cr, cw, None)
        .await
        .expect("connect remote loopback");
    let fs = client.fs();

    let bytes = fs
        .read_file(&inside_file.to_string_lossy())
        .await
        .expect("read inside fs_root succeeds");
    assert_eq!(bytes, b"remote-ok");

    let err = fs
        .read_file(&outside_file.to_string_lossy())
        .await
        .expect_err("read outside fs_root rejected");
    assert_eq!(err.code, RemoteError::NO_PERMISSIONS);

    let write_err = fs
        .write_file(
            &allowed.join("../outside/pwned.txt").to_string_lossy(),
            b"bad",
            true,
            true,
        )
        .await
        .expect_err("write traversal rejected");
    assert_eq!(write_err.code, RemoteError::NO_PERMISSIONS);
    assert!(!tmp.path().join("outside/pwned.txt").exists());

    #[cfg(unix)]
    {
        let link_path = allowed.join("escape_link.txt");
        std::os::unix::fs::symlink(&outside_file, &link_path).unwrap();
        let sym_err = fs
            .read_file(&link_path.to_string_lossy())
            .await
            .expect_err("symlink escaping fs_root rejected");
        assert_eq!(sym_err.code, RemoteError::NO_PERMISSIONS);
        assert!(outside_file.exists());
    }
}

#[test]
fn secret_storage_encrypts_envelope_and_migrates_legacy_plaintext() {
    let tmp = TempWorkspace::with_prefix("e2e_secrets");
    let secrets_dir = tmp.mkdir_all("secrets");
    let backend = OsKeyringSecretStorageBackend::file_backed_only("rustcode-test", &secrets_dir);

    #[cfg(windows)]
    {
        backend
            .set_secret("ext.auth", "token-top-secret-999")
            .expect("store DPAPI-encrypted secret");
        let hashed_auth = backend.secret_file_path("ext.auth");
        assert!(hashed_auth.is_file(), "expected SHA-256 hashed .sec filename");
        let raw_on_disk = std::fs::read_to_string(&hashed_auth).unwrap();
        assert!(!raw_on_disk.contains("token-top-secret-999"));
        assert!(raw_on_disk.starts_with("RCSEC1:"));
        assert_eq!(
            backend.get_secret("ext.auth").unwrap().as_deref(),
            Some("token-top-secret-999")
        );

        // Transparent legacy migration on read (hex-encoded account filename -> SHA-256 .sec)
        let legacy_name: String = "legacy-key"
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            + ".sec";
        let legacy_file = secrets_dir.join(legacy_name);
        std::fs::write(&legacy_file, "legacy-plain-secret").unwrap();
        assert_eq!(
            backend.get_secret("legacy-key").unwrap().as_deref(),
            Some("legacy-plain-secret")
        );
        assert!(
            !legacy_file.exists(),
            "old hex-encoded legacy .sec filename should be removed after migration"
        );
        let migrated_file = backend.secret_file_path("legacy-key");
        let migrated_raw = std::fs::read_to_string(&migrated_file).unwrap();
        assert!(!migrated_raw.contains("legacy-plain-secret"));
        assert!(migrated_raw.starts_with("RCSEC1:"));
    }

    #[cfg(not(windows))]
    {
        // Weak `RCSEC0:` XOR file fallback was removed on Unix: `file_backed_only` must fail closed.
        let err = backend
            .set_secret("ext.auth", "token-top-secret-999")
            .expect_err("file_backed_only must reject secret storage without native keyring");
        assert!(!err.is_empty());
        let hashed_auth = backend.secret_file_path("ext.auth");
        assert!(!hashed_auth.exists());

        // Existing legacy `RCSEC0:` envelopes must also be rejected rather than silently decoded.
        std::fs::write(&hashed_auth, "RCSEC0:deadbeef").unwrap();
        assert!(backend.get_secret("ext.auth").is_err());
    }
}

// ============================================================================
// VS Code Settings / Keybindings / Snippets Migration
// ============================================================================

#[test]
fn import_from_fake_vscode_home_then_bootstrap_uses_imported_settings() {
    let tmp = TempWorkspace::with_prefix("e2e_migration");
    let home = tmp.mkdir_all("home");
    tmp.write_file(
        "home/.config/Code/User/settings.json",
        r#"{
            // VS Code writes JSONC
            "editor.fontSize": 19,
            "editor.tabSize": 2,
            "workbench.colorTheme": "Default Light+",
            "gitlens.codeLens.enabled": false,
        }"#,
    );
    tmp.write_file(
        "home/.config/Code/User/keybindings.json",
        r#"[ { "key": "ctrl+alt+n", "command": "workbench.action.files.newUntitledFile" } ]"#,
    );
    tmp.write_file(
        "home/.config/Code/User/snippets/rust.json",
        r##"{ "Test fn": { "prefix": "tfn", "body": ["#[test]", "fn $1() {", "    $0", "}"] } }"##,
    );
    tmp.write_file(
        "home/.vscode/extensions/extensions.json",
        r#"[ { "identifier": { "id": "tamasfe.even-better-toml" }, "version": "0.19.2" } ]"#,
    );
    let env = HostEnv {
        os: "linux".to_string(),
        home: Some(home.clone()),
        xdg_config_home: Some(home.join(".config")),
        ..HostEnv::default()
    };
    let installs = discover_installs(&env);
    assert_eq!(installs.len(), 1);
    let install = select_install(&installs, Some("code")).expect("stable VS Code found");

    let user_data = tmp.mkdir_all("rustcode-data");
    let extensions_dir = tmp.mkdir_all("rustcode-extensions");
    let app_paths = AppPaths::resolve(Some(&user_data), Some(&extensions_dir));
    let target = ImportTarget::from_app_paths(&app_paths);
    let known = flatten_setting_keys(
        &rustcode_platform::configuration::ConfigurationService::new().get_all(),
    );

    let report = import_from(&install, &target, ImportOptions::default(), &known);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.settings_imported, 4);
    assert!(report
        .unknown_settings
        .contains(&"gitlens.codeLens.enabled".to_string()));
    assert!(!report
        .unknown_settings
        .contains(&"editor.fontSize".to_string()));
    assert_eq!(report.keybindings_added, 1);
    assert_eq!(report.snippet_files, vec!["rust.json".to_string()]);
    assert_eq!(report.extensions.len(), 1);
    assert_eq!(report.extensions[0].id, "tamasfe.even-better-toml");

    // A RustCode start with that user data directory picks the imported settings up.
    let opts = CliOptions {
        user_data_dir: Some(user_data.clone()),
        extensions_dir: Some(extensions_dir.clone()),
        disable_extensions: true,
        ..CliOptions::default()
    };
    let mut app = bootstrap_app(&opts, false).expect("bootstrap with imported settings");
    assert_eq!(app.window.config.get::<u32>("editor.fontSize"), Some(19));
    assert_eq!(app.window.config.get::<u32>("editor.tabSize"), Some(2));
    assert_eq!(
        app.context.snippets.matching_prefix("rust", "tfn").len(),
        1,
        "imported user snippet is loaded"
    );
    app.runtime_loop.shutdown(&mut app.window);
}

#[test]
fn import_cli_flags_parse() {
    let CliAction::Run(opts) =
        parse_cli_args(["--import-vscode", "--from", "insiders", "--dry-run"]).unwrap()
    else {
        panic!("expected a run action");
    };
    assert!(opts.import_vscode);
    assert!(opts.dry_run);
    assert_eq!(opts.import_from.as_deref(), Some("insiders"));
}

#[test]
fn accessible_view_extended_actions_signals_and_language_packs_wiring() {
    use rustcode_platform::accessibility::{
        AccessibilitySignal, ExtendedAccessibilityAction,
    };
    use rustcode_platform::render::Rect;

    let tmp = TempWorkspace::with_prefix("e2e_a11y_i18n_wiring");
    let ext_dir = tmp.mkdir_all("extensions");
    let user_data = tmp.mkdir_all("user-data");
    let sample = tmp.write_file("main.rs", "fn main() {}\n");

    // Seed a synthetic language pack in extensions_dir so discovery activates it.
    let pack_root = ext_dir.join("ms-ceintl.vscode-language-pack-de-1.0.0");
    std::fs::create_dir_all(pack_root.join("translations")).unwrap();
    std::fs::write(
        pack_root.join("package.json"),
        r#"{
            "name": "vscode-language-pack-de",
            "publisher": "ms-ceintl",
            "version": "1.0.0",
            "contributes": {
                "localizations": [{
                    "languageId": "de",
                    "languageName": "German",
                    "localizedLanguageName": "Deutsch",
                    "translations": [{
                        "id": "vscode",
                        "path": "./translations/main.i18n.json"
                    }]
                }]
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        pack_root.join("translations/main.i18n.json"),
        r#"{
            "contents": {
                "vs/workbench/contrib/accessibility/browser/accessibleView": {
                    "accessibleView": "Barrierefreie Ansicht"
                }
            }
        }"#,
    )
    .unwrap();

    let opts = CliOptions {
        user_data_dir: Some(user_data),
        extensions_dir: Some(ext_dir.clone()),
        locale: Some("de".to_string()),
        disable_extensions: true,
        paths: vec![sample],
        ..CliOptions::default()
    };
    let mut app = bootstrap_app(&opts, false).expect("bootstrap with de language pack");
    assert_eq!(app.window.localizer.locale(), "de");
    assert_eq!(
        app.window.localizer.chrome("accessibility.accessibleViewTitle"),
        "Barrierefreie Ansicht"
    );

    // Open Accessible View via Alt+F2 command and verify node appears in AccessibilityTree.
    app.window
        .handle_builtin_command_effects("editor.action.accessibleView");
    assert!(app.window.accessible_view.is_open());
    let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 760.0);
    let tree = app.window.accessibility_tree(bounds);
    assert!(
        tree.root
            .children
            .iter()
            .any(|n| n.name.contains("Barrierefreie Ansicht")),
        "expected accessible view node in accessibility tree"
    );

    // Dispatch ExtendedAccessibilityAction variants.
    assert!(app.window.dispatch_extended_accessibility_action(
        ExtendedAccessibilityAction::ScrollDown {
            target_id: "workbench.editor".to_string(),
        }
    ));
    assert!(app.window.dispatch_extended_accessibility_action(
        ExtendedAccessibilityAction::ReplaceSelectedText {
            target_id: "workbench.editor".to_string(),
            text: "// note".to_string(),
        }
    ));
    assert!(app.window.dispatch_extended_accessibility_action(
        ExtendedAccessibilityAction::CustomAction {
            target_id: "workbench.accessibleView".to_string(),
            action_id: 99,
        }
    ));
    assert!(!app.window.accessible_view.is_open());

    // Screen-reader mode & accessibility signal controller.
    let _ = app.window.set_accesskit_active(true);
    assert!(app.window.screen_reader_mode.is_active());
    let emitted = app.window.emit_accessibility_signal(
        AccessibilitySignal::LineHasError,
        true,
        Some("Syntax error on line 1"),
    );
    assert!(emitted);

    // Verify macOS osascript builders emit `--` option terminators.
    let install_cmd = rustcode_platform::os_ux::build_osascript_install_command(
        std::path::Path::new("/Applications/RustCode.app/Contents/Resources/app/bin/rustcode"),
        std::path::Path::new("/usr/local/bin/rustcode"),
    )
    .unwrap();
    assert!(install_cmd.contains("mkdir -p -- "));
    assert!(install_cmd.contains("ln -sfn -- "));
    let uninstall_cmd = rustcode_platform::os_ux::build_osascript_uninstall_command(
        std::path::Path::new("/usr/local/bin/rustcode"),
    )
    .unwrap();
    assert!(uninstall_cmd.contains("rm -f -- "));

    app.runtime_loop.shutdown(&mut app.window);
}

#[test]
fn extended_cli_diff_merge_folders_protocol_uri_and_split_layout_roundtrip() {
    use rustcode_app::runtime::{restore_workbench_state, save_workbench_state};
    use rustcode_workbench::editor_area::SplitDirection;

    let tmp = TempWorkspace::with_prefix("e2e_cli_layout");
    let user_data = tmp.mkdir_all("user-data");
    let ws_a = tmp.mkdir_all("ws_a");
    let ws_b = tmp.mkdir_all("ws_b");
    let left = tmp.write_file("left.txt", "alpha\n");
    let right = tmp.write_file("right.txt", "beta\n");
    let base = tmp.write_file("base.txt", "origin\n");
    let result = tmp.path().join("merged.txt");
    let f1 = tmp.write_file("ws_a/one.rs", "fn one() {}\n");
    let f2 = tmp.write_file("ws_a/two.rs", "fn two() {}\n");

    let CliAction::Run(mut opts) = parse_cli_args([
        "--headless",
        "--disable-extensions",
        "--diff",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        "--merge",
        left.to_str().unwrap(),
        right.to_str().unwrap(),
        base.to_str().unwrap(),
        result.to_str().unwrap(),
        "--add",
        ws_b.to_str().unwrap(),
        "--open-url",
        "rustcode://settings/editor.fontSize",
        ws_a.to_str().unwrap(),
    ])
    .expect("parse extended cli args") else {
        panic!("expected CliAction::Run");
    };
    opts.user_data_dir = Some(user_data.clone());
    opts.extensions_dir = Some(tmp.mkdir_all("extensions"));

    let mut app = bootstrap_app(&opts, false).expect("bootstrap extended cli");
    assert_eq!(app.window.view.workspace.folders().len(), 2);
    assert!(!app.window.view.editor_area.diff_editors.is_empty());
    assert!(!app.window.view.editor_area.merge_editors.is_empty());
    assert_eq!(
        app.window
            .view
            .editor_area
            .settings_views
            .get("rustcode://settings")
            .map(|sv| sv.state.search_query.as_str()),
        Some("editor.fontSize")
    );

    // Split editor groups and persist/restore via `save_workbench_layout` / `load_workbench_layout_recovering`.
    // Include an `untitled://` tab preceding regular file tabs to verify `active_tab_index`
    // and `preview_tab_index` are remapped to the filtered `tabs` slice without off-by-one shift.
    let f3 = tmp.write_file("ws_a/preview.rs", "fn preview() {}\n");
    app.window
        .open_file("untitled://scratch.txt", "scratch.txt", "temp", false);
    app.window.open_path(&f1, false);
    app.window.open_path(&f3, true);
    let captured = rustcode_app::runtime::capture_workbench_layout(&app.window);
    if let rustcode_platform::storage::PersistedSplitNode::Leaf { ref group } =
        captured.editor_layout
    {
        assert!(
            group
                .tabs
                .iter()
                .all(|t| !t.uri.starts_with("untitled://") && !t.uri.starts_with("settings://")),
            "untitled/settings tabs must be filtered from persisted layout"
        );
        let expected_preview = group
            .tabs
            .iter()
            .position(|t| t.preview)
            .expect("preview tab present in filtered list");
        assert_eq!(group.preview_tab_index, Some(expected_preview));
        assert_eq!(group.active_tab_index, Some(expected_preview));
        assert!(group.active_tab_index.unwrap() < group.tabs.len());
    } else {
        panic!("expected single Leaf before split");
    }
    app.window
        .view
        .editor_area
        .model
        .split_active_group(SplitDirection::Horizontal);
    app.window.open_path(&f2, false);
    assert_eq!(app.window.view.editor_area.model.groups.len(), 2);
    save_workbench_state(&app.window).expect("save workspace state and layout");
    let storage = std::sync::Arc::clone(&app.window.storage_backend);
    app.runtime_loop.shutdown(&mut app.window);

    let mut restored_win =
        rustcode_workbench::WorkbenchWindow::default().with_storage_backend(storage);
    assert!(restore_workbench_state(&mut restored_win, Some(&ws_a)).unwrap());
    assert_eq!(restored_win.view.editor_area.model.groups.len(), 2);
}

#[test]
fn untrusted_external_file_new_window_opens_restricted_without_loop() {
    use rustcode_app::multi_window::OpenRequest;
    use rustcode_app::runtime::apply_open_request;
    use rustcode_platform::configuration::ConfigurationTarget;
    use rustcode_platform::trust::WorkspaceTrustService;

    let tmp = TempWorkspace::with_prefix("e2e_untrusted_new_win");
    let trusted_ws = tmp.mkdir_all("trusted_ws");
    let outside_dir = tmp.mkdir_all("outside");
    let outside_file = outside_dir.join("external.rs");
    std::fs::write(&outside_file, "fn external() {}\n").unwrap();

    let trust_primary = WorkspaceTrustService::in_memory();
    trust_primary
        .trust_folder(&trusted_ws.to_string_lossy())
        .unwrap();

    let mut primary =
        rustcode_workbench::WorkbenchWindow::default().with_trust_service(trust_primary.clone());
    primary
        .config
        .update(
            "security.workspace.trust.untrustedFiles",
            serde_json::json!("newWindow"),
            ConfigurationTarget::User,
        )
        .unwrap();
    primary
        .config
        .update(
            "security.workspace.trust.emptyWindow",
            serde_json::json!(true),
            ConfigurationTarget::User,
        )
        .unwrap();
    primary.open_workspace(&trusted_ws);
    assert!(primary.is_workspace_trusted());

    // Opening an external untrusted file queues a restricted secondary window instead of opening here.
    assert!(!primary.open_path(&outside_file, false));
    assert_eq!(primary.pending_restricted_file_opens, vec![outside_file.clone()]);

    // Spawned empty secondary window forces Restricted Mode despite `emptyWindow == true`,
    // opens the file directly, and does NOT re-queue `pending_restricted_file_opens`.
    let mut secondary = rustcode_workbench::WorkbenchWindow::default()
        .with_trust_service(trust_primary.for_new_window());
    secondary
        .config
        .update(
            "security.workspace.trust.untrustedFiles",
            serde_json::json!("newWindow"),
            ConfigurationTarget::User,
        )
        .unwrap();
    secondary
        .config
        .update(
            "security.workspace.trust.emptyWindow",
            serde_json::json!(true),
            ConfigurationTarget::User,
        )
        .unwrap();
    secondary.set_force_restricted_empty_window(true);
    assert!(!secondary.is_workspace_trusted());

    let req = OpenRequest {
        paths: vec![outside_file.clone()],
        goto: Vec::new(),
        new_window: true,
        reuse_window: false,
    };
    apply_open_request(&mut secondary, &req);
    assert!(!secondary.is_workspace_trusted());
    assert!(
        secondary.pending_restricted_file_opens.is_empty(),
        "restricted secondary window must not re-queue the file in an infinite loop"
    );
    let outside_uri = rustcode_platform::path_to_file_uri(&outside_file);
    assert!(
        secondary.view.editor_area.any_editor_for_uri(&outside_uri).is_some(),
        "restricted secondary window must open the external file"
    );

    // Explicitly granting trust clears the empty-window restriction override.
    secondary.grant_workspace_trust().unwrap();
    assert!(!secondary.force_restricted_empty_window);
    assert!(secondary.is_workspace_trusted());
}
