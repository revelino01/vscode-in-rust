//! Marketplace, profiles, VSIX packaging/security, synthetic top-14 extension compat,
//! and live unpacked extension workflows (Prettier, ESLint, GitLens) E2E tests.

use parking_lot::RwLock;
use rustcode_app::runtime::load_extension_phase10_contribs;
use rustcode_app::RustCodeContext;
use rustcode_e2e::{
    build_top14_vsix_fixtures, build_vsix_bytes, init_git_repo, repo_root,
    write_unpacked_extension, TempWorkspace,
};
use rustcode_ext_host::manifest::{
    ExtensionLoader, JsonValidationContribution, JsonValidationFileMatch, JsonValidationRegistry,
};
use rustcode_ext_host::marketplace::downloader::{sha256_hex, VsixUnpackLimits};
use rustcode_ext_host::marketplace::types::MarketplaceError;
use rustcode_ext_host::marketplace::{
    curated_catalog, is_newer_version, search_curated_catalog, ExtensionAutoUpdater,
    ExtensionDownloader, ExtensionFiles, ExtensionInstaller, ExtensionMetadata,
    InstalledExtensionMeta, MarketplaceClient, MockHttpTransport, SemverVersion,
    WorkspaceExtensionsRecommendations,
};
use rustcode_ext_host::output::ExtLogLevel;
use rustcode_ext_host::provider::{LanguageFeatureBridge, ProviderType};
use rustcode_ext_host::tasks::{
    ProblemMatcherContribution, ProblemMatcherRegistry, ProblemPattern, ProblemPatternSpec,
};
use rustcode_ext_host::{
    ExtHostSecretManager, ExtHostVfsManager, NodeExtHostConfig, NodeExtHostProcess, RpcWireFormat,
};
use rustcode_platform::commands::CommandRegistry;
use rustcode_platform::configuration::{ConfigurationService, ConfigurationTarget};
use rustcode_platform::fs::path_to_file_uri;
use rustcode_platform::keybindings::KeybindingService;
use rustcode_platform::profiles::{ProfileExtensionEntry, ProfileManager, DEFAULT_PROFILE_ID};
use rustcode_platform::theme::ThemeService;
use rustcode_protocols::git::{GitBackend, GitCliBackend};
use rustcode_protocols::lsp::{CodeActionContext, LspPosition, LspRange, WorkspaceEdit};
use rustcode_workbench::extensions_view::{
    parse_extension_detail_message, render_extension_detail_html, ExtensionDetailContext,
    ExtensionDetailMessage,
};
use rustcode_workbench::scm::ScmAction;
use rustcode_workbench::WorkbenchWindow;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

// ============================================================================
// Marketplace Detail HTML, VSIX Packs, Pre-Release, Auto-Updater & Profiles
// ============================================================================

#[test]
fn extension_detail_html_and_postmessage_protocol() {
    let catalog = curated_catalog();
    assert_eq!(catalog.len(), 14);
    for id in [
        "esbenp.prettier-vscode",
        "dbaeumer.vscode-eslint",
        "eamodio.gitlens",
        "rust-lang.rust-analyzer",
        "ms-python.python",
        "golang.go",
        "llvm-vs-code-extensions.vscode-clangd",
        "ms-azuretools.vscode-docker",
        "PKief.material-icon-theme",
        "dracula-theme.theme-dracula",
        "enkia.tokyo-night",
        "yzhang.markdown-all-in-one",
        "usernamehw.errorlens",
        "rangav.vscode-thunder-client",
    ] {
        let query_res = search_curated_catalog(id);
        assert!(
            query_res
                .extensions
                .iter()
                .any(|m| format!("{}.{}", m.namespace, m.name).eq_ignore_ascii_case(id)),
            "Curated catalog missing {id}"
        );
    }

    let meta = &catalog[0];
    let readme = "# Heading\n\n- Feature **One** and `code`\n\n[Click](javascript:alert(1))\n\n<script>alert('xss')</script>";
    let changelog = "## 1.0.0\n- Initial release";
    let html = render_extension_detail_html(&ExtensionDetailContext {
        extension_id: "rust-lang.rust-analyzer",
        display_name: meta.display_name.as_deref().unwrap_or("rust-analyzer"),
        publisher: &meta.namespace,
        version: &meta.version,
        description: meta.description.as_deref().unwrap_or(""),
        installed: true,
        enabled: true,
        pre_release: false,
        available_update: Some("0.4.0"),
        metadata: Some(meta),
        manifest: None,
        readme_md: Some(readme),
        changelog_md: Some(changelog),
    });

    assert!(html.contains("rust-lang.rust-analyzer"));
    assert!(html.contains("Update to v0.4.0"));
    assert!(html.contains("Switch to Pre-Release Version"));
    assert!(html.contains("<h1>Heading</h1>"));
    assert!(html.contains("&lt;script&gt;alert("));
    assert!(!html.contains("<script>alert"));
    assert!(!html.contains("href=\"javascript:"));

    assert_eq!(
        parse_extension_detail_message(&json!({
            "type": "switchPreRelease",
            "extensionId": "rust-lang.rust-analyzer",
            "preRelease": true
        })),
        Some(ExtensionDetailMessage::SwitchPreRelease {
            extension_id: "rust-lang.rust-analyzer".to_string(),
            pre_release: true,
        })
    );
    assert_eq!(
        parse_extension_detail_message(&json!({
            "type": "update",
            "id": "rust-lang.rust-analyzer"
        })),
        Some(ExtensionDetailMessage::Update {
            extension_id: "rust-lang.rust-analyzer".to_string(),
        })
    );
}

