//! Comprehensive Phase 2 (`M2.1`–`M2.4`) unit and live `NodeExtHostProcess` stdio
//! integration tests for `rustcode-ext-host`.

use parking_lot::RwLock;
use rustcode_ext_host::comments::ExtHostCommentsManager;
use rustcode_ext_host::debug::ExtHostDebugManager;
use rustcode_ext_host::env::ExtHostEnvVarManager;
use rustcode_ext_host::manifest::{ActivationEvent, ExtensionLoader, ExtensionSnapshot};
use rustcode_ext_host::notebook::ExtHostNotebookManager;
use rustcode_ext_host::provider::{
    DocumentFilter, ExtStatusBarManager, LanguageFeatureBridge, ProviderRegistration,
    ProviderRegistry, ProviderType,
};
use rustcode_ext_host::rpc::{
    NodeExtHostConfig, NodeExtHostProcess, RpcBridge, RpcMessage, RpcWireFormat,
};
use rustcode_ext_host::runtime_health::{
    ExtHostSupervisor, ExtHostWatchdog, WatchdogHealth, WatchdogRecoveryOutcome,
};
use rustcode_ext_host::scm::ExtHostScmManager;
use rustcode_ext_host::storage::{ExtHostStorageManager, JsonFileStorageBackend};
use rustcode_ext_host::terminal::ExtHostTerminalManager;
use rustcode_ext_host::testing::ExtHostTestManager;
use rustcode_ext_host::watcher::{ExtFileWatcherEntry, ExtHostFileWatcherManager};
use rustcode_ext_host::webview::ExtHostWebviewManager;
use rustcode_ext_host::window::{
    ExtColorTheme, ExtDialogKind, ExtHostWindowManager, ExtTabGroupState, ExtTabState,
    ExtWindowFocusState,
};
use rustcode_protocols::lsp::{FormattingOptions, LspPosition, LspRange};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "rustcode_p2_{}_{}_{}",
        prefix,
        std::process::id(),
        seq
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// =============================================================================
// 1. M2.4 Complete Manifest Contribution Points & ExtensionContributionRegistry
// =============================================================================

#[test]
fn test_m24_full_manifest_contributions_and_registry() {
    let tmp = TempDirGuard(unique_temp_dir("m24_manifest"));
    let ext_dir = tmp.0.join("full-ext");
    std::fs::create_dir_all(ext_dir.join("l10n")).unwrap();
    std::fs::write(
        ext_dir.join("l10n/bundle.l10n.json"),
        r#"{ "hello": "Hello" }"#,
    )
    .unwrap();
    std::fs::write(
        ext_dir.join("l10n/bundle.l10n.fr.json"),
        r#"{ "hello": "Bonjour" }"#,
    )
    .unwrap();

    let package_json = r##"{
        "name": "full-contrib-ext",
        "publisher": "rustcode",
        "version": "2.1.0",
        "main": "./out/ext.js",
        "type": "commonjs",
        "extensionKind": ["workspace", "ui"],
        "l10n": "./l10n",
        "engines": { "vscode": "^1.85.0" },
        "badges": [
            { "url": "https://img.shields.io/badge/ci-ok-green", "href": "https://example.com", "description": "CI" }
        ],
        "contributes": {
            "commands": [
                {
                    "command": "full.run",
                    "title": "Run Full",
                    "shortTitle": "Run",
                    "category": "Full",
                    "enablement": "editorTextFocus",
                    "icon": "$(play)"
                }
            ],
            "languages": [
                {
                    "id": "mylang",
                    "extensions": [".myl"],
                    "aliases": ["MyLang"],
                    "filenames": ["Myfile"],
                    "filenamePatterns": ["*.myl.cfg"],
                    "firstLine": "^#!.*\\bmylang\\b",
                    "mimetypes": ["text/x-mylang"]
                }
            ],
            "keybindings": [
                {
                    "command": "full.run",
                    "key": "ctrl+alt+r",
                    "mac": "cmd+alt+r",
                    "win": "ctrl+shift+r",
                    "linux": "ctrl+alt+r",
                    "when": "editorTextFocus",
                    "args": { "force": true }
                }
            ],
            "customEditors": [
                {
                    "viewType": "full.hexEditor",
                    "displayName": "Hex Editor",
                    "selector": [
                        { "filenamePattern": "*.hex", "scheme": "git" }
                    ],
                    "priority": "option"
                }
            ],
            "configuration": {
                "title": "Full Settings",
                "properties": {
                    "full.tabSize": { "type": "number", "default": 2 }
                }
            },
            "configurationDefaults": {
                "[mylang]": { "editor.tabSize": 2 }
            },
            "colors": [
                {
                    "id": "full.highlight",
                    "description": "Custom highlight",
                    "defaults": { "dark": "#ff00aa", "light": "#aa00ff", "highContrast": "#ffffff" }
                }
            ],
            "breakpoints": [
                { "language": "mylang", "when": "debuggersAvailable" }
            ],
            "notebooks": [
                {
                    "type": "my-nb",
                    "displayName": "My Notebook",
                    "selector": [{ "filenamePattern": "*.mynb", "excludeFileNamePattern": "*.bak.mynb" }],
                    "priority": "default"
                }
            ],
            "notebookRenderer": [
                {
                    "id": "my-nb-renderer",
                    "displayName": "My Renderer",
                    "mimeTypes": ["x-application/my-chart"],
                    "entrypoint": "./out/renderer.js",
                    "requiresMessaging": "optional"
                }
            ],
            "notebookPreload": [
                { "type": "my-nb", "entrypoint": "./out/preload.js" }
            ],
            "semanticTokenTypes": [
                { "id": "macroCall", "superType": "macro", "description": "Macro invocation" }
            ],
            "semanticTokenModifiers": [
                { "id": "unsafe", "description": "Unsafe context" }
            ],
            "semanticTokenScopes": [
                { "language": "mylang", "scopes": { "macroCall": ["entity.name.function.macro.mylang"] } }
            ],
            "typescriptServerPlugins": [
                { "name": "ts-mylang-plugin", "enableForWorkspaceTypeScriptVersions": true, "languages": ["typescript"] }
            ],
            "markdown.markdownItPlugins": true,
            "markdown.previewStyles": ["./styles/md.css"],
            "markdown.previewScripts": ["./scripts/md.js"],
            "terminal": {
                "profiles": [
                    { "id": "full.myShell", "title": "My Shell", "icon": "$(terminal)" }
                ]
            },
            "walkthroughs": [
                {
                    "id": "full.gettingStarted",
                    "title": "Get Started",
                    "steps": [
                        { "id": "step1", "title": "Install SDK", "completionEvents": ["onCommand:full.run"] }
                    ]
                }
            ],
            "resourceLabelFormatters": [
                {
                    "scheme": "myfs",
                    "formatting": { "label": "${path}", "separator": "/", "tildify": true }
                }
            ],
            "html.customData": ["./data/html.json"],
            "css.customData": ["./data/css.json"],
            "problemPatterns": [
                { "name": "mylang-err", "regexp": "^(.*):(\\d+):(\\d+): (.*)$", "file": 1, "line": 2, "column": 3, "message": 4 }
            ]
        }
    }"##;
    std::fs::write(ext_dir.join("package.json"), package_json).unwrap();

    let mut loader = ExtensionLoader::new();
    let loaded = loader.load_from_dir(&ext_dir).unwrap();
    assert_eq!(loaded.manifest.extension_kind, vec!["workspace", "ui"]);
    assert_eq!(loaded.manifest.primary_extension_kind_code(), 2);
    assert_eq!(loaded.manifest.badges.len(), 1);
    assert_eq!(loaded.manifest.l10n.as_deref(), Some("./l10n"));

    let snap = loader.snapshot_for("rustcode.full-contrib-ext").unwrap();
    assert_eq!(snap.extension_kind, 2);

    let mut reg = loader.contribution_registry();
    assert_eq!(reg.commands().len(), 1);
    let cmd = &reg.commands()[0].contribution;
    assert_eq!(cmd.enablement.as_deref(), Some("editorTextFocus"));
    assert_eq!(cmd.short_title.as_deref(), Some("Run"));
    assert_eq!(cmd.icon, Some(json!("$(play)")));
    assert_eq!(
        reg.extension_for_command("full.run"),
        Some("rustcode.full-contrib-ext")
    );

    // Language matching precedence: filename > filenamePattern > extension > firstLine
    assert_eq!(reg.language_for_file("/proj/Myfile", None), Some("mylang"));
    assert_eq!(
        reg.language_for_file("/proj/app.myl.cfg", None),
        Some("mylang")
    );
    assert_eq!(reg.language_for_file("/proj/demo.myl", None), Some("mylang"));
    assert_eq!(
        reg.language_for_file("/proj/script", Some("#!/usr/bin/env mylang")),
        Some("mylang")
    );

    // Keybinding OS overrides + args
    let kb = &reg.keybindings()[0].contribution;
    assert_eq!(kb.mac.as_deref(), Some("cmd+alt+r"));
    assert_eq!(kb.win.as_deref(), Some("ctrl+shift+r"));
    assert_eq!(kb.linux.as_deref(), Some("ctrl+alt+r"));
    assert_eq!(kb.args, Some(json!({ "force": true })));

    // Custom editor scheme-aware selector
    assert_eq!(reg.custom_editors_for_uri("git://repo/data.hex").len(), 1);
    assert!(reg
        .custom_editors_for_uri("file:///repo/data.hex")
        .is_empty());

    // Config defaults + property defaults
    assert_eq!(reg.configuration_property_defaults().get("full.tabSize"), Some(&json!(2)));
    let merged_defaults = reg.merged_configuration_defaults();
    assert_eq!(merged_defaults["[mylang]"]["editor.tabSize"], json!(2));

    // All new core contribution points
    assert_eq!(reg.colors().len(), 1);
    assert_eq!(reg.colors()[0].contribution.defaults.dark.as_deref(), Some("#ff00aa"));
    assert!(reg.supports_breakpoints_for_language("mylang"));
    assert!(!reg.supports_breakpoints_for_language("rust"));
    assert_eq!(reg.notebooks_for_path("demo.mynb").len(), 1);
    assert!(reg.notebooks_for_path("demo.bak.mynb").is_empty());
    assert_eq!(
        reg.notebook_renderers_for_mime("x-application/my-chart").len(),
        1
    );
    assert_eq!(reg.notebook_preloads().len(), 1);
    assert_eq!(reg.semantic_token_types().len(), 1);
    assert_eq!(reg.semantic_token_modifiers().len(), 1);
    assert_eq!(reg.semantic_token_scopes().len(), 1);
    assert_eq!(reg.typescript_server_plugins().len(), 1);
    assert_eq!(
        reg.markdown_it_plugin_extensions(),
        &["rustcode.full-contrib-ext".to_string()]
    );
    assert_eq!(reg.markdown_preview_styles().len(), 1);
    assert_eq!(reg.markdown_preview_scripts().len(), 1);
    assert_eq!(reg.terminal_profiles().len(), 1);
    assert_eq!(reg.walkthroughs().len(), 1);
    assert_eq!(reg.resource_label_formatters().len(), 1);
    assert_eq!(reg.html_custom_data().len(), 1);
    assert_eq!(reg.css_custom_data().len(), 1);
    assert_eq!(reg.problem_patterns().len(), 1);

    // l10n bundle resolution with locale fallback
    let fr = reg
        .l10n_bundle_path("rustcode.full-contrib-ext", "fr-CA")
        .unwrap();
    assert!(fr.ends_with("bundle.l10n.fr.json"));
    let en = reg
        .l10n_bundle_path("rustcode.full-contrib-ext", "ja")
        .unwrap();
    assert!(en.ends_with("bundle.l10n.json"));

    // Removal cleans up every registry bucket
    reg.remove_extension("rustcode.full-contrib-ext");
    assert!(reg.commands().is_empty());
    assert!(reg.colors().is_empty());
    assert!(reg.notebooks().is_empty());
    assert!(reg.walkthroughs().is_empty());
    assert!(reg.terminal_profiles().is_empty());
}

// =============================================================================
// 2. M2.1 Implicit 1.74+ Activation Events & Full Explicit Activation Events
// =============================================================================

#[test]
fn test_m21_implicit_174_and_explicit_activation_events() {
    let modern_manifest = ExtensionLoader::parse_manifest(
        r#"{
            "name": "modern-ext",
            "publisher": "pub",
            "version": "1.0.0",
            "engines": { "vscode": "^1.74.0" },
            "activationEvents": ["onStartupFinished", "workspaceContains:**/*.rs"],
            "contributes": {
                "commands": [{ "command": "modern.hello", "title": "Hello" }],
                "languages": [{ "id": "rust" }],
                "views": { "explorer": [{ "id": "modern.tree", "name": "Tree" }] },
                "customEditors": [{ "viewType": "modern.ed", "displayName": "Ed", "selector": [] }],
                "debuggers": [{ "type": "lldb", "label": "LLDB" }],
                "taskDefinitions": [{ "type": "cargo" }],
                "authentication": [{ "id": "github", "label": "GitHub" }],
                "localizations": [{ "languageId": "de", "translations": [] }],
                "notebooks": [{ "type": "jupyter-notebook", "displayName": "Jupyter" }],
                "terminal": { "profiles": [{ "id": "modern.zsh", "title": "Zsh" }] }
            }
        }"#,
    )
    .unwrap();

    assert!(modern_manifest.supports_implicit_activation_events());
    for expected in [
        "onStartupFinished",
        "onCommand:modern.hello",
        "onLanguage:rust",
        "onView:modern.tree",
        "onCustomEditor:modern.ed",
        "onDebug",
        "onDebugInitialConfigurations",
        "onDebugResolve:lldb",
        "onDebugDynamicConfigurations",
        "onDebugAdapterProtocolTracker:lldb",
        "onTaskType:cargo",
        "onAuthenticationRequest:github",
        "onLocalization:de",
        "onNotebook:jupyter-notebook",
        "onNotebookSerializer:jupyter-notebook",
        "onTerminalProfile:modern.zsh",
    ] {
        assert!(
            modern_manifest.matches_activation_event(expected),
            "expected modern manifest to match '{}'",
            expected
        );
    }

    // Legacy (< 1.74) with explicit activationEvents respects explicit list
    let legacy_manifest = ExtensionLoader::parse_manifest(
        r#"{
            "name": "legacy-ext",
            "publisher": "pub",
            "version": "1.0.0",
            "engines": { "vscode": "^1.60.0" },
            "activationEvents": ["onUri", "onWebviewPanel:myPanel", "onFileSystem:memfs", "onDebug"],
            "contributes": {
                "commands": [{ "command": "legacy.hidden", "title": "Hidden" }]
            }
        }"#,
    )
    .unwrap();
    assert!(!legacy_manifest.supports_implicit_activation_events());
    assert!(legacy_manifest.matches_activation_event("onUri"));
    assert!(legacy_manifest.matches_activation_event("onWebviewPanel:myPanel"));
    assert!(legacy_manifest.matches_activation_event("onFileSystem:memfs"));
    // `onDebug` parent hierarchy activates for specific debug triggers
    assert!(legacy_manifest.matches_activation_event("onDebugResolve:node"));
    assert!(legacy_manifest.matches_activation_event("onDebugInitialConfigurations"));
    assert!(!legacy_manifest.matches_activation_event("onCommand:legacy.hidden"));

    // workspaceContains:<glob> matching against real filesystem
    let ws_parent = TempDirGuard(unique_temp_dir("ws_contains_parent"));
    let ws_root = ws_parent.0.join("workspace");
    std::fs::create_dir_all(ws_root.join("src")).unwrap();
    std::fs::write(ws_root.join("src/main.rs"), "fn main() {}").unwrap();
    let outside_secret = ws_parent.0.join("outside_secret.txt");
    std::fs::write(&outside_secret, "secret").unwrap();
    assert!(modern_manifest.matches_workspace(std::slice::from_ref(&ws_root)));
    let empty_ws = TempDirGuard(unique_temp_dir("ws_empty"));
    assert!(!modern_manifest.matches_workspace(std::slice::from_ref(&empty_ws.0)));

    // Security regression: workspaceContains:<glob> must reject absolute, drive-prefixed,
    // and parent-traversal (`..`) patterns so manifests cannot probe outside the workspace root.
    let outside_abs = outside_secret.to_string_lossy().replace('\\', "/");
    for unsafe_event in [
        "workspaceContains:../outside_secret.txt".to_string(),
        "workspaceContains:..\\outside_secret.txt".to_string(),
        "workspaceContains:./../outside_secret.txt".to_string(),
        "workspaceContains:src/../../outside_secret.txt".to_string(),
        format!("workspaceContains:{}", outside_abs),
        "workspaceContains:/etc/passwd".to_string(),
        "workspaceContains:.//etc/passwd".to_string(),
        "workspaceContains:C:/Windows/win.ini".to_string(),
        "workspaceContains:./C:/Windows/win.ini".to_string(),
    ] {
        let raw_json = serde_json::to_string(&json!({
            "name": "escape-probe",
            "publisher": "acme",
            "version": "1.0.0",
            "engines": { "vscode": "^1.85.0" },
            "activationEvents": [unsafe_event],
        }))
        .unwrap();
        let m = ExtensionLoader::parse_manifest(&raw_json).unwrap();
        assert!(
            !m.matches_workspace(std::slice::from_ref(&ws_root)),
            "unsafe workspaceContains pattern must not match outside workspace: {:?}",
            m.activation_events
        );
    }

    // Typed ActivationEvent roundtrip
    for raw in [
        "*",
        "onStartupFinished",
        "workspaceContains:Cargo.toml",
        "onView:v1",
        "onUri",
        "onWebviewPanel:wp",
        "onFileSystem:ssh",
        "onCustomEditor:ce",
        "onDebug",
        "onDebugInitialConfigurations",
        "onDebugResolve:lldb",
        "onDebugDynamicConfigurations",
        "onDebugAdapterProtocolTracker:lldb",
        "onTaskType:npm",
        "onAuthenticationRequest:github",
        "onNotebook:jupyter",
        "onNotebookSerializer:jupyter",
        "onTerminalProfile:bash",
        "onLanguage:rust",
        "onCommand:my.cmd",
    ] {
        assert_eq!(ActivationEvent::parse(raw).as_event_string(), raw);
    }
}

// =============================================================================
// 3. M2.2 Persistent Memento Storage, Isolated Dirs & EnvVarCollection
// =============================================================================