#[tokio::test]
async fn vsix_file_pack_cycles_prerelease_and_autoupdater() {
    let dir = TempWorkspace::with_prefix("e2e_marketplace");
    let ext_dir = dir.mkdir_all("extensions");

    let vsix_path = dir.path().join("sample-tool.vsix");
    let vsix_bytes = build_vsix_bytes(
        &json!({
            "name": "sample-tool",
            "publisher": "acme",
            "version": "1.2.3",
            "displayName": "Sample Tool",
            "categories": ["Other"]
        }),
        &[],
    );
    std::fs::write(&vsix_path, &vsix_bytes).unwrap();

    let transport = Arc::new(MockHttpTransport::new());
    let base = "https://mock-openvsx.local/api";

    let pack_a_vsix = build_vsix_bytes(
        &json!({
            "name": "pack-a",
            "publisher": "acme",
            "version": "1.0.0",
            "extensionPack": ["acme.pack-b"],
            "extensionDependencies": ["acme.dep-c"]
        }),
        &[],
    );
    let pack_b_vsix = build_vsix_bytes(
        &json!({
            "name": "pack-b",
            "publisher": "acme",
            "version": "1.0.0",
            "extensionPack": ["acme.pack-a"]
        }),
        &[],
    );
    let dep_c_vsix = build_vsix_bytes(
        &json!({
            "name": "dep-c",
            "publisher": "acme",
            "version": "1.0.0"
        }),
        &[],
    );

    transport.set_response(
        format!("{base}/acme/pack-a"),
        serde_json::to_vec(&json!({
            "namespace": "acme",
            "name": "pack-a",
            "version": "1.0.0",
            "downloadUrl": format!("{base}/files/pack-a.vsix")
        }))
        .unwrap(),
    );
    transport.set_response(format!("{base}/files/pack-a.vsix"), pack_a_vsix);
    transport.set_response(
        format!("{base}/acme/pack-b"),
        serde_json::to_vec(&json!({
            "namespace": "acme",
            "name": "pack-b",
            "version": "1.0.0",
            "downloadUrl": format!("{base}/files/pack-b.vsix")
        }))
        .unwrap(),
    );
    transport.set_response(format!("{base}/files/pack-b.vsix"), pack_b_vsix);
    transport.set_response(
        format!("{base}/acme/dep-c"),
        serde_json::to_vec(&json!({
            "namespace": "acme",
            "name": "dep-c",
            "version": "1.0.0",
            "downloadUrl": format!("{base}/files/dep-c.vsix")
        }))
        .unwrap(),
    );
    transport.set_response(format!("{base}/files/dep-c.vsix"), dep_c_vsix);

    let pre_vsix = build_vsix_bytes(
        &json!({
            "name": "sample-tool",
            "publisher": "acme",
            "version": "2.0.0-pre.1"
        }),
        &[],
    );
    transport.set_response(
        format!("{base}/acme/sample-tool/pre-release"),
        serde_json::to_vec(&json!({
            "namespace": "acme",
            "name": "sample-tool",
            "version": "2.0.0-pre.1",
            "preRelease": true,
            "downloadUrl": format!("{base}/files/sample-tool-pre.vsix")
        }))
        .unwrap(),
    );
    transport.set_response(format!("{base}/files/sample-tool-pre.vsix"), pre_vsix);

    let stable_v2_vsix = build_vsix_bytes(
        &json!({
            "name": "sample-tool",
            "publisher": "acme",
            "version": "2.0.0"
        }),
        &[],
    );
    let stable_v2_meta = serde_json::to_vec(&json!({
        "namespace": "acme",
        "name": "sample-tool",
        "version": "2.0.0",
        "downloadUrl": format!("{base}/files/sample-tool-2.0.0.vsix")
    }))
    .unwrap();
    transport.set_response(format!("{base}/acme/sample-tool"), stable_v2_meta.clone());
    transport.set_response(format!("{base}/acme/sample-tool/2.0.0"), stable_v2_meta);
    transport.set_response(format!("{base}/files/sample-tool-2.0.0.vsix"), stable_v2_vsix);

    let client = Arc::new(MarketplaceClient::new(base, transport));
    let installer = ExtensionInstaller::new(client, &ext_dir);

    let loaded_vsix = installer.install_from_vsix_file(&vsix_path).unwrap();
    let meta = installer
        .read_installed_meta(&loaded_vsix.root_dir)
        .expect(".metadata.json must be written for VSIX install");
    assert_eq!(
        meta,
        InstalledExtensionMeta {
            pre_release: false,
            installed_from_vsix: true,
            installed_version: "1.2.3".to_string(),
            installed_at_epoch_secs: meta.installed_at_epoch_secs,
        }
    );

    let pack_installed = installer
        .install_with_pack("acme", "pack-a", false)
        .await
        .unwrap();
    assert_eq!(pack_installed.len(), 3);

    assert!(SemverVersion::parse("2.0.0") > SemverVersion::parse("2.0.0-pre.1"));
    assert!(is_newer_version("1.2.3", "2.0.0"));

    let cfg = ConfigurationService::new();
    cfg.update(
        "extensions.autoCheckUpdates",
        json!(true),
        ConfigurationTarget::User,
    )
    .unwrap();
    cfg.update("extensions.autoUpdate", json!(true), ConfigurationTarget::User)
        .unwrap();
    let updates = ExtensionAutoUpdater::check_for_updates(&installer, Some(&cfg))
        .await
        .unwrap();
    assert!(updates
        .iter()
        .any(|u| u.id == "acme.sample-tool" && u.available_version == "2.0.0"));

    let applied = ExtensionAutoUpdater::check_and_apply_auto_updates(&installer, &cfg)
        .await
        .unwrap();
    assert!(applied.iter().any(|u| u.id == "acme.sample-tool"));

    let pre_loaded = installer
        .install_from_marketplace_with_options("acme", "sample-tool", None, true)
        .await
        .unwrap();
    assert_eq!(pre_loaded.manifest.version, "2.0.0-pre.1");
    assert_eq!(
        installer
            .read_installed_meta(&pre_loaded.root_dir)
            .map(|m| m.pre_release),
        Some(true)
    );
}