#[test]
fn test_m22_storage_persistence_isolated_dirs_and_env_var_collection() {
    let tmp = TempDirGuard(unique_temp_dir("m22_storage"));
    let user_data = tmp.0.join("user-data");
    let memento_file = user_data.join("state/memento.json");
    let ext_install_dir = tmp.0.join("extensions/pub.demo");

    let mgr1 = ExtHostStorageManager::new()
        .with_json_file(&memento_file)
        .unwrap()
        .with_user_data_dir(&user_data)
        .with_workspace_key("/workspace/alpha");

    let paths = mgr1.ensure_paths_for_extension("Pub.Demo").unwrap();
    assert!(paths.global_storage_path.starts_with(user_data.join("globalStorage")));
    assert!(paths
        .storage_path
        .as_ref()
        .unwrap()
        .starts_with(user_data.join("workspaceStorage")));
    assert!(paths.log_path.starts_with(user_data.join("logs")));
    assert!(!paths.global_storage_path.starts_with(&ext_install_dir));
    assert!(paths.global_storage_path.is_dir());
    assert!(paths.log_path.is_dir());

    // Persist globalState + workspaceState + sync keys via RPC
    mgr1.handle_rpc_call(
        "storage.updateState",
        &json!({ "extensionId": "pub.demo", "scope": "global", "key": "count", "value": 7 }),
    )
    .unwrap();
    mgr1.handle_rpc_call(
        "storage.updateState",
        &json!({ "extensionId": "pub.demo", "scope": "workspace", "key": "branch", "value": "main" }),
    )
    .unwrap();
    mgr1.handle_rpc_call(
        "storage.setKeysForSync",
        &json!({ "extensionId": "pub.demo", "keys": ["count"] }),
    )
    .unwrap();
    assert_eq!(mgr1.keys_for_sync("pub.demo"), vec!["count".to_string()]);

    // Reopen fresh manager from same JSON file -> state survives restart!
    let mgr2 = ExtHostStorageManager::new()
        .with_storage_backend(Arc::new(JsonFileStorageBackend::open(&memento_file).unwrap()))
        .with_user_data_dir(&user_data)
        .with_workspace_key("/workspace/alpha");

    let global = mgr2
        .handle_rpc_call(
            "storage.getState",
            &json!({ "extensionId": "pub.demo", "scope": "global" }),
        )
        .unwrap();
    assert_eq!(global["count"], json!(7));

    let ws_alpha = mgr2
        .handle_rpc_call(
            "storage.getState",
            &json!({ "extensionId": "pub.demo", "scope": "workspace" }),
        )
        .unwrap();
    assert_eq!(ws_alpha["branch"], json!("main"));

    // Different workspace key gets isolated workspaceState
    mgr2.set_workspace_key(Some("/workspace/beta".to_string()));
    let ws_beta = mgr2
        .handle_rpc_call(
            "storage.getState",
            &json!({ "extensionId": "pub.demo", "scope": "workspace" }),
        )
        .unwrap();
    assert_eq!(ws_beta, json!({}));

    // Delete key works
    mgr2.handle_rpc_call(
        "storage.updateState",
        &json!({ "extensionId": "pub.demo", "scope": "global", "key": "count", "delete": true }),
    )
    .unwrap();
    assert_eq!(
        mgr2.handle_rpc_call(
            "storage.getState",
            &json!({ "extensionId": "pub.demo", "scope": "global" }),
        )
        .unwrap(),
        json!({})
    );

    // EnvironmentVariableCollection mutators -> apply_to_env
    let env_vars = ExtHostEnvVarManager::new();
    env_vars
        .handle_rpc_call(
            "env.updateEnvironmentVariables",
            &json!({
                "extensionId": "pub.py",
                "scope": null,
                "persistent": true,
                "mutators": [
                    { "variable": "PATH", "type": 3, "value": "/venv/bin:", "options": { "applyAtProcessCreation": true } },
                    { "variable": "VIRTUAL_ENV", "type": 1, "value": "/venv", "options": { "applyAtProcessCreation": true } },
                    { "variable": "FLAGS", "type": 2, "value": " --fast", "options": { "applyAtProcessCreation": true } },
                    { "variable": "SHELL_ONLY", "type": 1, "value": "skip", "options": { "applyAtProcessCreation": false } }
                ]
            }),
        )
        .unwrap();
    env_vars
        .handle_rpc_call(
            "env.updateEnvironmentVariables",
            &json!({
                "extensionId": "pub.py",
                "scope": "file:///ws/a",
                "persistent": false,
                "mutators": [
                    { "variable": "SCOPED_VAR", "type": 1, "value": "folder_a", "options": { "applyAtProcessCreation": true } }
                ]
            }),
        )
        .unwrap();

    let mut pty_env = HashMap::new();
    pty_env.insert("PATH".to_string(), "/usr/bin".to_string());
    pty_env.insert("FLAGS".to_string(), "--base".to_string());
    env_vars.apply_to_env_for_scope(Some("file:///ws/a"), &mut pty_env);
    assert_eq!(pty_env.get("PATH").map(String::as_str), Some("/venv/bin:/usr/bin"));
    assert_eq!(pty_env.get("VIRTUAL_ENV").map(String::as_str), Some("/venv"));
    assert_eq!(pty_env.get("FLAGS").map(String::as_str), Some("--base --fast"));
    assert_eq!(pty_env.get("SCOPED_VAR").map(String::as_str), Some("folder_a"));
    assert!(!pty_env.contains_key("SHELL_ONLY"));

    env_vars.clear_non_persistent();
    assert_eq!(env_vars.collections().len(), 1);
}

// =============================================================================
// 4. M2.1 Watchdog Exponential Backoff & User Opt-Out
// =============================================================================

#[test]
fn test_m21_watchdog_backoff_and_opt_out() {
    let t0 = Instant::now();
    let mut wd = ExtHostWatchdog::new(Duration::from_millis(50), Duration::from_millis(150), 3)
        .with_backoff(Duration::from_millis(100), Duration::from_millis(350));

    assert_eq!(wd.next_restart_backoff(), Duration::from_millis(100));
    wd.record_restart(t0);
    assert_eq!(wd.next_restart_backoff(), Duration::from_millis(200));
    wd.record_restart(t0 + Duration::from_millis(250));
    assert_eq!(wd.next_restart_backoff(), Duration::from_millis(350)); // capped

    // User opt-out flag disables auto-restart without hitting RestartLimitReached
    wd.reset_restart_budget(t0);
    wd.set_auto_restart_enabled(false);
    wd.mark_ping_sent(t0);
    assert!(matches!(
        wd.check_health(t0 + Duration::from_millis(300)),
        WatchdogHealth::Unresponsive {
            can_auto_restart: false,
            restarts: 0,
            ..
        }
    ));
}

// =============================================================================
// 5. M2.3 Managers & DocumentFilter Scoring
// =============================================================================