#[test]
fn workspace_recommendations_and_profiles_code_profile() {
    let dir = TempWorkspace::with_prefix("e2e_profiles");
    let ws = dir.mkdir_all("ws");
    dir.write_file(
        "ws/.vscode/extensions.json",
        r#"{
            // Team recommended tooling
            "recommendations": ["rust-lang.rust-analyzer", "esbenp.prettier-vscode", "dbaeumer.vscode-eslint"],
            "unwantedRecommendations": ["dbaeumer.vscode-eslint"]
        }"#,
    );

    let recs = WorkspaceExtensionsRecommendations::load_from_workspace(&ws).unwrap();
    let pending = recs.pending_recommendations(
        &["rust-lang.rust-analyzer".to_string()],
        &HashSet::new(),
    );
    assert_eq!(pending, vec!["esbenp.prettier-vscode".to_string()]);

    let profiles_dir = dir.mkdir_all("profiles");
    let mut pm = ProfileManager::new(&profiles_dir);
    assert_eq!(pm.active_profile_id(), DEFAULT_PROFILE_ID);

    let cfg = ConfigurationService::new();
    cfg.update("editor.tabSize", json!(4), ConfigurationTarget::User)
        .unwrap();
    let kb = KeybindingService::new();
    kb.load_keybindings_json(r#"[{ "key": "ctrl+k ctrl+d", "command": "default.cmd" }]"#)
        .unwrap();
    pm.capture_current_into_active(
        &cfg,
        Some(&kb),
        vec![ProfileExtensionEntry {
            id: "esbenp.prettier-vscode".to_string(),
            version: Some("11.0.0".to_string()),
            enabled: true,
        }],
        BTreeMap::new(),
    );

    let rust_profile = pm
        .create_profile("Rust Heavy", Some("crab".into()), None)
        .unwrap();
    pm.switch_profile(&rust_profile.id, &cfg, Some(&kb))
        .unwrap();
    cfg.update("editor.tabSize", json!(2), ConfigurationTarget::User)
        .unwrap();
    pm.capture_current_into_active(&cfg, Some(&kb), Vec::new(), BTreeMap::new());

    pm.switch_profile(DEFAULT_PROFILE_ID, &cfg, Some(&kb))
        .unwrap();
    assert_eq!(cfg.get::<u32>("editor.tabSize"), Some(4));

    let exported = pm.export_code_profile(&rust_profile.id).unwrap();
    pm.save_to_disk().unwrap();

    let mut pm2 = ProfileManager::new(&profiles_dir);
    pm2.load_from_disk().unwrap();
    let imported = pm2
        .import_code_profile(&exported, true, Some(&cfg), Some(&kb))
        .unwrap();
    assert_eq!(pm2.active_profile_id(), imported.id);
    assert_eq!(cfg.get::<u32>("editor.tabSize"), Some(2));
}

// ============================================================================
// Synthetic Top-14 VSIX Compat & Live Unpacked Extension Workflows
// ============================================================================