#[tokio::test]
async fn test_m23_managers_and_document_filter_scoring() {
    // DocumentFilter scoring
    let reg = ProviderRegistry::new();
    reg.register_with_filters(
        ProviderRegistration {
            id: "generic".to_string(),
            provider_type: ProviderType::DocumentSymbol,
            language_selector: Some("*".to_string()),
        },
        vec![DocumentFilter {
            language: Some("*".to_string()),
            ..Default::default()
        }],
        vec![],
        None,
    );
    reg.register_with_filters(
        ProviderRegistration {
            id: "exact-rust-file".to_string(),
            provider_type: ProviderType::DocumentSymbol,
            language_selector: Some("rust".to_string()),
        },
        vec![DocumentFilter {
            language: Some("rust".to_string()),
            scheme: Some("file".to_string()),
            pattern: Some("**/*.rs".to_string()),
            notebook_type: None,
        }],
        vec![],
        None,
    );
    let matched = reg.get_providers_for_document(
        ProviderType::DocumentSymbol,
        "rust",
        "file:///workspace/src/lib.rs",
        None,
    );
    assert_eq!(matched.len(), 2);
    assert_eq!(matched[0].id, "exact-rust-file");

    let git_matched = reg.get_providers_for_document(
        ProviderType::DocumentSymbol,
        "rust",
        "git://repo/src/lib.rs",
        None,
    );
    assert_eq!(git_matched.len(), 1);
    assert_eq!(git_matched[0].id, "generic");

    // Comments manager CRUD + cascade dispose
    let comments = ExtHostCommentsManager::new();
    comments
        .handle_rpc_call(
            "comments.createCommentController",
            &json!({ "id": "pr-review", "label": "PR Review", "hasCommentingRangeProvider": true }),
        )
        .unwrap();
    comments
        .handle_rpc_call(
            "comments.createCommentThread",
            &json!({
                "id": "thread-1",
                "controllerId": "pr-review",
                "uri": "file:///ws/a.rs",
                "comments": [{ "body": "Nice!", "author": { "name": "Alice" } }]
            }),
        )
        .unwrap();
    assert_eq!(comments.threads_for_uri("file:///ws/a.rs").len(), 1);
    comments
        .handle_rpc_call("comments.disposeCommentController", &json!({ "id": "pr-review" }))
        .unwrap();
    assert!(comments.list_threads().is_empty());

    // FileWatcher manager
    let watchers = ExtHostFileWatcherManager::new();
    let rpc = RpcBridge::new();
    watchers
        .handle_rpc_call(
            "workspace.createFileSystemWatcher",
            &json!({
                "id": "w1",
                "globPattern": "**/*.rs",
                "ignoreDeleteEvents": true
            }),
        )
        .unwrap();
    assert_eq!(
        watchers.dispatch_fs_change(&rpc, "change", "file:///ws/src/main.rs"),
        1
    );
    assert_eq!(
        watchers.dispatch_fs_change(&rpc, "delete", "file:///ws/src/main.rs"),
        0
    );
    assert_eq!(
        watchers.dispatch_fs_change(&rpc, "change", "file:///ws/README.md"),
        0
    );
    assert_eq!(rpc.drain_notifications().len(), 1);

    // Regression: base_uri prefix matching must respect directory boundaries (no sibling prefix
    // false positives) and handle case-insensitive Windows drive letters.
    let scoped_watcher = ExtFileWatcherEntry {
        id: "w-scoped".to_string(),
        glob_pattern: "**/*.rs".to_string(),
        base_uri: Some("file:///repo/app".to_string()),
        ..Default::default()
    };
    assert!(scoped_watcher.matches("change", "file:///repo/app/main.rs"));
    assert!(scoped_watcher.matches("change", "file:///repo/app/src/lib.rs"));
    assert!(
        !scoped_watcher.matches("change", "file:///repo/app2/main.rs"),
        "base_uri file:///repo/app must NOT match sibling file:///repo/app2/main.rs"
    );

    let win_watcher = ExtFileWatcherEntry {
        id: "w-win".to_string(),
        glob_pattern: "**/*.rs".to_string(),
        base_uri: Some("file:///C:/repo/app".to_string()),
        ..Default::default()
    };
    assert!(win_watcher.matches("change", "file:///c:/repo/app/main.rs"));
    assert!(win_watcher.matches("change", "file:///c%3A/repo/app/src/lib.rs"));
    assert!(!win_watcher.matches("change", "file:///c:/repo/app2/main.rs"));

    // Window manager new M2.3 RPCs + production_default
    let win = ExtHostWindowManager::production_default();
    assert!(win.await_responses());
    win.set_dialog_responder(|req| match req.kind {
        ExtDialogKind::OpenDialog => Some(json!(["file:///picked.txt"])),
        ExtDialogKind::SaveDialog => Some(json!("file:///saved.txt")),
        ExtDialogKind::WorkspaceFolderPick => Some(json!({ "uri": "file:///ws", "name": "ws", "index": 0 })),
    });
    assert_eq!(
        win.handle_rpc_call("window.showOpenDialog", &json!({}))
            .await
            .unwrap(),
        json!(["file:///picked.txt"])
    );
    assert_eq!(
        win.handle_rpc_call("window.showSaveDialog", &json!({}))
            .await
            .unwrap(),
        json!("file:///saved.txt")
    );
    win.set_active_color_theme(ExtColorTheme { kind: 3 }, None);
    assert_eq!(
        win.handle_rpc_call("window.getActiveColorTheme", &json!({}))
            .await
            .unwrap(),
        json!({ "kind": 3 })
    );
    win.set_window_focus_state(ExtWindowFocusState { focused: false, active: true }, None);
    assert_eq!(
        win.handle_rpc_call("window.getWindowState", &json!({}))
            .await
            .unwrap(),
        json!({ "focused": false, "active": true })
    );
    win.set_tab_groups(
        vec![ExtTabGroupState {
            view_column: 1,
            is_active: true,
            tabs: vec![ExtTabState {
                label: "lib.rs".to_string(),
                is_active: true,
                ..Default::default()
            }],
        }],
        None,
    );
    assert_eq!(
        win.handle_rpc_call("window.getTabGroups", &json!({}))
            .await
            .unwrap()[0]["tabs"][0]["label"],
        json!("lib.rs")
    );

    // StatusBar command object + status messages
    let sb = ExtStatusBarManager::new();
    sb.handle_rpc_call(
        "window.setStatusBarItem",
        &json!({
            "id": "sb1",
            "text": "$(check) Ready",
            "name": "Build Status",
            "command": { "command": "build.show", "title": "Show", "arguments": [1] }
        }),
    )
    .unwrap();
    assert_eq!(sb.get_item("sb1").unwrap().command.as_deref(), Some("build.show"));
    assert_eq!(sb.item_meta("sb1").unwrap().name.as_deref(), Some("Build Status"));
    sb.handle_rpc_call(
        "window.setStatusBarMessage",
        &json!({ "id": "m1", "text": "Indexing..." }),
    )
    .unwrap();
    assert_eq!(sb.status_messages().len(), 1);
    sb.handle_rpc_call("window.clearStatusBarMessage", &json!({ "id": "m1" }))
        .unwrap();
    assert!(sb.status_messages().is_empty());

    // SCM actionButton + hasHistoryProvider
    let scm = ExtHostScmManager::new();
    scm.handle_rpc_call("scm.createSourceControl", &json!({ "id": "git", "label": "Git" }))
        .unwrap();
    scm.handle_rpc_call(
        "scm.updateSourceControl",
        &json!({
            "id": "git",
            "hasHistoryProvider": true,
            "actionButton": { "command": { "command": "git.commit", "title": "Commit" } }
        }),
    )
    .unwrap();
    let sc_state = scm.get_source_control("git").unwrap();
    assert!(sc_state.has_history_provider);
    assert!(sc_state.action_button.is_some());

    // Debug DataBreakpoint + customRequest + inlineAdapterMessage
    let dbg = ExtHostDebugManager::new();
    dbg.handle_rpc_call(
        "debug.addBreakpoints",
        &json!({ "breakpoints": [{ "id": "dbp1", "dataId": "0x1000", "accessType": "write", "enabled": true }] }),
    )
    .unwrap();
    assert_eq!(dbg.list_breakpoints()[0].kind, "data");
    assert_eq!(dbg.list_breakpoints()[0].data_id.as_deref(), Some("0x1000"));
    dbg.set_custom_request_handler(|sid, cmd, _| Ok(json!({ "sid": sid, "cmd": cmd, "ok": true })));
    let cr = dbg
        .handle_rpc_call(
            "debug.customRequest",
            &json!({ "sessionId": "s1", "command": "evaluate", "args": {} }),
        )
        .unwrap();
    assert_eq!(cr["ok"], json!(true));

    // Tests live updateTestItem + addCoverage
    let tests = ExtHostTestManager::new();
    tests
        .handle_rpc_call("tests.createController", &json!({ "id": "c1", "label": "Cargo" }))
        .unwrap();
    tests
        .handle_rpc_call(
            "tests.updateItems",
            &json!({
                "controllerId": "c1",
                "items": [{ "id": "t1", "label": "Old Label", "children": [{ "id": "t1.a", "label": "Child" }] }]
            }),
        )
        .unwrap();
    tests
        .handle_rpc_call(
            "tests.updateTestItem",
            &json!({
                "controllerId": "c1",
                "id": "t1.a",
                "patch": { "label": "Patched Child", "busy": true, "sortText": "01" }
            }),
        )
        .unwrap();
    let ctrl = tests.get_controller("c1").unwrap();
    assert_eq!(ctrl.items[0].children[0].label, "Patched Child");
    assert!(ctrl.items[0].children[0].busy);
    assert_eq!(ctrl.items[0].children[0].sort_text.as_deref(), Some("01"));

    tests
        .handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "r1", "controllerId": "c1" }),
        )
        .unwrap();
    tests
        .handle_rpc_call(
            "tests.addCoverage",
            &json!({
                "runId": "r1",
                "coverage": {
                    "uri": "file:///ws/src/lib.rs",
                    "statementCoverage": { "covered": 18, "total": 20 }
                }
            }),
        )
        .unwrap();
    let run = tests.get_run("r1").unwrap();
    assert_eq!(run.coverage.len(), 1);
    assert_eq!(run.coverage[0].statement_coverage.as_ref().unwrap().covered, 18);

    // Notebook + Webview + Terminal new handlers
    let nb = ExtHostNotebookManager::new();
    nb.handle_rpc_call(
        "notebooks.createController",
        &json!({ "id": "k1", "notebookType": "jupyter", "label": "Py" }),
    )
    .unwrap();
    nb.handle_rpc_call(
        "notebooks.updateController",
        &json!({ "id": "k1", "label": "Python 3.12", "description": "venv" }),
    )
    .unwrap();
    assert_eq!(nb.get_controller("k1").unwrap().label, "Python 3.12");
    assert_eq!(nb.get_controller("k1").unwrap().description.as_deref(), Some("venv"));

    let wv = ExtHostWebviewManager::new();
    wv.handle_rpc_call(
        "window.createWebviewPanel",
        json!({ "id": "p1", "viewType": "demo", "title": "Old" }),
    )
    .unwrap();
    wv.handle_rpc_call(
        "window.setWebviewTitle",
        json!({ "id": "p1", "title": "New Title" }),
    )
    .unwrap();
    assert_eq!(wv.get_panel("p1").unwrap().title, "New Title");

    let term = ExtHostTerminalManager::new();
    term.handle_rpc_call(
        "window.createTerminal",
        &json!({ "id": "t1", "name": "ExtPty", "isExtensionTerminal": true }),
    )
    .unwrap();
    term.set_terminal_process_id("t1", Some(4242));
    assert_eq!(
        term.handle_rpc_call("window.getTerminalProcessId", &json!({ "id": "t1" }))
            .unwrap(),
        json!(4242)
    );
    term.handle_rpc_call("window.writeTerminalPty", &json!({ "id": "t1", "data": "hello\r\n" }))
        .unwrap();
    assert_eq!(term.get_terminal("t1").unwrap().pty_output, vec!["hello\r\n"]);
}

// =============================================================================
// 5b. M2.1 Cancel-Safety Regression for activate_extension_for_event
// =============================================================================

#[tokio::test]
async fn test_m21_activation_cancel_safety_no_deadlock() {
    let rpc = Arc::new(RpcBridge::new());
    rpc.set_transport_active(true);
    let bridge = Arc::new(LanguageFeatureBridge::new(
        Arc::new(ProviderRegistry::new()),
        Arc::clone(&rpc),
        Arc::new(rustcode_protocols::lsp::LspClientManager::new()),
    ));

    bridge.env_manager().set_extensions(
        ["acme.cancel-concurrent", "acme.cancel-sequential"]
            .into_iter()
            .map(|ext_id| ExtensionSnapshot {
                id: ext_id.to_string(),
                extension_path: "/tmp/ext".to_string(),
                is_active: false,
                package_json: json!({ "name": ext_id, "publisher": "acme", "version": "1.0.0" }),
                extension_kind: 1,
            })
            .collect(),
    );

    async fn wait_for_activate_request(rpc: &RpcBridge, target_id: &str) -> u64 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            for msg in rpc.take_outbound_requests() {
                match msg {
                    RpcMessage::Request { id, method, params }
                        if method == "extensions.activate"
                            && params["id"].as_str() == Some(target_id) =>
                    {
                        return id;
                    }
                    _ => {}
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for extensions.activate for {}",
                target_id
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    // 1. Concurrent waiter case: caller 1 is cancelled mid-await via timeout; caller 2 waiting on
    //    the in-flight entry wakes immediately from Cancelled, retries activation, and succeeds.
    let b1 = Arc::clone(&bridge);
    let caller1 = tokio::spawn(async move {
        tokio::time::timeout(
            Duration::from_millis(80),
            b1.activate_extension_for_event("acme.cancel-concurrent", Some("onCommand:first")),
        )
        .await
    });

    let req1_id = wait_for_activate_request(&rpc, "acme.cancel-concurrent").await;
    assert!(req1_id > 0);

    let b2 = Arc::clone(&bridge);
    let caller2 = tokio::spawn(async move {
        b2.activate_extension_for_event("acme.cancel-concurrent", Some("onCommand:second"))
            .await
    });

    // Wait for caller 1 to time out (dropping its future mid-await).
    let c1_res = caller1.await.unwrap();
    assert!(c1_res.is_err(), "caller 1 should have been cancelled by timeout");

    // Caller 2 must NOT deadlock: it wakes, becomes the new activator, and sends a fresh request.
    let req2_id = wait_for_activate_request(&rpc, "acme.cancel-concurrent").await;
    assert_ne!(req2_id, req1_id);
    assert!(rpc.handle_incoming_response(req2_id, Some(json!({ "ok": true })), None));

    let snap = tokio::time::timeout(Duration::from_secs(2), caller2)
        .await
        .expect("concurrent caller must not deadlock after first caller cancellation")
        .unwrap()
        .expect("concurrent caller retry should succeed");
    assert!(snap.is_active);

    // 2. Sequential case: isolated caller is cancelled mid-await; subsequent caller succeeds.
    let b3 = Arc::clone(&bridge);
    let seq1 = tokio::spawn(async move {
        tokio::time::timeout(
            Duration::from_millis(60),
            b3.activate_extension_for_event("acme.cancel-sequential", Some("onCommand:one")),
        )
        .await
    });
    let _stalled_id = wait_for_activate_request(&rpc, "acme.cancel-sequential").await;
    assert!(seq1.await.unwrap().is_err());

    let b4 = Arc::clone(&bridge);
    let seq2 = tokio::spawn(async move {
        b4.activate_extension_for_event("acme.cancel-sequential", Some("onCommand:two"))
            .await
    });
    let retry_id = wait_for_activate_request(&rpc, "acme.cancel-sequential").await;
    assert!(rpc.handle_incoming_response(retry_id, Some(json!({ "ok": true })), None));

    let snap2 = tokio::time::timeout(Duration::from_secs(2), seq2)
        .await
        .expect("subsequent caller must not deadlock after prior cancelled activation")
        .unwrap()
        .expect("subsequent activation should succeed");
    assert!(snap2.is_active);
}

// =============================================================================
// 6. LIVE NodeExtHostProcess Test 1:
//    First-run implicit onCommand:<cmd> auto-activation, real JSON args & return,
//    RUSTCODE_L10N_BUNDLE, isolated storage URIs, EnvVarCollection, deactivate(),
//    and persistent Memento surviving a full Node.js process restart!
// =============================================================================

#[tokio::test]
async fn test_live_node_first_run_command_l10n_storage_env_and_deactivate() {
    let tmp = TempDirGuard(unique_temp_dir("live_lifecycle"));
    let user_data = tmp.0.join("user-data");
    let memento_file = user_data.join("state/memento.json");
    let ext_dir = tmp.0.join("ext-lifecycle");
    let deactivate_marker = tmp.0.join("deactivated.txt");
    let l10n_bundle = tmp.0.join("bundle.l10n.json");

    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(
        &l10n_bundle,
        r#"{ "sum_msg": "Calculated sum is {0}" }"#,
    )
    .unwrap();

    // Manifest has engines.vscode >= 1.74 and NO explicit activationEvents -> relies on implicit onCommand!
    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "lifecycle-ext",
            "publisher": "rustcode",
            "version": "1.0.0",
            "engines": { "vscode": "^1.85.0" },
            "main": "./extension.js",
            "contributes": {
                "commands": [
                    { "command": "lifecycle.addAndStore", "title": "Add And Store" },
                    { "command": "lifecycle.readStored", "title": "Read Stored" }
                ]
            }
        }"#,
    )
    .unwrap();

    let marker_escaped = deactivate_marker
        .to_string_lossy()
        .replace('\\', "\\\\");
    let ext_js = format!(
        r#"
const fs = require('fs');
const vscode = require('vscode');

let _ctx = null;

function activate(context) {{
  _ctx = context;

  context.environmentVariableCollection.replace('RUSTCODE_EXT_FLAG', 'enabled');
  context.environmentVariableCollection.prepend('PATH', '/ext/bin:');

  context.subscriptions.push(
    vscode.commands.registerCommand('lifecycle.addAndStore', async (a, b) => {{
      const sum = Number(a) + Number(b);
      await context.globalState.update('lastSum', sum);
      await context.workspaceState.update('lastPair', `${{a}}+${{b}}`);
      const localized = vscode.l10n.t('sum_msg', sum);
      return {{
        sum,
        localized,
        extensionPath: context.extensionPath,
        globalStoragePath: context.globalStorageUri.fsPath,
        storagePath: context.storageUri ? context.storageUri.fsPath : null,
        logPath: context.logUri.fsPath,
      }};
    }})
  );

  context.subscriptions.push(
    vscode.commands.registerCommand('lifecycle.readStored', () => {{
      return {{
        lastSum: context.globalState.get('lastSum'),
        lastPair: context.workspaceState.get('lastPair'),
      }};
    }})
  );
}}

function deactivate() {{
  fs.writeFileSync("{marker_escaped}", "deactivated-ok", "utf8");
}}

module.exports = {{ activate, deactivate }};
"#
    );
    std::fs::write(ext_dir.join("extension.js"), ext_js).unwrap();

    // --- Process 1 ---
    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let shared_loader = Arc::new(RwLock::new(loader));

    let storage1 = Arc::new(
        ExtHostStorageManager::new()
            .with_json_file(&memento_file)
            .unwrap()
            .with_user_data_dir(&user_data)
            .with_workspace_key("/ws/project-one"),
    );

    let bridge1 = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_storage_manager(storage1)
            .with_shared_extension_loader(Arc::clone(&shared_loader))
            .with_command_timeout(Duration::from_secs(5)),
    );

    let cfg1 = NodeExtHostConfig {
        wire_format: RpcWireFormat::ContentLengthJson,
        l10n_bundle_path: Some(l10n_bundle.clone()),
        ..Default::default()
    };
    let mut proc1 = NodeExtHostProcess::spawn(Arc::clone(&bridge1), cfg1)
        .expect("NodeExtHostProcess spawn must succeed with Node >= 18");
    assert!(
        proc1
            .node_runtime_status()
            .is_some_and(|s| s.meets_minimum && s.version.is_some_and(|v| v.major >= 18))
    );
    bridge1.push_initial_state();

    // First-run onCommand BEFORE activating extension -> must auto-activate via 1.74+ implicit event and return real result!
    assert!(!shared_loader.read().is_activated("rustcode.lifecycle-ext"));
    let res = bridge1
        .request_execute_command("lifecycle.addAndStore", vec![json!(17), json!(25)])
        .await
        .expect("first-run command must auto-activate and succeed");

    assert!(shared_loader.read().is_activated("rustcode.lifecycle-ext"));
    assert_eq!(res["sum"], json!(42));
    assert_eq!(res["localized"], json!("Calculated sum is 42"));

    // Verify isolated storage dirs are outside extensionPath
    let ext_path_str = res["extensionPath"].as_str().unwrap();
    let global_storage_str = res["globalStoragePath"].as_str().unwrap();
    let storage_str = res["storagePath"].as_str().unwrap();
    let log_str = res["logPath"].as_str().unwrap();
    assert!(!Path::new(global_storage_str).starts_with(Path::new(ext_path_str)));
    assert!(!Path::new(storage_str).starts_with(Path::new(ext_path_str)));
    assert!(!Path::new(log_str).starts_with(Path::new(ext_path_str)));

    bridge1.rpc_bridge.sync_incoming_notifications().await;

    // Verify EnvironmentVariableCollection reached Rust and applies to PTY env
    let mut env_map = HashMap::new();
    env_map.insert("PATH".to_string(), "/usr/bin".to_string());
    bridge1.env_var_manager().apply_to_env(&mut env_map);
    assert_eq!(
        env_map.get("RUSTCODE_EXT_FLAG").map(String::as_str),
        Some("enabled")
    );
    assert_eq!(
        env_map.get("PATH").map(String::as_str),
        Some("/ext/bin:/usr/bin")
    );

    // Graceful shutdown triggers deactivate() in JS
    proc1
        .shutdown_graceful(Duration::from_secs(3))
        .await
        .unwrap();
    assert!(
        deactivate_marker.exists(),
        "deactivate() should have written marker file on shutdown"
    );
    assert_eq!(
        std::fs::read_to_string(&deactivate_marker).unwrap(),
        "deactivated-ok"
    );

    // --- Process 2: Fresh Node process + fresh ExtHostStorageManager reading the persisted Memento file ---
    let mut loader2 = ExtensionLoader::new();
    loader2.load_from_dir(&ext_dir).unwrap();
    let shared_loader2 = Arc::new(RwLock::new(loader2));
    let storage2 = Arc::new(
        ExtHostStorageManager::new()
            .with_storage_backend(Arc::new(JsonFileStorageBackend::open(&memento_file).unwrap()))
            .with_user_data_dir(&user_data)
            .with_workspace_key("/ws/project-one"),
    );
    let bridge2 = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_storage_manager(storage2)
            .with_shared_extension_loader(shared_loader2)
            .with_command_timeout(Duration::from_secs(5)),
    );
    let mut proc2 = NodeExtHostProcess::spawn(
        Arc::clone(&bridge2),
        NodeExtHostConfig {
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .unwrap();
    bridge2.push_initial_state();

    let persisted = bridge2
        .request_execute_command("lifecycle.readStored", vec![])
        .await
        .expect("second process should read persisted memento");
    assert_eq!(persisted["lastSum"], json!(42));
    assert_eq!(persisted["lastPair"], json!("17+25"));

    proc2
        .shutdown_graceful(Duration::from_secs(2))
        .await
        .unwrap();
}

// =============================================================================
// 7. LIVE NodeExtHostProcess Test 2:
//    Real TextDocumentProxy + CancellationToken (`rpc.cancelRequest`) +
//    M2.3 Language Providers, Comments, Progress, QuickInput, Decorations,
//    FileSystemWatcher, willSaveTextDocument, Pseudoterminal, Tasks, Auth!
// =============================================================================

#[tokio::test]
async fn test_live_node_m23_providers_cancellation_and_apis() {
    let tmp = TempDirGuard(unique_temp_dir("live_m23"));
    let ext_dir = tmp.0.join("m23-ext");
    std::fs::create_dir_all(&ext_dir).unwrap();

    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "m23-ext",
            "publisher": "rustcode",
            "version": "1.0.0",
            "engines": { "vscode": "^1.85.0" },
            "main": "./extension.js",
            "activationEvents": ["*"]
        }"#,
    )
    .unwrap();

    let ext_js = r##"