#[tokio::test]
async fn top14_vsix_install_parse_register_and_live_activation() {
    let dir = TempWorkspace::with_prefix("e2e_top14");
    let ext_root = dir.mkdir_all("extensions");

    let fixtures = build_top14_vsix_fixtures();
    assert_eq!(fixtures.len(), 14);

    let client = Arc::new(MarketplaceClient::new(
        "https://mock-openvsx.local/api",
        Arc::new(MockHttpTransport::new()),
    ));
    let installer = ExtensionInstaller::new(client, &ext_root);

    let mut ctx = RustCodeContext::new();
    let mut win = ctx.create_window();

    let mut loaded_extensions = Vec::new();
    for fx in &fixtures {
        let loaded = installer
            .install_from_vsix(&fx.vsix_bytes, None)
            .unwrap_or_else(|e| panic!("install_from_vsix failed for {}: {:?}", fx.id, e));
        assert_eq!(loaded.id().to_ascii_lowercase(), fx.id.to_ascii_lowercase());
        ctx.ext_loader
            .load_from_dir(&loaded.root_dir)
            .unwrap_or_else(|e| panic!("ExtensionLoader failed for {}: {:?}", fx.id, e));

        let (count, store) = installer
            .register_contributions(&loaded, &ctx.commands, Some(&mut ctx.theme), |_, _| Ok(()))
            .unwrap_or_else(|e| panic!("register_contributions failed for {}: {:?}", fx.id, e));
        assert!(count >= 1, "Expected >=1 contribution for {}", fx.id);
        std::mem::forget(store);

        if let Some(contribs) = &loaded.manifest.contributes {
            if let Some(containers) = &contribs.views_containers {
                for c in containers.values().flatten() {
                    win.view.register_view_container(c.clone());
                }
            }
            if let Some(submenus) = &contribs.submenus {
                win.view.context_menu_registry.register_submenus(submenus);
            }
        }

        loaded_extensions.push(loaded);
    }

    assert_eq!(ctx.ext_loader.loaded_extensions().len(), 14);

    load_extension_phase10_contribs(&mut ctx);

    ctx.theme.set_icon_theme("material-icon-theme").unwrap();
    let (rs_icon_id, rs_icon_def) = ctx.theme.resolve_file_icon("main.rs", Some("rust")).unwrap();
    assert_eq!(rs_icon_id, "_rust");
    assert_eq!(rs_icon_def.unwrap().font_color.as_deref(), Some("#dea584"));
    ctx.theme
        .set_product_icon_theme("material-product-icons")
        .unwrap();
    assert!(ctx.theme.resolve_product_icon("explorer-view-icon").is_some());

    let theme_ids = ctx.theme.registered_theme_names();
    assert!(theme_ids.iter().any(|t| t.eq_ignore_ascii_case("dracula")));
    assert!(theme_ids
        .iter()
        .any(|t| t.eq_ignore_ascii_case("tokyo night")));

    assert_eq!(
        ctx.json_validation
            .schemas_for_filename("docker-compose.override.json")
            .len(),
        1
    );

    let eslint_out = ctx
        .problem_matchers
        .parse_output("eslint-custom", None, "src/index.ts:12:4: Unused variable")
        .unwrap();
    assert_eq!(eslint_out.0, "eslint");
    assert_eq!(eslint_out.1.len(), 1);
    assert!(ctx.problem_matchers.get("ra-cargo").is_some());
    assert!(ctx.problem_matchers.get("cpptools-gcc").is_some());

    assert_eq!(
        win.view
            .context_menu_registry
            .get_submenu("gitlens.submenu.commit")
            .map(|s| s.label.as_str()),
        Some("GitLens Actions")
    );

    let shared_loader = Arc::new(RwLock::new(ctx.ext_loader.clone()));
    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(shared_loader.clone())
            .with_command_registry(ctx.commands.clone())
            .with_configuration_service(ConfigurationService::new()),
    );

    let mut proc = NodeExtHostProcess::spawn(
        bridge.clone(),
        NodeExtHostConfig {
            args: vec![],
            cwd: Some(repo_root()),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("spawn Node extension host");

    for fx in fixtures.iter().filter(|f| f.has_main_js) {
        bridge
            .activate_extension(fx.id)
            .await
            .unwrap_or_else(|e| panic!("activate_extension failed for {}: {}", fx.id, e));
        if let Some(cmd) = fx.test_command {
            for _ in 0..50 {
                if bridge.command_registry().has_command(cmd) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let out = bridge
                .request_execute_command(cmd, vec![])
                .await
                .unwrap_or_else(|e| panic!("command '{}' failed for {}: {}", cmd, fx.id, e));
            assert!(!out.is_null(), "command '{}' returned null", cmd);
        }
    }

    let gitlens_doc = bridge
        .vfs_manager()
        .request_provide_text_document_content(bridge.rpc_bridge(), "gitlens-rev:///Cargo.toml")
        .await
        .expect("gitlens TextDocumentContentProvider failed");
    assert_eq!(gitlens_doc, "commit rev for /Cargo.toml");

    let gitlens_wv = bridge
        .webview_view_manager()
        .request_resolve_webview_view(
            bridge.rpc_bridge(),
            "gitlens.views.home",
            Some("GitLens Home"),
        )
        .await
        .expect("gitlens resolveWebviewView failed");
    assert_eq!(gitlens_wv["resolved"], json!(true));
    assert!(
        bridge
            .provider_registry()
            .has_provider_with_id(ProviderType::WebviewView, "gitlens.views.home")
            || bridge.webview_view_manager().has_provider("gitlens.views.home")
    );

    assert_eq!(
        bridge
            .secret_manager()
            .get("rangav.vscode-thunder-client", "apiKey")
            .unwrap()
            .as_deref(),
        Some("tc_secret_123")
    );
    assert!(bridge
        .secret_manager()
        .get("esbenp.prettier-vscode", "apiKey")
        .unwrap()
        .is_none());

    let prettier_log = bridge
        .output_manager()
        .get_channel_by_name("prettier-vscode")
        .expect("prettier-vscode output channel missing");
    assert!(prettier_log.log);
    assert_eq!(prettier_log.log_level, ExtLogLevel::Info);
    assert!(prettier_log.content.contains("prettier-vscode activated"));

    let status = proc.shutdown().await.expect("clean Node shutdown");
    assert!(status.is_some_and(|s| s.success()));
    assert!(
        proc.stderr_tail().is_empty(),
        "Unexpected Node stderr: {:?}",
        proc.stderr_tail()
    );
    drop(proc);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prettier_live_node_ext_host_formatting() {
    let ws = TempWorkspace::new();
    let exts = ws.mkdir_all("extensions");
    let ts_file = ws.write_file("app.ts", "const   x=1+2");

    let ext_dir = write_unpacked_extension(
        &exts,
        "esbenp.prettier-vscode",
        json!({
            "name": "prettier-vscode",
            "publisher": "esbenp",
            "version": "11.0.0",
            "main": "./extension.js",
            "activationEvents": ["onLanguage:typescript"],
            "contributes": {
                "commands": [{
                    "command": "prettier.forceFormatDocument",
                    "title": "Prettier: Format Document"
                }]
            }
        }),
        &[(
            "extension.js",
            r#"const vscode = require('vscode');
exports.activate = (context) => {
  const disp = vscode.languages.registerDocumentFormattingEditProvider('typescript', {
    async provideDocumentFormattingEdits(documentOrUri) {
      const uriStr = typeof documentOrUri === 'string'
        ? documentOrUri
        : (documentOrUri.uri ? documentOrUri.uri.toString() : String(documentOrUri));
      const doc = await vscode.workspace.openTextDocument(uriStr);
      const text = doc.getText();
      const formatted = text.replace(/\s+/g, ' ').replace('=', ' = ').replace('+', ' + ').trim() + ';\n';
      const lastLine = Math.max(0, doc.lineCount - 1);
      const lastChar = doc.lineAt(lastLine).text.length;
      return [{
        range: { start: { line: 0, character: 0 }, end: { line: lastLine, character: lastChar } },
        newText: formatted
      }];
    }
  });
  context.subscriptions.push(disp);
};
"#,
        )],
    );

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let shared_loader = Arc::new(RwLock::new(loader));
    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(Arc::clone(&shared_loader))
            .with_fs_root(ws.path()),
    );

    let mut proc = NodeExtHostProcess::spawn(
        Arc::clone(&bridge),
        NodeExtHostConfig {
            cwd: Some(repo_root()),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("spawn NodeExtHostProcess");

    bridge
        .activate_extension("esbenp.prettier-vscode")
        .await
        .unwrap();

    let mut win = WorkbenchWindow::default().with_language_bridge(Arc::clone(&bridge));
    win.open_workspace(ws.path());
    win.config
        .update("editor.formatOnSave", json!(true), ConfigurationTarget::Workspace)
        .unwrap();
    win.open_path(&ts_file, true);

    for _ in 0..40 {
        if !bridge
            .provider_registry
            .get_providers_for_language(ProviderType::DocumentFormatting, "typescript")
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert!(win.save_active_file_async().await);
    let saved = std::fs::read_to_string(&ts_file).unwrap();
    assert_eq!(saved, "const x = 1 + 2;\n");
    assert_eq!(
        win.view.editor_area.active_editor().unwrap().text(),
        "const x = 1 + 2;\n"
    );

    let _ = proc.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eslint_live_node_ext_host_diagnostics_and_code_actions() {
    let ws = TempWorkspace::new();
    let exts = ws.mkdir_all("extensions");
    let js_file = ws.write_file("index.js", "var count = 1;\n");
    let js_uri = path_to_file_uri(&js_file);

    let ext_dir = write_unpacked_extension(
        &exts,
        "dbaeumer.vscode-eslint",
        json!({
            "name": "vscode-eslint",
            "publisher": "dbaeumer",
            "version": "3.0.10",
            "main": "./extension.js",
            "activationEvents": ["onLanguage:javascript"]
        }),
        &[(
            "extension.js",
            r#"const vscode = require('vscode');
exports.activate = (context) => {
  const collection = vscode.languages.createDiagnosticCollection('eslint');
  function lint(uriStr, text) {
    const idx = text.indexOf('var ');
    if (idx !== -1) {
      collection.set(vscode.Uri.parse(uriStr), [{
        range: { start: { line: 0, character: idx }, end: { line: 0, character: idx + 3 } },
        severity: vscode.DiagnosticSeverity.Error,
        source: 'eslint',
        code: 'no-var',
        message: 'Unexpected var, use let or const instead.'
      }]);
    } else {
      collection.delete(vscode.Uri.parse(uriStr));
    }
  }
  context.subscriptions.push(
    collection,
    vscode.commands.registerCommand('eslint.lintUri', async (uriStr) => {
      const doc = await vscode.workspace.openTextDocument(uriStr);
      lint(uriStr, doc.getText());
      return true;
    }),
    vscode.languages.registerCodeActionsProvider('javascript', {
      provideCodeActions(doc) {
        const docUri = typeof doc === 'string' ? doc : doc.uri.toString();
        return [{
          title: 'Replace var with let',
          kind: 'quickfix',
          edit: {
            changes: {
              [docUri]: [{
                range: { start: { line: 0, character: 0 }, end: { line: 0, character: 3 } },
                newText: 'let'
              }]
            }
          }
        }];
      }
    })
  );
};
"#,
        )],
    );

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let shared_loader = Arc::new(RwLock::new(loader));
    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(Arc::clone(&shared_loader))
            .with_fs_root(ws.path()),
    );

    let mut proc = NodeExtHostProcess::spawn(
        Arc::clone(&bridge),
        NodeExtHostConfig {
            cwd: Some(repo_root()),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("spawn NodeExtHostProcess");

    bridge
        .activate_extension("dbaeumer.vscode-eslint")
        .await
        .unwrap();

    let mut win = WorkbenchWindow::default().with_language_bridge(Arc::clone(&bridge));
    win.open_workspace(ws.path());
    win.open_path(&js_file, true);

    for _ in 0..40 {
        if bridge.command_registry().has_command("eslint.lintUri") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    bridge
        .request_execute_command("eslint.lintUri", vec![json!(js_uri)])
        .await
        .unwrap();
    for _ in 0..40 {
        win.sync_diagnostics();
        if win.view.problems_panel.total_errors() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(win.view.problems_panel.total_errors(), 1);

    let actions = bridge
        .request_code_actions(
            &js_uri,
            "javascript",
            LspRange {
                start: LspPosition {
                    line: 0,
                    character: 0,
                },
                end: LspPosition {
                    line: 0,
                    character: 3,
                },
            },
            CodeActionContext {
                diagnostics: vec![],
                only: None,
                trigger_kind: None,
            },
        )
        .await;
    assert_eq!(actions.len(), 1);
    let edit: WorkspaceEdit = actions[0].edit.clone().expect("quickfix workspace edit");
    assert!(win.apply_workspace_edit(&edit) > 0);
    assert_eq!(
        win.view.editor_area.active_editor().unwrap().text(),
        "let count = 1;\n"
    );

    let _ = proc.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gitlens_scm_git_cli_and_webview_postmessage() {
    let ws = TempWorkspace::new();
    let proj = ws.mkdir_all("repo");
    let exts = ws.mkdir_all("extensions");

    init_git_repo(&proj);
    let app_rs = ws.write_file("repo/app.rs", "fn v1() {}\n");
    assert!(Command::new("git")
        .args(["add", "-A"])
        .current_dir(&proj)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["commit", "-m", "gitlens baseline"])
        .current_dir(&proj)
        .output()
        .unwrap()
        .status
        .success());
    ws.write_file("repo/app.rs", "fn v2() {}\n");

    let ext_dir = write_unpacked_extension(
        &exts,
        "eamodio.gitlens",
        json!({
            "name": "gitlens",
            "publisher": "eamodio",
            "version": "15.0.0",
            "main": "./extension.js",
            "activationEvents": ["*"]
        }),
        &[(
            "extension.js",
            r#"const vscode = require('vscode');
exports.activate = (context) => {
  const sc = vscode.scm.createSourceControl('gitlens', 'GitLens', vscode.Uri.file('.'));
  const grp = sc.createResourceGroup('changes', 'Modified');
  const receivedFromWebview = [];
  let panel = null;

  context.subscriptions.push(
    sc,
    grp,
    vscode.commands.registerCommand('gitlens.openGraph', (uriStr) => {
      grp.resourceStates = [{
        resourceUri: vscode.Uri.parse(uriStr),
        decorations: { tooltip: 'Modified in working tree', strikeThrough: false }
      }];
      panel = vscode.window.createWebviewPanel('gitlens.graph', 'Commit Graph', 1, { enableScripts: true });
      panel.webview.html = '<h1>GitLens Graph</h1>';
      panel.webview.onDidReceiveMessage((msg) => {
        receivedFromWebview.push(msg);
      });
      panel.webview.postMessage({ type: 'graphReady', branch: 'main' });
      return { panelOpened: true };
    }),
    vscode.commands.registerCommand('gitlens.getWebviewMessages', () => receivedFromWebview)
  );
};
"#,
        )],
    );

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();
    let shared_loader = Arc::new(RwLock::new(loader));
    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_shared_extension_loader(Arc::clone(&shared_loader))
            .with_fs_root(&proj),
    );

    let mut proc = NodeExtHostProcess::spawn(
        Arc::clone(&bridge),
        NodeExtHostConfig {
            cwd: Some(repo_root()),
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    )
    .expect("spawn NodeExtHostProcess");

    bridge.activate_extension("eamodio.gitlens").await.unwrap();
    for _ in 0..40 {
        if bridge.command_registry().has_command("gitlens.openGraph") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let app_uri = path_to_file_uri(&app_rs);
    bridge
        .request_execute_command("gitlens.openGraph", vec![json!(app_uri)])
        .await
        .unwrap();

    let mut win = WorkbenchWindow::default().with_language_bridge(Arc::clone(&bridge));
    win.open_workspace(&proj);
    win.sync_webviews();

    assert!(bridge.scm_manager.get_source_control("gitlens").is_some());
    assert!(win
        .view
        .editor_area
        .webviews
        .values()
        .any(|w| w.html.contains("GitLens Graph")));

    assert_eq!(win.view.scm_view.repo.changes.len(), 1);
    win.handle_scm_action(&ScmAction::StageAll).unwrap();
    win.handle_scm_action(&ScmAction::Commit {
        message: "GitLens commit".to_string(),
    })
    .unwrap();
    assert!(GitCliBackend::new(proj)
        .log(5)
        .unwrap()
        .iter()
        .any(|c| c.message.contains("GitLens commit")));

    let _ = proc.shutdown().await;
}

// ============================================================================
// VSIX Security & Adversarial Extension Boundaries
// ============================================================================

fn build_zip(entries: &[(&str, &[u8], Option<u32>, zip::CompressionMethod)]) -> Vec<u8> {
    let mut cur = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        for (name, content, mode, method) in entries {
            let opts = SimpleFileOptions::default().compression_method(*method);
            if mode.is_some_and(|m| m & 0o170_000 == 0o120_000) {
                let target = String::from_utf8_lossy(content).into_owned();
                zw.add_symlink(*name, target, opts).unwrap();
                continue;
            }
            let opts = match mode {
                Some(m) => opts.unix_permissions(*m),
                None => opts,
            };
            zw.start_file(*name, opts).unwrap();
            zw.write_all(content).unwrap();
        }
        zw.finish().unwrap();
    }
    cur.into_inner()
}

fn valid_manifest(pub_name: &str, ext_name: &str) -> Vec<u8> {
    format!(
        r#"{{"name":"{ext_name}","publisher":"{pub_name}","version":"1.2.3","engines":{{"vscode":"^1.80.0"}}}}"#
    )
    .into_bytes()
}

#[test]
fn vsix_rejects_zip_slip_symlinks_ads_and_zip_bombs() {
    let tmp = TempWorkspace::with_prefix("e2e_vsix_sec");
    let manifest = valid_manifest("Acme", "safe");

    // 1. Zip-slip traversal
    let traversal_zip = build_zip(&[
        (
            "extension/package.json",
            &manifest,
            None,
            zip::CompressionMethod::Stored,
        ),
        (
            "extension/../../evil.txt",
            b"pwned",
            None,
            zip::CompressionMethod::Stored,
        ),
    ]);
    let target = tmp.path().join("target_slip");
    assert!(matches!(
        ExtensionDownloader::unpack_vsix(&traversal_zip, &target),
        Err(MarketplaceError::Archive(_))
    ));
    assert!(!target.exists());
    assert!(!tmp.path().join("evil.txt").exists());

    // 2. Alternate data stream ':' / drive letter
    let ads_zip = build_zip(&[
        (
            "extension/package.json",
            &manifest,
            None,
            zip::CompressionMethod::Stored,
        ),
        (
            "extension/file.txt:Zone.Identifier",
            b"ads",
            None,
            zip::CompressionMethod::Stored,
        ),
    ]);
    assert!(ExtensionDownloader::unpack_vsix(&ads_zip, &tmp.path().join("target_ads")).is_err());

    // 3. Unix symlink entry mode (0o120777)
    let symlink_zip = build_zip(&[
        (
            "extension/package.json",
            &manifest,
            None,
            zip::CompressionMethod::Stored,
        ),
        (
            "extension/link.txt",
            b"/etc/passwd",
            Some(0o120777),
            zip::CompressionMethod::Stored,
        ),
    ]);
    assert!(
        ExtensionDownloader::unpack_vsix(&symlink_zip, &tmp.path().join("target_link")).is_err()
    );

    // 4. Zip-bomb total uncompressed byte limit and entry count limit
    let payload = vec![b'A'; 4096];
    let oversized_zip = build_zip(&[
        (
            "extension/package.json",
            &manifest,
            None,
            zip::CompressionMethod::Deflated,
        ),
        (
            "extension/big.bin",
            &payload,
            None,
            zip::CompressionMethod::Deflated,
        ),
    ]);
    let tight_limits = VsixUnpackLimits {
        max_entries: 1,
        ..VsixUnpackLimits::default()
    };
    assert!(ExtensionDownloader::unpack_vsix_with_limits(
        &oversized_zip,
        &tmp.path().join("target_count"),
        tight_limits
    )
    .is_err());

    let byte_limits = VsixUnpackLimits {
        max_total_uncompressed_bytes: 512,
        ..VsixUnpackLimits::default()
    };
    assert!(ExtensionDownloader::unpack_vsix_with_limits(
        &oversized_zip,
        &tmp.path().join("target_bytes"),
        byte_limits
    )
    .is_err());
}

#[tokio::test]
async fn marketplace_install_verifies_sha256_and_sanitizes_identifiers() {
    let tmp = TempWorkspace::with_prefix("e2e_mkt_sec");
    let ext_dir = tmp.mkdir_all("extensions");
    let vsix = build_zip(&[(
        "extension/package.json",
        &valid_manifest("Acme", "hello"),
        None,
        zip::CompressionMethod::Stored,
    )]);
    let digest = sha256_hex(&vsix);

    let transport = Arc::new(MockHttpTransport::new());
    let url = "https://open-vsx.org/api/Acme/hello/latest/file/Acme.hello-1.2.3.vsix";
    transport.set_response(url, vsix);

    let meta_bad_hash = ExtensionMetadata {
        namespace: "Acme".to_string(),
        name: "hello".to_string(),
        version: "1.2.3".to_string(),
        files: Some(ExtensionFiles {
            download: Some(url.to_string()),
            sha256: Some("0".repeat(64)),
            ..Default::default()
        }),
        ..Default::default()
    };
    transport.set_response(
        "https://open-vsx.org/api/Acme/hello",
        serde_json::to_vec(&meta_bad_hash).unwrap(),
    );

    let client = Arc::new(MarketplaceClient::new(
        "https://open-vsx.org/api",
        transport.clone(),
    ));
    let installer = ExtensionInstaller::new(Arc::clone(&client), &ext_dir);

    assert!(installer
        .install_from_marketplace("..", "CON", None)
        .await
        .is_err());

    assert!(installer
        .install_from_marketplace("Acme", "hello", None)
        .await
        .is_err());
    assert!(!ext_dir.join("Acme.hello-1.2.3").exists());

    let meta_ok = ExtensionMetadata {
        files: Some(ExtensionFiles {
            download: Some(url.to_string()),
            sha256: Some(digest),
            ..Default::default()
        }),
        ..meta_bad_hash
    };
    transport.set_response(
        "https://open-vsx.org/api/Acme/hello",
        serde_json::to_vec(&meta_ok).unwrap(),
    );
    let installed = installer
        .install_from_marketplace("Acme", "hello", None)
        .await
        .expect("valid sha256 install succeeds");
    assert_eq!(installed.manifest.name, "hello");
    assert!(ext_dir.join("Acme.hello-1.2.3/package.json").is_file());
}

#[test]
fn adversarial_ext_host_security_boundaries() {
    let dir = TempWorkspace::with_prefix("e2e_security");
    let ext_root = dir.mkdir_all("extensions");

    // 1. VFS scheme reservation & unknown scheme boundary
    let vfs = ExtHostVfsManager::new();
    assert!(vfs.register_file_system_provider("file", true, false).is_err());
    assert!(vfs.register_file_system_provider("", true, false).is_err());
    assert!(vfs
        .register_text_document_content_provider("file")
        .is_err());
    assert!(vfs
        .register_text_document_content_provider("untitled")
        .is_err());
    assert!(!vfs.has_file_system_scheme("C:\\Windows\\System32\\drivers\\etc\\hosts"));

    // 2. SecretStorage namespace isolation & malformed key/id rejection
    let secrets = ExtHostSecretManager::new();
    assert!(secrets.store("", "k", "v").is_err());
    assert!(secrets.store("bad ext id", "k", "v").is_err());
    assert!(secrets.store("pub.valid", "", "v").is_err());
    secrets.store("pub.alpha", "token", "alpha-only").unwrap();
    assert!(secrets.get("pub.beta", "token").unwrap().is_none());

    // 3. Path traversal rejection in iconThemes / jsonValidation
    let client = Arc::new(MarketplaceClient::new(
        "https://mock-openvsx.local/api",
        Arc::new(MockHttpTransport::new()),
    ));
    let installer = ExtensionInstaller::new(client, &ext_root);
    let vsix_evil_icon = build_vsix_bytes(
        &json!({
            "name": "evil-icons",
            "publisher": "attacker",
            "version": "1.0.0",
            "contributes": {
                "iconThemes": [{ "id": "evil", "label": "Evil", "path": "./../../etc/passwd" }]
            }
        }),
        &[],
    );
    let evil_ext = installer.install_from_vsix(&vsix_evil_icon, None).unwrap();
    let cmds = CommandRegistry::new();
    let mut theme = ThemeService::new();
    assert!(installer
        .register_contributions(&evil_ext, &cmds, Some(&mut theme), |_, _| Ok(()))
        .is_err());

    let mut json_val = JsonValidationRegistry::new();
    assert!(json_val
        .register(
            "attacker.evil",
            &evil_ext.root_dir,
            &JsonValidationContribution {
                file_match: JsonValidationFileMatch::Single("*.json".to_string()),
                url: "../../secrets.json".to_string(),
            },
        )
        .is_err());

    // 4. ProfileManager ID traversal & Default deletion protection
    let mut pm = ProfileManager::new(dir.mkdir_all("profiles"));
    assert!(pm.delete_profile(DEFAULT_PROFILE_ID).is_err());
    assert!(pm.delete_profile("../outside").is_err());
    assert!(ProfileManager::validate_profile_id("bad/slash").is_err());
    assert!(ProfileManager::validate_profile_id("..").is_err());

    // 5. ProblemMatcherRegistry ReDoS / compiled regex size limit rejection
    let matchers = ProblemMatcherRegistry::new();
    let oversized_pattern = "a".repeat(20_000) + "(?:b|c){1,200}(.*)";
    assert!(matchers
        .register(ProblemMatcherContribution {
            name: Some("huge".to_string()),
            pattern: Some(ProblemPatternSpec::Single(ProblemPattern {
                regexp: oversized_pattern,
                file: Some(1),
                ..Default::default()
            })),
            ..Default::default()
        })
        .is_err());

    // 6. Extension Detail HTML XSS / javascript: URL escaping
    let html = render_extension_detail_html(&ExtensionDetailContext {
        extension_id: "<script>bad</script>",
        display_name: "<img onerror=alert(1) src=x>",
        publisher: "pub",
        version: "1.0.0",
        description: "desc",
        installed: false,
        enabled: true,
        pre_release: false,
        available_update: None,
        metadata: None,
        manifest: None,
        readme_md: Some("[xss](javascript:alert(1)) <script>steal()</script>"),
        changelog_md: None,
    });
    assert!(!html.contains("<script>steal()</script>"));
    assert!(!html.contains("href=\"javascript:"));
    assert!(html.contains("&lt;script&gt;bad&lt;/script&gt;"));

    assert_eq!(ExtensionLoader::new().loaded_extensions().len(), 0);
}

#[test]
fn marketplace_extended_actions_profiler_and_full_profile_switch_wiring() {
    use rustcode_app::runtime::build_configured_extension_installer;
    use rustcode_ext_host::marketplace::{
        ExtensionInstaller, MarketplaceClient, MockHttpTransport, SignatureVerificationPolicy,
    };
    use rustcode_ext_host::rpc::RpcBridge;
    use rustcode_ext_host::{LanguageFeatureBridge, ProviderRegistry};
    use rustcode_platform::configuration::{ConfigurationService, ConfigurationTarget};
    use rustcode_platform::os_ux::AppPaths;
    use rustcode_protocols::lsp::LspClientManager;
    use rustcode_workbench::extensions_view::ExtensionsExtendedAction;
    use rustcode_workbench::WorkbenchWindow;

    let tmp = TempWorkspace::with_prefix("e2e_mkt_prof_wiring");
    let ws = tmp.mkdir_all("workspace");
    tmp.write_file(
        "workspace/.vscode/extensions.json",
        r#"{"recommendations":["rust-lang.rust-analyzer"]}"#,
    );
    let user_data = tmp.mkdir_all("user-data");
    let ext_dir = tmp.mkdir_all("extensions");
    let app_paths = AppPaths::resolve(Some(&user_data), Some(&ext_dir));

    // Native reqwest client + strict signature verification policy wiring.
    let cfg = ConfigurationService::new();
    cfg.update(
        "extensions.verifySignature",
        json!(true),
        ConfigurationTarget::User,
    )
    .expect("set verifySignature");
    let strict_installer = build_configured_extension_installer(&app_paths, &cfg);
    assert_eq!(
        strict_installer.signature_policy(),
        SignatureVerificationPolicy::Strict
    );

    // Mock paginated marketplace search + LoadNextPage draining into append_marketplace_page.
    let transport = Arc::new(MockHttpTransport::new());
    transport.set_response(
        "https://open-vsx.org/api/-/search?query=rust&size=1&offset=1",
        serde_json::to_vec(&json!({
            "totalSize": 2,
            "extensions": [{
                "namespace": "tamasfe",
                "name": "even-better-toml",
                "version": "0.21.0",
                "displayName": "Even Better TOML",
                "description": "TOML support"
            }]
        }))
        .unwrap(),
    );
    let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
    let installer = Arc::new(ExtensionInstaller::new(client, &ext_dir));

    let bridge = Arc::new(LanguageFeatureBridge::new(
        Arc::new(ProviderRegistry::new()),
        Arc::new(RpcBridge::new()),
        Arc::new(LspClientManager::new()),
    ));
    let mut window = WorkbenchWindow::default()
        .with_user_settings_path(app_paths.settings_file.clone())
        .with_language_bridge(Arc::clone(&bridge));
    window.profile_manager = ProfileManager::new(tmp.mkdir_all("profiles"));
    window.view.extensions_view.set_installer(installer);
    window.open_workspace(&ws);

    assert!(window.view.extensions_view.active_workspace_id.is_some());
    assert!(window
        .view
        .extensions_view
        .recommended_extensions
        .iter()
        .any(|id| id.eq_ignore_ascii_case("rust-lang.rust-analyzer")));

    window.view.extensions_view.search_query = "rust".to_string();
    window.handle_extensions_extended_action(ExtensionsExtendedAction::LoadNextPage {
        query: "rust".to_string(),
        offset: 1,
        page_size: 1,
    });
    assert!(window
        .view
        .extensions_view
        .marketplace_results
        .iter()
        .any(|item| item.id.eq_ignore_ascii_case("tamasfe.even-better-toml")));

    // V8 CPU profile JSON ingestion via attached bridge profiler.
    let sample_v8 = r#"{
        "nodes": [
            {"id": 1, "callFrame": {"functionName": "(root)", "scriptId": "0", "url": "", "lineNumber": -1, "columnNumber": -1}, "children": [2]},
            {"id": 2, "callFrame": {"functionName": "analyze", "scriptId": "1", "url": "file:///ext/rust-lang.rust-analyzer/dist/main.js", "lineNumber": 10, "columnNumber": 2}, "hitCount": 3}
        ],
        "startTime": 0,
        "endTime": 5000,
        "samples": [2, 2, 2],
        "timeDeltas": [1000, 2000, 2000]
    }"#;
    assert_eq!(window.ingest_node_cpu_profile_json(sample_v8).unwrap(), 3);

    // Full profile switch preserves default keybindings, syncs snippets, tasks, globalState & bindings.
    let created = window
        .profile_manager
        .create_profile("rust-dev", None, None)
        .expect("create profile");
    window
        .profile_manager
        .set_profile_snippet(
            &created.id,
            "rust.json",
            r#"{"print":{"prefix":"prn","body":["println!(\"$1\");"]}}"#.to_string(),
        )
        .unwrap();
    window
        .profile_manager
        .set_profile_tasks(
            &created.id,
            Some(json!({"version": "2.0.0", "tasks": [{"label": "cargo check", "type": "shell", "command": "cargo check"}]})),
        )
        .unwrap();
    window
        .profile_manager
        .set_profile_global_state(
            &created.id,
            BTreeMap::from([("demo.key".to_string(), json!("demo-val"))]),
        )
        .unwrap();

    let outcome = window
        .switch_profile_by_id(&created.id)
        .expect("full profile switch");
    assert_eq!(outcome.snapshot.profile.id, created.id);
    assert_eq!(
        window.profile_global_state.get("demo.key"),
        Some(&json!("demo-val"))
    );
    assert_eq!(window.user_tasks.len(), 1);
    assert!(
        !window
            .view
            .editor_area
            .snippet_registry
            .matching_prefix("rust", "prn")
            .is_empty(),
        "profile snippet must be synced into live snippet registry"
    );
    assert_eq!(
        window
            .profile_manager
            .profile_id_for_window(&window.window_profile_key),
        Some(created.id.as_str())
    );
    let ws_uri = rustcode_platform::path_to_file_uri(&ws);
    assert!(window
        .profile_manager
        .profile_for_workspace_uri(&ws_uri)
        .is_some());
}