const vscode = require('vscode');

let cancelObserved = false;
let watcherEvents = [];
let quickInputAcceptedValue = null;

function activate(context) {
  // 1. Language providers verifying real TextDocumentProxy (document.getText(), languageId, lineCount)
  context.subscriptions.push(
    vscode.languages.registerDocumentSymbolProvider({ language: 'rust', scheme: 'file' }, {
      provideDocumentSymbols(document) {
        const text = document.getText();
        return [{
          name: text.includes('fn main') ? 'main' : 'unknown',
          kind: vscode.SymbolKind.Function,
          range: new vscode.Range(0, 0, 0, 7),
          selectionRange: new vscode.Range(0, 3, 0, 7),
        }];
      }
    })
  );

  context.subscriptions.push(
    vscode.languages.registerColorProvider('rust', {
      provideDocumentColors(document) {
        return [{
          range: new vscode.Range(0, 0, 0, 7),
          color: new vscode.Color(1, 0, 0, 1),
        }];
      },
      provideColorPresentations(color) {
        return [new vscode.ColorPresentation('#ff0000')];
      }
    })
  );

  context.subscriptions.push(
    vscode.languages.registerFoldingRangeProvider('rust', {
      provideFoldingRanges(document) {
        return [new vscode.FoldingRange(0, Math.max(0, document.lineCount - 1))];
      }
    })
  );

  context.subscriptions.push(
    vscode.languages.registerDeclarationProvider('rust', {
      provideDeclaration(document) {
        return new vscode.Location(document.uri, new vscode.Position(0, 0));
      }
    })
  );

  context.subscriptions.push(
    vscode.languages.registerDocumentRangeFormattingEditProvider('rust', {
      provideDocumentRangeFormattingEdits(document, range) {
        return [vscode.TextEdit.replace(range, 'formatted_range')];
      }
    })
  );

  // Slow hover provider to verify live rpc.cancelRequest -> CancellationToken
  context.subscriptions.push(
    vscode.languages.registerHoverProvider('rust', {
      provideHover(_doc, _pos, token) {
        return new Promise((resolve) => {
          token.onCancellationRequested(() => {
            cancelObserved = true;
            resolve(undefined);
          });
          setTimeout(() => resolve(new vscode.Hover('too-late')), 5000);
        });
      }
    })
  );

  // 2. Comments API
  const commentCtrl = vscode.comments.createCommentController('review-ctrl', 'Review');
  commentCtrl.commentingRangeProvider = {
    provideCommentingRanges(document) {
      return [new vscode.Range(0, 0, Math.max(0, document.lineCount - 1), 0)];
    }
  };
  commentCtrl.createCommentThread(
    vscode.Uri.parse('file:///ws/src/main.rs'),
    new vscode.Range(0, 0, 0, 5),
    [{ body: 'Looks good!', mode: 1, author: { name: 'Reviewer' } }]
  );
  context.subscriptions.push(commentCtrl);

  // 3. FileSystemWatcher
  const watcher = vscode.workspace.createFileSystemWatcher('**/*.rs');
  watcher.onDidChange((uri) => watcherEvents.push({ type: 'change', uri: uri.toString() }));
  context.subscriptions.push(watcher);

  // 4. onWillSaveTextDocument
  context.subscriptions.push(
    vscode.workspace.onWillSaveTextDocument((ev) => {
      ev.waitUntil(Promise.resolve([
        vscode.TextEdit.insert(new vscode.Position(0, 0), '// header\n')
      ]));
    })
  );

  // 5. Decorations + Stateful QuickPick + Pseudoterminal
  const decType = vscode.window.createTextEditorDecorationType({ backgroundColor: 'rgba(255,0,0,0.2)' });
  context.subscriptions.push(decType);

  const qp = vscode.window.createQuickPick();
  qp.title = 'Select Target';
  qp.items = [{ label: 'debug' }, { label: 'release' }];
  qp.onDidAccept(() => {
    quickInputAcceptedValue = qp.value;
    qp.hide();
  });
  qp.show();

  const writeEmitter = new vscode.EventEmitter();
  const pty = {
    onDidWrite: writeEmitter.event,
    open() {
      writeEmitter.fire('PTY-READY\r\n');
    },
    close() {},
    handleInput(data) {
      writeEmitter.fire('ECHO:' + data);
    }
  };
  const ptyTerm = vscode.window.createTerminal({ name: 'ExtPTY', pty });

  // 6. Task provider + Auth provider
  context.subscriptions.push(
    vscode.tasks.registerTaskProvider('cargo', {
      provideTasks() {
        return [new vscode.Task({ type: 'cargo', command: 'check' }, 2, 'cargo check', 'cargo')];
      },
      resolveTask(t) { return t; }
    })
  );

  context.subscriptions.push(
    vscode.authentication.registerAuthenticationProvider('demo-auth', 'Demo Auth', {
      onDidChangeSessions: new vscode.EventEmitter().event,
      async getSessions() { return []; },
      async createSession(scopes) {
        return {
          id: 'sess-1',
          accessToken: 'tok-xyz',
          account: { id: 'u1', label: 'Ada' },
          scopes: Array.from(scopes || []),
        };
      },
      async removeSession() {}
    })
  );

  // Inspection command to read live JS state
  context.subscriptions.push(
    vscode.commands.registerCommand('m23.inspect', () => ({
      cancelObserved,
      watcherEvents,
      quickInputAcceptedValue,
      ptyTermId: ptyTerm.id,
      decKey: decType.key,
      qpId: qp._id || null,
    }))
  );
}

module.exports = { activate };
"##;
    std::fs::write(ext_dir.join("extension.js"), ext_js).unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(Arc::new(RwLock::new(loader)))
            .with_command_timeout(Duration::from_secs(5)),
    );

    let mut proc = NodeExtHostProcess::spawn(
        Arc::clone(&bridge),
        NodeExtHostConfig {
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .unwrap();
    bridge.push_initial_state();
    bridge.activate_extension("rustcode.m23-ext").await.unwrap();
    bridge.rpc_bridge.sync_incoming_notifications().await;

    // Open a real Rust document so JS receives real TextDocumentProxy!
    let doc_uri = "file:///ws/src/main.rs";
    bridge
        .did_open_document(doc_uri, "rust", 1, "fn main() {\n    println!(\"hi\");\n}\n")
        .await;

    // Test new language providers receiving full document text!
    let symbols = bridge.request_document_symbols(doc_uri, "rust").await;
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0]["name"], json!("main"));

    let colors = bridge.request_document_colors(doc_uri, "rust").await;
    assert_eq!(colors.len(), 1);
    let presentations = bridge
        .request_color_presentations(
            doc_uri,
            "rust",
            json!({ "red": 1, "green": 0, "blue": 0, "alpha": 1 }),
            LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 7)),
        )
        .await;
    assert_eq!(presentations[0]["label"], json!("#ff0000"));

    let folds = bridge.request_folding_ranges(doc_uri, "rust", json!({})).await;
    assert_eq!(folds.len(), 1);
    assert_eq!(folds[0]["end"], json!(3));

    let decls = bridge
        .request_declaration(doc_uri, "rust", LspPosition::new(0, 3))
        .await;
    assert_eq!(decls.len(), 1);

    let range_edits = bridge
        .request_range_formatting(
            doc_uri,
            "rust",
            LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 7)),
            FormattingOptions::new(4, true),
        )
        .await;
    assert_eq!(range_edits.len(), 1);
    assert_eq!(range_edits[0].new_text, "formatted_range");

    // Test live rpc.cancelRequest reaching JS CancellationToken!
    let hover_providers = bridge
        .provider_registry
        .get_providers_for_document(ProviderType::Hover, "rust", doc_uri, None);
    assert_eq!(hover_providers.len(), 1);
    let cancel_notify = Arc::new(tokio::sync::Notify::new());
    let cancel_clone = Arc::clone(&cancel_notify);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        cancel_clone.notify_one();
    });
    let hover_res = bridge
        .rpc_bridge
        .request_cancellable(
            "languages.provideHover",
            json!({
                "providerId": hover_providers[0].id,
                "uri": doc_uri,
                "position": { "line": 0, "character": 0 },
            }),
            Duration::from_secs(4),
            Some(cancel_notify),
        )
        .await;
    assert!(hover_res.is_err());
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Test Comments manager state + live commentingRangeProvider RPC
    assert_eq!(bridge.comments_manager.list_controllers().len(), 1);
    assert_eq!(bridge.comments_manager.threads_for_uri(doc_uri).len(), 1);
    let comment_ranges = bridge
        .comments_manager
        .request_commenting_ranges(
            &bridge.rpc_bridge,
            "review-ctrl",
            doc_uri,
            None,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert!(comment_ranges.as_array().is_some_and(|a| !a.is_empty()));

    // Test FileSystemWatcher live dispatch
    assert_eq!(bridge.file_watcher_manager.watcher_count(), 1);
    assert_eq!(
        bridge
            .file_watcher_manager
            .dispatch_fs_change(&bridge.rpc_bridge, "change", doc_uri),
        1
    );

    // Test willSaveTextDocument returning TextEdit
    let save_edits = bridge
        .request_will_save_text_document(doc_uri, 1, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(save_edits.len(), 1);
    assert_eq!(save_edits[0].new_text, "// header\n");

    // Test stateful QuickPick event round-trip
    let qis = bridge.window_manager.list_quick_inputs();
    assert_eq!(qis.len(), 1);
    assert!(qis[0].visible);
    bridge.window_manager.emit_quick_input_event(
        &bridge.rpc_bridge,
        &qis[0].id,
        "changeValue",
        json!({ "value": "release" }),
    );
    bridge.window_manager.emit_quick_input_event(
        &bridge.rpc_bridge,
        &qis[0].id,
        "accept",
        json!({}),
    );

    // Test live Pseudoterminal RPC (ptyOpen + ptyHandleInput -> writeTerminalPty)
    let state_before = bridge
        .request_execute_command("m23.inspect", vec![])
        .await
        .unwrap();
    let pty_term_id = state_before["ptyTermId"].as_str().unwrap().to_string();
    bridge
        .terminal_manager
        .request_pty_open(&bridge.rpc_bridge, &pty_term_id, 24, 80, Duration::from_secs(2))
        .await
        .unwrap();
    bridge
        .terminal_manager
        .request_pty_handle_input(
            &bridge.rpc_bridge,
            &pty_term_id,
            "hello",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    bridge.rpc_bridge.sync_incoming_notifications().await;
    let term_state = bridge.terminal_manager.get_terminal(&pty_term_id).unwrap();
    assert!(term_state.pty_output.iter().any(|s| s.contains("PTY-READY")));
    assert!(term_state.pty_output.iter().any(|s| s.contains("ECHO:hello")));

    // Test live Tasks fetchTasks invoking JS provider
    let fetched_tasks = bridge
        .task_manager
        .fetch_tasks_with_rpc(&bridge.rpc_bridge, Some("cargo"))
        .await
        .unwrap();
    assert_eq!(fetched_tasks.len(), 1);
    assert_eq!(fetched_tasks[0]["name"], json!("cargo check"));

    // Test live Authentication getSession(createIfNone: true) invoking JS provider
    let session = bridge
        .auth_manager
        .get_session_with_rpc(
            &bridge.rpc_bridge,
            "demo-auth",
            &["read:user".to_string()],
            &json!({ "createIfNone": true }),
        )
        .await
        .unwrap()
        .expect("should create session via JS auth provider");
    assert_eq!(session.access_token, "tok-xyz");
    assert_eq!(session.account.label, "Ada");

    // Inspect JS side to verify CancellationToken, FileSystemWatcher, and QuickPick events landed!
    tokio::time::sleep(Duration::from_millis(80)).await;
    let state_after = bridge
        .request_execute_command("m23.inspect", vec![])
        .await
        .unwrap();
    assert_eq!(state_after["cancelObserved"], json!(true));
    assert_eq!(state_after["watcherEvents"].as_array().unwrap().len(), 1);
    assert_eq!(state_after["quickInputAcceptedValue"], json!("release"));
    assert_eq!(bridge.window_manager.list_decoration_types().len(), 1);

    proc.shutdown_graceful(Duration::from_secs(2))
        .await
        .unwrap();
}

// =============================================================================
// 8. LIVE NodeExtHostProcess Test 3:
//    Watchdog kills truly hung Node.js process, honors user opt-out, applies
//    exponential backoff, respawns, and re-hydrates previously active extensions!
// =============================================================================

#[tokio::test]
async fn test_live_watchdog_kills_hung_host_and_rehydrates_extensions() {
    let tmp = TempDirGuard(unique_temp_dir("live_watchdog"));
    let ext_dir = tmp.0.join("hang-ext");
    std::fs::create_dir_all(&ext_dir).unwrap();

    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "hang-ext",
            "publisher": "rustcode",
            "version": "1.0.0",
            "engines": { "vscode": "^1.85.0" },
            "main": "./extension.js",
            "activationEvents": ["*"]
        }"#,
    )
    .unwrap();

    std::fs::write(
        ext_dir.join("extension.js"),
        r#"
const vscode = require('vscode');
function activate(context) {
  context.subscriptions.push(
    vscode.commands.registerCommand('hang.freeze', () => {
      // Truly hang the Node.js event loop forever
      while (true) {}
    })
  );
  context.subscriptions.push(
    vscode.commands.registerCommand('hang.pingCheck', () => 'alive-after-restart')
  );
}
module.exports = { activate };
"#,
    )
    .unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(Arc::new(RwLock::new(loader)))
            .with_command_timeout(Duration::from_secs(5)),
    );

    let wd = ExtHostWatchdog::new(Duration::from_millis(50), Duration::from_millis(200), 2)
        .with_backoff(Duration::from_millis(60), Duration::from_millis(240));
    let mut supervisor = ExtHostSupervisor::new(
        Arc::clone(&bridge),
        NodeExtHostConfig {
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
        wd,
    )
    .with_ping_timeout(Duration::from_millis(250));

    supervisor.start().unwrap();
    bridge.activate_extension("rustcode.hang-ext").await.unwrap();
    bridge.rpc_bridge.sync_incoming_notifications().await;

    // 1. Healthy probe succeeds
    assert!(matches!(
        supervisor.poll_and_recover().await,
        WatchdogRecoveryOutcome::Healthy { .. }
    ));
    let original_pid = supervisor.process().and_then(NodeExtHostProcess::pid);
    assert!(original_pid.is_some());

    // 2. Freeze the Node.js event loop via fire-and-forget notification
    bridge.rpc_bridge.notify(
        "commands.executeCommand",
        json!({ "command": "hang.freeze", "args": [] }),
    );
    tokio::time::sleep(Duration::from_millis(120)).await;

    // 3. With user opt-out enabled (`auto_restart_enabled = false`), watchdog reports unresponsive without killing
    supervisor.set_auto_restart_enabled(false);
    let opt_out_outcome = supervisor.poll_and_recover().await;
    assert!(matches!(
        opt_out_outcome,
        WatchdogRecoveryOutcome::UnresponsiveAutoRestartDisabled { .. }
    ));
    assert_eq!(
        supervisor.process().and_then(NodeExtHostProcess::pid),
        original_pid
    );

    // 4. Re-enable auto-restart -> watchdog kills hung host, waits backoff, respawns, and re-hydrates `rustcode.hang-ext`!
    supervisor.set_auto_restart_enabled(true);
    let restart_outcome = supervisor.poll_and_recover().await;
    match restart_outcome {
        WatchdogRecoveryOutcome::Restarted {
            attempt,
            backoff_ms,
            old_pid,
            new_pid,
            rehydrated_extensions,
            failed_extensions,
        } => {
            assert_eq!(attempt, 1);
            assert!(backoff_ms >= 60);
            assert_eq!(old_pid, original_pid);
            assert!(new_pid.is_some());
            assert_ne!(new_pid, old_pid);
            assert_eq!(
                rehydrated_extensions,
                vec!["rustcode.hang-ext".to_string()]
            );
            assert!(failed_extensions.is_empty());
        }
        other => panic!("Expected WatchdogRecoveryOutcome::Restarted, got {:?}", other),
    }

    // 5. Verify the restarted host is responsive AND the re-hydrated extension works!
    assert!(matches!(
        supervisor.poll_and_recover().await,
        WatchdogRecoveryOutcome::Healthy { .. }
    ));
    let check_res = bridge
        .request_execute_command("hang.pingCheck", vec![])
        .await
        .expect("rehydrated extension command should execute cleanly");
    assert_eq!(check_res, json!("alive-after-restart"));

    supervisor.shutdown(Duration::from_secs(2)).await.unwrap();
}

// =============================================================================
// 9. LIVE NodeExtHostProcess Test 4:
//    window.withProgress + cancelProgress, languages.{getLanguages,setTextDocumentLanguage,
//    setLanguageConfiguration,createLanguageStatusItem}, treeView.{updateMeta,reveal,getParent},
//    workspace.{getConfigurationSnapshot,applyEdit fileOperations}, and custom-scheme vfs.copy!
// =============================================================================

#[tokio::test]
async fn test_live_node_progress_languages_treeview_workspace_and_vfs_copy() {
    let tmp = TempDirGuard(unique_temp_dir("live_extras"));
    let ws_dir = tmp.0.join("workspace");
    let ext_dir = tmp.0.join("extras-ext");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::create_dir_all(&ext_dir).unwrap();

    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "extras-ext",
            "publisher": "rustcode",
            "version": "1.0.0",
            "engines": { "vscode": "^1.85.0" },
            "main": "./extension.js",
            "activationEvents": ["*"],
            "contributes": {
                "languages": [{ "id": "customdsl", "extensions": [".dsl"] }]
            }
        }"#,
    )
    .unwrap();

    let ext_js = r##"
const vscode = require('vscode');

let progressCancelled = false;

function activate(context) {
  // Language config + status item
  context.subscriptions.push(
    vscode.languages.setLanguageConfiguration('customdsl', { comments: { lineComment: '//' } })
  );
  const statusItem = vscode.languages.createLanguageStatusItem('dsl.status', { language: 'customdsl' });
  statusItem.text = 'DSL Ready';
  statusItem.detail = 'v1';
  context.subscriptions.push(statusItem);

  // TreeView with updateMeta, reveal, and getParent
  const treeProvider = {
    getTreeItem(el) { return { id: el.id, label: el.label }; },
    getChildren(el) {
      if (!el) return [{ id: 'root', label: 'Root' }];
      if (el.id === 'root') return [{ id: 'child', label: 'Child' }];
      return [];
    },
    getParent(el) {
      if (el && el.id === 'child') return { id: 'root', label: 'Root' };
      return undefined;
    }
  };
  const tv = vscode.window.createTreeView('extras.tree', { treeDataProvider: treeProvider });
  tv.title = 'Extras Tree';
  tv.description = 'Live';
  tv.message = '2 nodes';
  tv.badge = { value: 2, tooltip: '2 items' };
  context.subscriptions.push(tv);

  // Custom FileSystemProvider implementing copy()
  const files = new Map();
  files.set('/src.txt', Buffer.from('copy-payload', 'utf8'));
  context.subscriptions.push(
    vscode.workspace.registerFileSystemProvider('memcopy', {
      onDidChangeFile: new vscode.EventEmitter().event,
      watch() { return new vscode.Disposable(() => {}); },
      stat(uri) {
        const buf = files.get(uri.path);
        if (!buf) throw vscode.FileSystemError.FileNotFound(uri);
        return { type: 1, ctime: 0, mtime: 0, size: buf.length };
      },
      readDirectory() { return []; },
      createDirectory() {},
      readFile(uri) {
        const buf = files.get(uri.path);
        if (!buf) throw vscode.FileSystemError.FileNotFound(uri);
        return new Uint8Array(buf);
      },
      writeFile(uri, content) { files.set(uri.path, Buffer.from(content)); },
      delete(uri) { files.delete(uri.path); },
      rename(oldUri, newUri) {
        const buf = files.get(oldUri.path);
        files.delete(oldUri.path);
        if (buf) files.set(newUri.path, buf);
      },
      copy(src, dst) {
        const buf = files.get(src.path);
        if (buf) files.set(dst.path, Buffer.from(buf));
      }
    })
  );

  context.subscriptions.push(
    vscode.commands.registerCommand('extras.runProgress', () => {
      return vscode.window.withProgress(
        { location: vscode.ProgressLocation.Notification, title: 'Indexing', cancellable: true },
        (progress, token) => new Promise((resolve) => {
          progress.report({ message: 'Step 1', increment: 50 });
          token.onCancellationRequested(() => {
            progressCancelled = true;
            resolve('cancelled-ok');
          });
          setTimeout(() => resolve('timeout'), 4000);
        })
      );
    })
  );

  context.subscriptions.push(
    vscode.commands.registerCommand('extras.checkApis', async (wsUri) => {
      const langs = await vscode.languages.getLanguages();
      await tv.reveal({ id: 'child', label: 'Child' }, { select: true, focus: false });

      // WorkspaceEdit fileOperations: create + rename
      const edit = new vscode.WorkspaceEdit();
      const createdUri = vscode.Uri.parse(wsUri + '/created.txt');
      const renamedUri = vscode.Uri.parse(wsUri + '/renamed.txt');
      edit.createFile(createdUri, { overwrite: true, contents: Buffer.from('hello-file-op') });
      edit.renameFile(createdUri, renamedUri, { overwrite: true });
      const applied = await vscode.workspace.applyEdit(edit);

      // Custom-scheme workspace.fs.copy
      await vscode.workspace.fs.copy(
        vscode.Uri.parse('memcopy:///src.txt'),
        vscode.Uri.parse('memcopy:///dst.txt'),
        { overwrite: true }
      );
      const copiedBytes = await vscode.workspace.fs.readFile(vscode.Uri.parse('memcopy:///dst.txt'));
      const copiedText = Buffer.from(copiedBytes).toString('utf8');

      return {
        hasCustomDsl: langs.includes('customdsl'),
        applied,
        copiedText,
        progressCancelled,
      };
    })
  );
}

module.exports = { activate };
"##;
    std::fs::write(ext_dir.join("extension.js"), ext_js).unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(Arc::new(RwLock::new(loader)))
            .with_fs_root(&ws_dir)
            .with_command_timeout(Duration::from_secs(5)),
    );

    let mut proc = NodeExtHostProcess::spawn(
        Arc::clone(&bridge),
        NodeExtHostConfig {
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .unwrap();
    bridge.push_initial_state();
    bridge.activate_extension("rustcode.extras-ext").await.unwrap();
    bridge.rpc_bridge.sync_incoming_notifications().await;

    // 1. Progress start + report + Rust-initiated cancelProgress -> JS CancellationToken fires!
    let bridge_bg = Arc::clone(&bridge);
    let progress_task = tokio::spawn(async move {
        bridge_bg
            .request_execute_command("extras.runProgress", vec![])
            .await
    });
    let mut progress_id = None;
    for _ in 0..40 {
        if let Some(p) = bridge.window_manager.active_progress().into_iter().next() {
            if p.percentage == Some(50.0) {
                progress_id = Some(p.id);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pid = progress_id.expect("expected active progress with 50% reported");
    assert!(bridge.window_manager.cancel_progress(&bridge.rpc_bridge, &pid));
    let prog_res = progress_task.await.unwrap().unwrap();
    assert_eq!(prog_res, json!("cancelled-ok"));

    // 2. Verify languageConfiguration, languageStatusItem, treeView.updateMeta, treeView.getParent
    assert_eq!(bridge.language_configurations().len(), 1);
    assert_eq!(bridge.language_status_items().len(), 1);
    assert_eq!(bridge.language_status_items()[0].text, "DSL Ready");

    let tv_meta = bridge.tree_view_meta("extras.tree").unwrap();
    assert_eq!(tv_meta.title.as_deref(), Some("Extras Tree"));
    assert_eq!(tv_meta.description.as_deref(), Some("Live"));
    assert_eq!(tv_meta.message.as_deref(), Some("2 nodes"));

    // Populate tree items first so JS tracks parent/child element ids, then call treeView.getParent
    let roots = bridge.request_tree_children("extras.tree", None).await;
    assert_eq!(roots.len(), 1);
    let children = bridge
        .request_tree_children("extras.tree", roots[0].id.as_deref())
        .await;
    assert_eq!(children.len(), 1);
    let parent_val = bridge
        .request_tree_get_parent("extras.tree", children[0].id.as_deref().unwrap())
        .await
        .unwrap();
    assert_eq!(parent_val["label"], json!("Root"));

    // 3. Verify languages.getLanguages, treeView.reveal, WorkspaceEdit fileOperations, and vfs.copy
    let ws_uri = rustcode_ext_host::storage::path_to_file_uri(&ws_dir);
    let check = bridge
        .request_execute_command("extras.checkApis", vec![json!(ws_uri)])
        .await
        .unwrap();
    assert_eq!(check["hasCustomDsl"], json!(true));
    assert_eq!(check["applied"], json!(true));
    assert_eq!(check["copiedText"], json!("copy-payload"));
    assert_eq!(check["progressCancelled"], json!(true));
    assert!(ws_dir.join("renamed.txt").is_file());
    assert!(!ws_dir.join("created.txt").exists());
    assert_eq!(bridge.take_pending_tree_reveals().len(), 1);

    // 4. Verify workspace.getConfigurationSnapshot RPC
    let snap = bridge
        .handle_rpc_message_result("workspace.getConfigurationSnapshot", json!({}))
        .await
        .unwrap();
    assert!(snap.get("config").is_some());
    assert!(snap.get("defaults").is_some());
    assert!(snap.get("globalConfig").is_some());
    assert!(snap.get("workspaceConfig").is_some());
    assert!(snap.get("folderConfigs").is_some());

    // 5. Verify direct Rust->JS vfs.copy over ExtHostVfsManager
    bridge
        .vfs_manager
        .request_copy(
            &bridge.rpc_bridge,
            "memcopy:///src.txt",
            "memcopy:///dst2.txt",
            true,
        )
        .await
        .unwrap();
    let bytes = bridge
        .vfs_manager
        .request_read_file(&bridge.rpc_bridge, "memcopy:///dst2.txt")
        .await
        .unwrap();
    assert_eq!(bytes, b"copy-payload");

    proc.shutdown_graceful(Duration::from_secs(2))
        .await
        .unwrap();
}

#[cfg(feature = "desktop")]
#[test]
fn test_m22_sqlite_memento_persistence_across_reopen() {
    let tmp = TempDirGuard(unique_temp_dir("sqlite_memento"));
    let db_path = tmp.0.join("state.db");

    {
        let mgr = ExtHostStorageManager::new()
            .with_sqlite_path(&db_path)
            .unwrap()
            .with_workspace_key("/ws/sqlite");
        mgr.handle_rpc_call(
            "storage.updateState",
            &json!({ "extensionId": "pub.sql", "scope": "global", "key": "token", "value": "abc" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "storage.updateState",
            &json!({ "extensionId": "pub.sql", "scope": "workspace", "key": "idx", "value": 99 }),
        )
        .unwrap();
    }

    let reopened = ExtHostStorageManager::new()
        .with_sqlite_path(&db_path)
        .unwrap()
        .with_workspace_key("/ws/sqlite");
    assert_eq!(
        reopened
            .handle_rpc_call(
                "storage.getState",
                &json!({ "extensionId": "pub.sql", "scope": "global" }),
            )
            .unwrap()["token"],
        json!("abc")
    );
    assert_eq!(
        reopened
            .handle_rpc_call(
                "storage.getState",
                &json!({ "extensionId": "pub.sql", "scope": "workspace" }),
            )
            .unwrap()["idx"],
        json!(99)
    );
}

