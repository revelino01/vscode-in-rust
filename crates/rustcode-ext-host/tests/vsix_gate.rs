//! Phase 2 M2.4 — Real Unmodified `.vsix` Integration Gate.
//!
//! Always-on tests verify the gate catalog, platform download resolution, and
//! offline synthetic `.vsix` unpack + CJS/ESM live `NodeExtHostProcess` round-trip
//! with zero network access.
//!
//! Live Open VSX real-`.vsix` gate (10 unmodified real extensions) is marked
//! `#[ignore]` and gated behind `RUSTCODE_LIVE_VSIX=1` (set
//! `RUSTCODE_VSIX_REFRESH=1` to bypass cached `.vsix` files and re-download):
//!
//! ```text
//! RUSTCODE_LIVE_VSIX=1 cargo test -p rustcode-ext-host --test integration vsix_gate:: -- --ignored --nocapture
//! ```

use parking_lot::RwLock;
use rustcode_ext_host::manifest::{
    ExtensionContributionRegistry, ExtensionLoader, LoadedExtension,
};
use rustcode_ext_host::marketplace::{
    current_target_platform, ExtensionDownloader, ExtensionInstaller, ExtensionMetadata,
    MarketplaceClient, MockHttpTransport,
};
use rustcode_ext_host::provider::{
    ExtWorkspaceFolder, LanguageFeatureBridge, OpenDocumentSnapshot, ProviderType,
};
use rustcode_ext_host::rpc::{NodeExtHostConfig, NodeExtHostProcess, RpcWireFormat};
use rustcode_ext_host::storage::{path_to_file_uri, ExtHostStorageManager};
use rustcode_ext_host::window::{ExtSelection, ExtTextEditorState};
use rustcode_platform::configuration::{ConfigurationService, ConfigurationTarget};
use rustcode_platform::theme::ThemeService;
use rustcode_protocols::lsp::{FormattingOptions, LspPosition, LspRange, LspTextEdit};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "rustcode_vsix_gate_{}_{}_{}",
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

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GateCatalog {
    schema_version: u32,
    cache_dir: String,
    extensions: Vec<CatalogExtension>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogExtension {
    id: String,
    namespace: String,
    name: String,
    display_name: String,
    category: String,
    has_code_entry: bool,
    platform_specific: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestSummary {
    version: String,
    main: Option<String>,
    module_type: Option<String>,
    engines_vscode: Option<String>,
    explicit_activation_events: usize,
    effective_activation_events: usize,
    commands: usize,
    languages: usize,
    grammars: usize,
    themes: usize,
    icon_themes: usize,
    keybindings: usize,
    views: usize,
    views_containers: usize,
    json_validation: usize,
    configuration_property_defaults: usize,
    colors: usize,
    walkthroughs: usize,
    custom_editors: usize,
    semantic_token_types: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AssetCheckSummary {
    ok: bool,
    themes_parsed: usize,
    icon_themes_parsed: usize,
    icon_svg_files_found: usize,
    grammars_found: usize,
    preview_styles_found: usize,
    local_schemas_found: usize,
    bundled_server_binary: Option<String>,
    issues: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LiveRunSummary {
    attempted: bool,
    activation_ok: bool,
    activation_ms: u64,
    activation_error: Option<String>,
    js_commands_registered: usize,
    js_command_samples: Vec<String>,
    providers_registered: Vec<String>,
    decoration_types: usize,
    applied_decorations: usize,
    status_bar_items: usize,
    output_channels: usize,
    file_watchers: usize,
    scm_providers: usize,
    webview_view_providers: usize,
    notifications_count: usize,
    behavior_check: String,
    behavior_ok: bool,
    behavior_detail: String,
    stderr_lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExtensionGateReport {
    id: String,
    display_name: String,
    category: String,
    vsix_size_bytes: u64,
    install_ok: bool,
    install_error: Option<String>,
    manifest: Option<ManifestSummary>,
    assets: Option<AssetCheckSummary>,
    live: Option<LiveRunSummary>,
    status: String,
}

fn load_catalog() -> GateCatalog {
    let path = workspace_root().join("tests/vsix-gate/catalog.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {}", path.display(), e));
    serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed to parse {}: {}", path.display(), e))
}

fn build_synthetic_vsix(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in files {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

fn summarize_manifest(
    loaded: &LoadedExtension,
    reg: &ExtensionContributionRegistry,
) -> ManifestSummary {
    let m = &loaded.manifest;
    let views_count: usize = reg.views().values().map(Vec::len).sum();
    let vc_count: usize = reg.views_containers().values().map(Vec::len).sum();
    ManifestSummary {
        version: m.version.clone(),
        main: m.main.clone(),
        module_type: m.module_type.clone(),
        engines_vscode: m.engines.get("vscode").cloned(),
        explicit_activation_events: m.activation_events.len(),
        effective_activation_events: m.effective_activation_events().len(),
        commands: reg.commands().len(),
        languages: reg.languages().len(),
        grammars: reg.grammars().len(),
        themes: reg.themes().len(),
        icon_themes: reg.icon_themes().len(),
        keybindings: reg.keybindings().len(),
        views: views_count,
        views_containers: vc_count,
        json_validation: reg.json_validation().len(),
        configuration_property_defaults: reg.configuration_property_defaults().len(),
        colors: reg.colors().len(),
        walkthroughs: reg.walkthroughs().len(),
        custom_editors: reg.custom_editors().len(),
        semantic_token_types: reg.semantic_token_types().len(),
    }
}

fn verify_contributed_assets(
    loaded: &LoadedExtension,
    reg: &ExtensionContributionRegistry,
) -> AssetCheckSummary {
    let mut summary = AssetCheckSummary {
        ok: true,
        themes_parsed: 0,
        icon_themes_parsed: 0,
        icon_svg_files_found: 0,
        grammars_found: 0,
        preview_styles_found: 0,
        local_schemas_found: 0,
        bundled_server_binary: None,
        issues: Vec::new(),
    };

    // 1. Contributed color themes (+ `include` chain check)
    for item in reg.themes() {
        match item.resolve_asset_path(&item.contribution.path) {
            Some(path) if path.is_file() => match std::fs::read_to_string(&path) {
                Ok(raw) => match ThemeService::parse_theme_json(&raw) {
                    Ok(_) => {
                        summary.themes_parsed += 1;
                        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                            if let Some(inc) = val.get("include").and_then(Value::as_str) {
                                let inc_path = path
                                    .parent()
                                    .unwrap_or(&loaded.root_dir)
                                    .join(inc.trim_start_matches("./"));
                                if !inc_path.is_file() {
                                    summary.issues.push(format!(
                                        "Theme '{}' include target missing: {}",
                                        item.contribution.path,
                                        inc_path.display()
                                    ));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        summary.issues.push(format!(
                            "Theme '{}' failed ThemeService::parse_theme_json: {}",
                            item.contribution.path, e
                        ));
                    }
                },
                Err(e) => {
                    summary.issues.push(format!(
                        "Failed reading theme '{}': {}",
                        item.contribution.path, e
                    ));
                }
            },
            _ => {
                summary.issues.push(format!(
                    "Contributed theme file missing: {}",
                    item.contribution.path
                ));
            }
        }
    }

    // 2. Contributed icon themes + SVG/PNG `iconDefinitions` check
    for item in reg.icon_themes() {
        match item.resolve_asset_path(&item.contribution.path) {
            Some(path) if path.is_file() => match std::fs::read_to_string(&path) {
                Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                    Ok(val) => {
                        summary.icon_themes_parsed += 1;
                        let base_dir = path.parent().unwrap_or(&loaded.root_dir);
                        if let Some(defs) = val.get("iconDefinitions").and_then(Value::as_object) {
                            for (icon_name, def) in defs {
                                if let Some(icon_rel) =
                                    def.get("iconPath").and_then(Value::as_str)
                                {
                                    let icon_file = base_dir.join(icon_rel);
                                    if icon_file.is_file() {
                                        summary.icon_svg_files_found += 1;
                                    } else if summary.issues.len() < 10 {
                                        summary.issues.push(format!(
                                            "Icon '{}' missing asset: {}",
                                            icon_name, icon_rel
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        summary.issues.push(format!(
                            "Icon theme '{}' invalid JSON: {}",
                            item.contribution.path, e
                        ));
                    }
                },
                Err(e) => {
                    summary.issues.push(format!(
                        "Failed reading icon theme '{}': {}",
                        item.contribution.path, e
                    ));
                }
            },
            _ => {
                summary.issues.push(format!(
                    "Contributed icon theme file missing: {}",
                    item.contribution.path
                ));
            }
        }
    }

    // 3. Contributed TextMate grammars
    for item in reg.grammars() {
        match item.resolve_asset_path(&item.contribution.path) {
            Some(path) if path.is_file() => {
                summary.grammars_found += 1;
            }
            _ => {
                summary.issues.push(format!(
                    "Contributed grammar file missing: {}",
                    item.contribution.path
                ));
            }
        }
    }

    // 4. Contributed markdown preview styles
    for item in reg.markdown_preview_styles() {
        if item.contribution.is_file() {
            summary.preview_styles_found += 1;
        } else {
            summary.issues.push(format!(
                "Markdown preview style missing: {}",
                item.contribution.display()
            ));
        }
    }

    // 5. Local jsonValidation schemas
    for item in reg.json_validation().schemas_for_filename("dummy") {
        let _ = item;
    }
    if let Some(jvs) = loaded
        .manifest
        .contributes
        .as_ref()
        .and_then(|c| c.json_validation.as_ref())
    {
        for jv in jvs {
            let url = jv.url.trim();
            if !url.is_empty() && !url.starts_with("http://") && !url.starts_with("https://") {
                let rel = url.trim_start_matches("./");
                let schema_path = loaded.root_dir.join(rel);
                if schema_path.is_file() {
                    summary.local_schemas_found += 1;
                } else {
                    summary.issues.push(format!(
                        "Local jsonValidation schema missing: {}",
                        url
                    ));
                }
            }
        }
    }

    // 6. Platform server binary check (rust-analyzer)
    for rel in [
        "server/rust-analyzer.exe",
        "server/rust-analyzer",
    ] {
        let p = loaded.root_dir.join(rel);
        if p.is_file() {
            summary.bundled_server_binary = Some(rel.to_string());
            break;
        }
    }

    summary.ok = summary.issues.is_empty();
    summary
}

fn collect_registered_provider_summary(bridge: &LanguageFeatureBridge) -> Vec<String> {
    let all_types = [
        ("Completion", ProviderType::Completion),
        ("Hover", ProviderType::Hover),
        ("Definition", ProviderType::Definition),
        ("Declaration", ProviderType::Declaration),
        ("References", ProviderType::References),
        ("SignatureHelp", ProviderType::SignatureHelp),
        ("Implementation", ProviderType::Implementation),
        ("TypeDefinition", ProviderType::TypeDefinition),
        ("Rename", ProviderType::Rename),
        ("SemanticTokens", ProviderType::SemanticTokens),
        ("InlayHints", ProviderType::InlayHints),
        ("CodeLens", ProviderType::CodeLens),
        ("DocumentLink", ProviderType::DocumentLink),
        ("DocumentFormatting", ProviderType::DocumentFormatting),
        ("DocumentRangeFormatting", ProviderType::DocumentRangeFormatting),
        ("OnTypeFormatting", ProviderType::OnTypeFormatting),
        ("CodeAction", ProviderType::CodeAction),
        ("DocumentSymbol", ProviderType::DocumentSymbol),
        ("WorkspaceSymbol", ProviderType::WorkspaceSymbol),
        ("DocumentHighlight", ProviderType::DocumentHighlight),
        ("FoldingRange", ProviderType::FoldingRange),
        ("SelectionRange", ProviderType::SelectionRange),
        ("Color", ProviderType::Color),
        ("TreeData", ProviderType::TreeData),
        ("SourceControl", ProviderType::SourceControl),
        ("Task", ProviderType::Task),
        ("CustomEditor", ProviderType::CustomEditor),
        ("FileSystem", ProviderType::FileSystem),
        ("TextDocumentContent", ProviderType::TextDocumentContent),
        ("WebviewView", ProviderType::WebviewView),
        ("UriHandler", ProviderType::UriHandler),
        ("FileDecorationProvider", ProviderType::FileDecorationProvider),
    ];

    let mut out = Vec::new();
    for (name, ptype) in all_types {
        let list = bridge.provider_registry.get_providers(ptype);
        if !list.is_empty() {
            out.push(format!("{}({})", name, list.len()));
        }
    }
    out
}

fn apply_lsp_text_edits(original: &str, edits: &[LspTextEdit]) -> String {
    if edits.is_empty() {
        return original.to_string();
    }
    // Compute UTF-16-compatible line start byte offsets (ASCII sample documents).
    let mut line_starts = vec![0usize];
    for (idx, b) in original.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(idx + 1);
        }
    }
    let pos_to_offset = |p: LspPosition| -> usize {
        let line = (p.line as usize).min(line_starts.len().saturating_sub(1));
        let start = line_starts[line];
        let line_end = if line + 1 < line_starts.len() {
            line_starts[line + 1]
        } else {
            original.len()
        };
        (start + p.character as usize).min(line_end).min(original.len())
    };

    let mut indexed: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|e| (pos_to_offset(e.range.start), pos_to_offset(e.range.end), e.new_text.as_str()))
        .collect();
    indexed.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut result = original.to_string();
    for (start, end, replacement) in indexed {
        if start <= end && end <= result.len() {
            result.replace_range(start..end, replacement);
        }
    }
    result
}

fn setup_sample_workspace(ws_dir: &Path, ext_id: &str) {
    std::fs::create_dir_all(ws_dir.join("src")).unwrap();
    std::fs::write(
        ws_dir.join("src/sample.js"),
        "const  x=1;function foo(a,b){return a+b}\n",
    )
    .unwrap();
    std::fs::write(
        ws_dir.join("src/sample.ts"),
        "export const greeting:string=\"hello\";\n// TODO: verify todo-tree live gate\n",
    )
    .unwrap();
    std::fs::write(
        ws_dir.join("package.json"),
        r#"{"name":"gate-ws","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::write(
        ws_dir.join("README.md"),
        "# Gate Title\n\n## Section One\n\n- item 1\n- item 2\n",
    )
    .unwrap();
    std::fs::write(
        ws_dir.join("config.yaml"),
        "name: rustcode\nversion: 2\nfeatures:\n  - exthost\n",
    )
    .unwrap();
    std::fs::write(
        ws_dir.join("Cargo.toml"),
        "[package]\nname = \"gate-sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        ws_dir.join("src/main.rs"),
        "fn main() {\n    println!(\"hello gate\");\n}\n",
    )
    .unwrap();

    if ext_id.eq_ignore_ascii_case("eamodio.gitlens") {
        // Initialize a minimal git repo when git is available so GitLens has a real workspace repo.
        let _ = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(ws_dir)
            .output();
    }
}

fn primary_doc_for_extension(ext_id: &str, ws_dir: &Path) -> (PathBuf, &'static str, &'static str) {
    match ext_id.to_ascii_lowercase().as_str() {
        "esbenp.prettier-vscode" => (ws_dir.join("src/sample.js"), "javascript", "onStartupFinished"),
        "dbaeumer.vscode-eslint" => (ws_dir.join("src/sample.js"), "javascript", "onStartupFinished"),
        "rust-lang.rust-analyzer" => (ws_dir.join("src/main.rs"), "rust", "workspaceContains:Cargo.toml"),
        "usernamehw.errorlens" => (ws_dir.join("src/sample.js"), "javascript", "onStartupFinished"),
        "gruntfuggly.todo-tree" => (ws_dir.join("src/sample.ts"), "typescript", "onStartupFinished"),
        "eamodio.gitlens" => (ws_dir.join("src/sample.ts"), "typescript", "onStartupFinished"),
        "zhuangtongfa.material-theme" => (ws_dir.join("src/sample.js"), "javascript", "onStartupFinished"),
        "pkief.material-icon-theme" => (ws_dir.join("src/sample.js"), "javascript", "onStartupFinished"),
        "redhat.vscode-yaml" => (ws_dir.join("config.yaml"), "yaml", "onLanguage:yaml"),
        "yzhang.markdown-all-in-one" => (ws_dir.join("README.md"), "markdown", "onLanguage:markdown"),
        _ => (ws_dir.join("src/sample.js"), "javascript", "onStartupFinished"),
    }
}

fn find_rg_on_path() -> Option<PathBuf> {
    let binary_name = if cfg!(windows) { "rg.exe" } else { "rg" };
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

async fn run_live_extension_probe(
    loaded: &LoadedExtension,
    ext_id: &str,
    ws_dir: &Path,
    user_data_dir: &Path,
) -> LiveRunSummary {
    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&loaded.root_dir).unwrap();
    let canonical_id = loader
        .loaded_extensions()
        .first()
        .map(LoadedExtension::id)
        .unwrap_or_else(|| ext_id.to_string());
    let shared_loader = Arc::new(RwLock::new(loader));

    let memento_file = user_data_dir.join("state/memento.json");
    let storage = Arc::new(
        ExtHostStorageManager::new()
            .with_json_file(&memento_file)
            .unwrap()
            .with_user_data_dir(user_data_dir)
            .with_workspace_key(ws_dir.to_string_lossy().into_owned()),
    );

    let config_service = ConfigurationService::new();
    let mut todo_tree_rg_used: Option<String> = None;
    if ext_id.eq_ignore_ascii_case("gruntfuggly.todo-tree") {
        if let Some(rg_path) = find_rg_on_path() {
            let rg_str = rg_path.to_string_lossy().into_owned();
            let _ = config_service.update(
                "todo-tree.ripgrep.ripgrep",
                json!(rg_str),
                ConfigurationTarget::User,
            );
            todo_tree_rg_used = Some(rg_str);
        }
    }

    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_configuration_service(config_service)
            .with_storage_manager(storage)
            .with_shared_extension_loader(Arc::clone(&shared_loader))
            .with_fs_root(ws_dir)
            .with_workspace_folders(vec![ExtWorkspaceFolder::from_path(0, ws_dir)])
            .with_command_timeout(Duration::from_secs(15)),
    );

    // Ensure non-blocking UI prompts/notifications in headless gate while still recording them.
    bridge.window_manager.set_await_responses(false);

    let mut proc = match NodeExtHostProcess::spawn(
        Arc::clone(&bridge),
        NodeExtHostConfig {
            wire_format: RpcWireFormat::ContentLengthJson,
            ..Default::default()
        },
    ) {
        Ok(p) => p,
        Err(e) => {
            return LiveRunSummary {
                attempted: true,
                activation_ok: false,
                activation_ms: 0,
                activation_error: Some(format!("NodeExtHostProcess spawn failed: {}", e)),
                js_commands_registered: 0,
                js_command_samples: Vec::new(),
                providers_registered: Vec::new(),
                decoration_types: 0,
                applied_decorations: 0,
                status_bar_items: 0,
                output_channels: 0,
                file_watchers: 0,
                scm_providers: 0,
                webview_view_providers: 0,
                notifications_count: 0,
                behavior_check: "spawn".to_string(),
                behavior_ok: false,
                behavior_detail: e,
                stderr_lines: Vec::new(),
            };
        }
    };

    bridge.push_initial_state();

    let (doc_path, lang_id, activation_event) = primary_doc_for_extension(ext_id, ws_dir);
    let doc_text = std::fs::read_to_string(&doc_path).unwrap_or_default();
    let doc_uri = path_to_file_uri(&doc_path);
    bridge.did_open_document(&doc_uri, lang_id, 1, &doc_text).await;

    let editor_state = ExtTextEditorState {
        id: "editor_gate_1".to_string(),
        document: OpenDocumentSnapshot::from_parts(
            doc_uri.clone(),
            doc_path.to_string_lossy().to_string(),
            lang_id.to_string(),
            1,
            doc_text.clone(),
            false,
            false,
        ),
        selection: ExtSelection::from_range(LspRange::new(
            LspPosition::new(0, 0),
            LspPosition::new(0, 0),
        )),
        selections: vec![ExtSelection::from_range(LspRange::new(
            LspPosition::new(0, 0),
            LspPosition::new(0, 0),
        ))],
        visible_ranges: vec![LspRange::new(
            LspPosition::new(0, 0),
            LspPosition::new(doc_text.lines().count().saturating_sub(1) as u32, 0),
        )],
        view_column: Some(1),
        options: json!({ "tabSize": 2, "insertSpaces": true }),
    };
    bridge.set_visible_editors(vec![editor_state.clone()]);
    bridge.set_active_editor(Some(editor_state));
    bridge.rpc_bridge.sync_incoming_notifications().await;

    let t0 = Instant::now();
    let act_res = tokio::time::timeout(
        Duration::from_secs(20),
        bridge.activate_extension_for_event(&canonical_id, Some(activation_event)),
    )
    .await;
    let activation_ms = t0.elapsed().as_millis() as u64;

    let (activation_ok, activation_error) = match act_res {
        Ok(Ok(_snap)) => (true, None),
        Ok(Err(err)) => (false, Some(err.to_string())),
        Err(_) => (
            false,
            Some("Activation timed out after 20s".to_string()),
        ),
    };

    // Give async post-activation tasks (formatting provider registration, decoration creation,
    // tree initialization, etc.) a brief settle window and flush all notifications.
    tokio::time::sleep(Duration::from_millis(500)).await;
    bridge.rpc_bridge.sync_incoming_notifications().await;

    // Extension-specific real behavioral probes!
    let (behavior_check, behavior_ok, behavior_detail) = if !activation_ok {
        (
            "skipped-activation-failed".to_string(),
            false,
            activation_error.clone().unwrap_or_default(),
        )
    } else {
        match ext_id.to_ascii_lowercase().as_str() {
            "esbenp.prettier-vscode" => {
                // Prettier registers formatting providers asynchronously after resolving prettier;
                // poll up to 5s for DocumentFormatting provider, then invoke it on messy JS!
                let mut found_provider = false;
                for _ in 0..25 {
                    bridge.rpc_bridge.sync_incoming_notifications().await;
                    let fmt_providers = bridge.provider_registry.get_providers_for_document(
                        ProviderType::DocumentFormatting,
                        "javascript",
                        &doc_uri,
                        None,
                    );
                    if !fmt_providers.is_empty() {
                        found_provider = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                if !found_provider {
                    (
                        "prettier-format-js".to_string(),
                        false,
                        format!(
                            "No DocumentFormatting provider registered for javascript (all providers: {:?})",
                            collect_registered_provider_summary(&bridge)
                        ),
                    )
                } else {
                    let edits = bridge
                        .request_formatting(&doc_uri, "javascript", FormattingOptions::new(2, true))
                        .await;
                    if edits.is_empty() {
                        (
                            "prettier-format-js".to_string(),
                            false,
                            "Prettier provider invoked but returned 0 edits".to_string(),
                        )
                    } else {
                        let formatted = apply_lsp_text_edits(&doc_text, &edits);
                        let looks_formatted = formatted.contains("const x = 1;")
                            && formatted.contains("function foo(a, b)");
                        (
                            "prettier-format-js".to_string(),
                            looks_formatted,
                            format!(
                                "Returned {} edit(s); formatted preview: {:?}",
                                edits.len(),
                                formatted.trim()
                            ),
                        )
                    }
                }
            }
            "usernamehw.errorlens" => {
                // Push a live diagnostic and verify Error Lens created decoration types and applied decorations.
                bridge.rpc_bridge.notify(
                    "languages.onDidChangeDiagnostics",
                    json!({
                        "uri": doc_uri,
                        "diagnostics": [{
                            "range": {
                                "start": { "line": 0, "character": 0 },
                                "end": { "line": 0, "character": 5 }
                            },
                            "message": "Synthetic gate error for Error Lens",
                            "severity": 1,
                            "source": "gate"
                        }]
                    }),
                );
                tokio::time::sleep(Duration::from_millis(400)).await;
                bridge.rpc_bridge.sync_incoming_notifications().await;

                let dec_types = bridge.window_manager.list_decoration_types().len();
                let applied = bridge.window_manager.decorations_for_uri(&doc_uri).len();
                let cmds = bridge.list_js_commands().len();
                let ok = dec_types > 0 && cmds > 0;
                (
                    "errorlens-decorations-and-diagnostics".to_string(),
                    ok,
                    format!(
                        "decorationTypes={}, appliedDecorationsOnDoc={}, commands={}",
                        dec_types, applied, cmds
                    ),
                )
            }
            "gruntfuggly.todo-tree" => {
                // Allow brief time for ripgrep scan if rg was configured
                tokio::time::sleep(Duration::from_millis(400)).await;
                bridge.rpc_bridge.sync_incoming_notifications().await;
                let tree_providers = bridge.provider_registry.get_providers(ProviderType::TreeData);
                let cmds = bridge.list_js_commands().len();
                let mut tree_detail = format!(
                    "treeProviders={}, commands={}, rgConfigured={}",
                    tree_providers.len(),
                    cmds,
                    todo_tree_rg_used.is_some()
                );
                if let Some(first) = tree_providers.first() {
                    let children = bridge.request_tree_children(&first.id, None).await;
                    let labels: Vec<String> = children.iter().map(|c| c.label.clone()).collect();
                    tree_detail.push_str(&format!(
                        ", rootChildren({})={} ({:?})",
                        first.id,
                        children.len(),
                        labels
                    ));
                }
                let ok = if todo_tree_rg_used.is_some() {
                    !tree_providers.is_empty() && cmds >= 20
                } else {
                    !tree_providers.is_empty()
                };
                (
                    "todotree-view-and-commands".to_string(),
                    ok,
                    tree_detail,
                )
            }
            "yzhang.markdown-all-in-one" => {
                let cmds = bridge.list_js_commands();
                let md_cmds: Vec<_> = cmds
                    .iter()
                    .filter(|c| c.starts_with("markdown.extension."))
                    .collect();
                let providers = collect_registered_provider_summary(&bridge);
                let ok = md_cmds.len() >= 15 && !providers.is_empty();
                (
                    "markdown-commands-and-providers".to_string(),
                    ok,
                    format!(
                        "markdownCommands={}, providers={:?}",
                        md_cmds.len(),
                        providers
                    ),
                )
            }
            "dbaeumer.vscode-eslint" => {
                let cmds = bridge.list_js_commands();
                let channels = bridge.output_manager.list_channels().len();
                let ok = !cmds.is_empty() || channels > 0;
                (
                    "eslint-activate-and-register".to_string(),
                    ok,
                    format!(
                        "commands={}, outputChannels={}, watchers={}, statusItems={}",
                        cmds.len(),
                        channels,
                        bridge.file_watcher_manager.watcher_count(),
                        bridge.status_bar_manager.get_visible_items().len()
                    ),
                )
            }
            "rust-lang.rust-analyzer" => {
                let ws_match = loaded.matches_workspace(&[ws_dir.to_path_buf()]);
                let cmds = bridge.list_js_commands();
                let channels = bridge.output_manager.list_channels().len();
                let providers = collect_registered_provider_summary(&bridge);
                let ok = ws_match && cmds.len() >= 30 && providers.len() >= 10;
                (
                    "rust-analyzer-workspace-and-lsp".to_string(),
                    ok,
                    format!(
                        "workspaceContainsMatch={}, commands={}, lspProviders={}, outputChannels={}",
                        ws_match,
                        cmds.len(),
                        providers.len(),
                        channels
                    ),
                )
            }
            "eamodio.gitlens" => {
                let cmds = bridge.list_js_commands().len();
                let providers = collect_registered_provider_summary(&bridge);
                let ok = cmds > 0 || !providers.is_empty();
                (
                    "gitlens-activate-and-register".to_string(),
                    ok,
                    format!(
                        "commands={}, providers={:?}, webviewViews={}",
                        cmds,
                        providers,
                        bridge.webview_view_manager().list_providers().len()
                    ),
                )
            }
            "zhuangtongfa.material-theme" => {
                let cmds = bridge.list_js_commands();
                let ok = !cmds.is_empty();
                (
                    "onedarkpro-activate-and-commands".to_string(),
                    ok,
                    format!("commands={}", cmds.len()),
                )
            }
            "pkief.material-icon-theme" => {
                let cmds = bridge.list_js_commands();
                let ok = !cmds.is_empty();
                (
                    "material-icons-cjs-under-esm-pkg".to_string(),
                    ok,
                    format!("commands={}", cmds.len()),
                )
            }
            "redhat.vscode-yaml" => {
                let cmds = bridge.list_js_commands();
                let channels = bridge.output_manager.list_channels().len();
                let providers = collect_registered_provider_summary(&bridge);
                let symbols = bridge.request_document_symbols(&doc_uri, "yaml").await;
                let ok = providers.len() >= 5 && !symbols.is_empty();
                (
                    "yaml-lsp-and-document-symbols".to_string(),
                    ok,
                    format!(
                        "commands={}, outputChannels={}, lspProviders={}, docSymbols={}",
                        cmds.len(),
                        channels,
                        providers.len(),
                        symbols.len()
                    ),
                )
            }
            _ => ("generic-activate".to_string(), true, "activated".to_string()),
        }
    };

    let js_commands = bridge.list_js_commands();
    let summary = LiveRunSummary {
        attempted: true,
        activation_ok,
        activation_ms,
        activation_error,
        js_commands_registered: js_commands.len(),
        js_command_samples: js_commands.iter().take(6).cloned().collect(),
        providers_registered: collect_registered_provider_summary(&bridge),
        decoration_types: bridge.window_manager.list_decoration_types().len(),
        applied_decorations: bridge.window_manager.decorations_for_uri(&doc_uri).len(),
        status_bar_items: bridge.status_bar_manager.get_visible_items().len(),
        output_channels: bridge.output_manager.list_channels().len(),
        file_watchers: bridge.file_watcher_manager.watcher_count(),
        scm_providers: bridge.scm_manager.list_source_controls().len(),
        webview_view_providers: bridge.webview_view_manager().list_providers().len(),
        notifications_count: bridge.window_manager.list_notifications().len(),
        behavior_check,
        behavior_ok,
        behavior_detail,
        stderr_lines: proc.stderr_tail(),
    };

    let _ = proc.shutdown_graceful(Duration::from_secs(3)).await;
    summary
}

async fn ensure_cached_vsix(
    client: &MarketplaceClient,
    cache_dir: &Path,
    entry: &CatalogExtension,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| format!("create cache dir failed: {}", e))?;
    let vsix_path = cache_dir.join(format!("{}.vsix", entry.id));
    let force_refresh = std::env::var("RUSTCODE_VSIX_REFRESH").ok().as_deref() == Some("1");
    if !force_refresh
        && vsix_path.is_file()
        && std::fs::metadata(&vsix_path)
            .map(|m| m.len() > 1024)
            .unwrap_or(false)
    {
        return Ok(vsix_path);
    }

    let meta = client
        .get_extension_metadata(&entry.namespace, &entry.name)
        .await
        .map_err(|e| format!("Open VSX metadata failed for {}: {}", entry.id, e))?;
    let url = meta
        .resolved_download_url()
        .ok_or_else(|| format!("No download URL resolved for {}", entry.id))?;
    let bytes = client
        .download_vsix(&url)
        .await
        .map_err(|e| format!("Open VSX download failed for {} ({}): {}", entry.id, url, e))?;
    std::fs::write(&vsix_path, &bytes)
        .map_err(|e| format!("Failed writing {}: {}", vsix_path.display(), e))?;
    let meta_path = cache_dir.join(format!("{}.meta.json", entry.id));
    let _ = std::fs::write(
        &meta_path,
        serde_json::to_string_pretty(&json!({
            "id": entry.id,
            "namespace": meta.namespace,
            "name": meta.name,
            "version": meta.version,
            "downloadUrl": url,
            "sizeBytes": bytes.len(),
        }))
        .unwrap_or_default(),
    );
    Ok(vsix_path)
}

// =============================================================================
// Always-On Offline Tests (CI-Safe, Zero Network Required)
// =============================================================================

#[test]
fn test_real_vsix_catalog_schema_and_all_ten_entries() {
    let catalog = load_catalog();
    assert_eq!(catalog.schema_version, 1);
    assert!(
        catalog.cache_dir.starts_with("target/"),
        "cacheDir MUST live under gitignored target/, got '{}'",
        catalog.cache_dir
    );
    assert_eq!(catalog.extensions.len(), 10);

    let expected_ids = [
        "esbenp.prettier-vscode",
        "dbaeumer.vscode-eslint",
        "rust-lang.rust-analyzer",
        "usernamehw.errorlens",
        "gruntfuggly.todo-tree",
        "eamodio.gitlens",
        "zhuangtongfa.Material-theme",
        "PKief.material-icon-theme",
        "redhat.vscode-yaml",
        "yzhang.markdown-all-in-one",
    ];
    for id in expected_ids {
        assert!(
            catalog.extensions.iter().any(|e| e.id == id),
            "catalog.json missing required M2.4 extension '{}'",
            id
        );
    }
    let ra = catalog
        .extensions
        .iter()
        .find(|e| e.id == "rust-lang.rust-analyzer")
        .unwrap();
    assert!(ra.platform_specific);
    assert!(catalog.extensions.iter().all(|e| e.has_code_entry));
    assert!(catalog.extensions.iter().all(|e| !e.display_name.is_empty() && !e.category.is_empty()));
}

#[test]
fn test_marketplace_resolved_download_url_prefers_host_platform() {
    let host_plat = current_target_platform();
    let mut downloads = HashMap::new();
    downloads.insert(
        "universal".to_string(),
        "https://open-vsx.org/api/rust-lang/rust-analyzer/0.4.3142/file/universal.vsix".to_string(),
    );
    downloads.insert(
        host_plat.to_string(),
        format!(
            "https://open-vsx.org/api/rust-lang/rust-analyzer/{}/0.4.3142/file/native.vsix",
            host_plat
        ),
    );

    let meta = ExtensionMetadata {
        namespace: "rust-lang".to_string(),
        name: "rust-analyzer".to_string(),
        version: "0.4.3142".to_string(),
        target_platform: Some("universal".to_string()),
        files: Some(rustcode_ext_host::ExtensionFiles {
            download: Some(
                "https://open-vsx.org/api/rust-lang/rust-analyzer/0.4.3142/file/universal.vsix"
                    .to_string(),
            ),
            ..Default::default()
        }),
        downloads: Some(downloads),
        ..Default::default()
    };

    let resolved = meta.resolved_download_url().unwrap();
    if host_plat != "universal" {
        assert!(
            resolved.contains(host_plat),
            "expected host platform '{}' URL, got '{}'",
            host_plat,
            resolved
        );
        assert!(
            !meta.download_matches_primary_sha256(&resolved),
            "platform-specific URL should not be verified against universal sha256"
        );
    }
}

#[tokio::test]
async fn test_real_vsix_harness_offline_synthetic_vsix_roundtrip() {
    let tmp = TempDirGuard(unique_temp_dir("offline_harness"));
    let install_dir = tmp.0.join("installed");
    let ws_dir = tmp.0.join("workspace");
    let user_data = tmp.0.join("user-data");
    std::fs::create_dir_all(&install_dir).unwrap();
    setup_sample_workspace(&ws_dir, "offline.esm-demo");

    // Package an ESM `.vsix` archive with theme + icon theme + SVG + grammar + formatting provider!
    let pkg_json = r##"{
        "name": "esm-gate-demo",
        "publisher": "offline",
        "version": "1.2.3",
        "type": "module",
        "main": "./dist/extension.js",
        "engines": { "vscode": "^1.85.0" },
        "activationEvents": ["onStartupFinished"],
        "contributes": {
            "commands": [{ "command": "offline.ping", "title": "Offline Ping" }],
            "themes": [{ "label": "Offline Dark", "uiTheme": "vs-dark", "path": "./themes/dark.json" }],
            "iconThemes": [{ "id": "offline-icons", "label": "Offline Icons", "path": "./icons/theme.json" }],
            "grammars": [{ "language": "javascript", "scopeName": "source.js.gate", "path": "./syntaxes/js.tmLanguage.json" }],
            "markdown.previewStyles": ["./styles/preview.css"]
        }
    }"##;
    let ext_esm = r##"
import * as vscode from 'vscode';
export function activate(context) {
  context.subscriptions.push(
    vscode.commands.registerCommand('offline.ping', () => 'pong-esm')
  );
  context.subscriptions.push(
    vscode.languages.registerDocumentFormattingEditProvider('javascript', {
      provideDocumentFormattingEdits(document, _options, token) {
        if (token.isCancellationRequested) return [];
        const full = new vscode.Range(0, 0, document.lineCount, 0);
        return [vscode.TextEdit.replace(full, 'const x = 1;\nfunction foo(a, b) {\n  return a + b;\n}\n')];
      }
    })
  );
}
export function deactivate() {}
"##;
    let theme_json = r##"{ "name": "Offline Dark", "type": "dark", "colors": { "editor.background": "#1e1e1e" } }"##;
    let icon_theme_json = r##"{ "iconDefinitions": { "js": { "iconPath": "./js.svg" } }, "fileExtensions": { "js": "js" } }"##;
    let svg_bytes = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16"/></svg>"##;
    let grammar_json = r##"{ "scopeName": "source.js.gate", "patterns": [] }"##;

    let vsix_bytes = build_synthetic_vsix(&[
        ("extension/package.json", pkg_json.as_bytes()),
        ("extension/dist/extension.js", ext_esm.as_bytes()),
        ("extension/themes/dark.json", theme_json.as_bytes()),
        ("extension/icons/theme.json", icon_theme_json.as_bytes()),
        ("extension/icons/js.svg", svg_bytes),
        ("extension/syntaxes/js.tmLanguage.json", grammar_json.as_bytes()),
        ("extension/styles/preview.css", b"body { color: #fff; }"),
    ]);

    let vsix_file = tmp.0.join("offline.esm-gate-demo.vsix");
    std::fs::write(&vsix_file, &vsix_bytes).unwrap();

    // Unpack via real ExtensionInstaller + ExtensionDownloader
    let client = Arc::new(MarketplaceClient::new(
        "https://offline.local",
        Arc::new(MockHttpTransport::new()),
    ));
    let installer = ExtensionInstaller::new(client, &install_dir);
    let installed = installer.install_from_vsix_file(&vsix_file).unwrap();

    let mut loader = ExtensionLoader::new();
    let loaded = loader.load_from_dir(&installed.root_dir).unwrap().clone();
    let reg = ExtensionContributionRegistry::from_loader(&loader);

    let m_summary = summarize_manifest(&loaded, &reg);
    assert_eq!(m_summary.version, "1.2.3");
    assert_eq!(m_summary.commands, 1);
    assert_eq!(m_summary.themes, 1);
    assert_eq!(m_summary.icon_themes, 1);
    assert_eq!(m_summary.grammars, 1);
    assert!(m_summary.effective_activation_events >= 2); // onStartupFinished + implicit onCommand:offline.ping

    let assets = verify_contributed_assets(&loaded, &reg);
    assert!(assets.ok, "unexpected asset issues: {:?}", assets.issues);
    assert_eq!(assets.themes_parsed, 1);
    assert_eq!(assets.icon_themes_parsed, 1);
    assert_eq!(assets.icon_svg_files_found, 1);
    assert_eq!(assets.grammars_found, 1);
    assert_eq!(assets.preview_styles_found, 1);

    let live = run_live_extension_probe(&loaded, "esbenp.prettier-vscode", &ws_dir, &user_data).await;
    assert!(
        live.activation_ok,
        "offline ESM extension activation failed: {:?} stderr={:?}",
        live.activation_error,
        live.stderr_lines
    );
    assert!(
        live.behavior_ok,
        "offline ESM formatting probe failed: {}",
        live.behavior_detail
    );

    // Also verify read_manifest_from_vsix succeeds on the same bytes
    let direct_manifest = ExtensionDownloader::read_manifest_from_vsix(&vsix_bytes).unwrap();
    assert_eq!(direct_manifest.name, "esm-gate-demo");
}

#[test]
fn test_m24_multiline_problem_patterns_rust_analyzer_manifest() {
    let raw = r#"{
        "name": "rust-analyzer-like",
        "publisher": "rust-lang",
        "version": "0.4.0",
        "engines": { "vscode": "^1.90.0" },
        "contributes": {
            "problemPatterns": [
                {
                    "name": "rustc",
                    "patterns": [
                        { "regexp": "^(warning|error): (.*)$", "severity": 1, "message": 2 },
                        { "regexp": "^\\s*-->\\s*(.*):(\\d+):(\\d+)$", "file": 1, "line": 2, "column": 3 }
                    ]
                }
            ]
        }
    }"#;
    let manifest = ExtensionLoader::parse_manifest(raw)
        .expect("named multi-line problemPatterns entry without top-level regexp must parse");
    let patterns = manifest.contributes.unwrap().problem_patterns.unwrap();
    assert_eq!(patterns.len(), 1);
    assert_eq!(patterns[0].name.as_deref(), Some("rustc"));
    assert_eq!(patterns[0].patterns.len(), 2);
}

#[tokio::test]
async fn test_m24_contributed_config_defaults_and_builtin_commands_and_fs_roots() {
    let tmp = TempDirGuard(unique_temp_dir("m24_compat_unit"));
    let ws_dir = tmp.0.join("ws");
    let ext_dir = tmp.0.join("exts/pub.sample");
    let user_data = tmp.0.join("user-data");
    let outside_dir = tmp.0.join("outside-secret");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(outside_dir.join("secret.txt"), "top-secret").unwrap();

    std::fs::write(
        ext_dir.join("package.json"),
        r#"{
            "name": "sample",
            "publisher": "pub",
            "version": "1.0.0",
            "engines": { "vscode": "^1.85.0" },
            "contributes": {
                "viewsContainers": {
                    "activitybar": [{ "id": "sample-bar", "title": "Sample" }]
                },
                "views": {
                    "sample-bar": [{ "id": "sample.treeView", "name": "Tree" }]
                },
                "configuration": {
                    "properties": {
                        "sample.enabled": { "type": "boolean", "default": true },
                        "sample.nested.tags": { "type": "object", "default": { "todo": ["TODO"] } }
                    }
                }
            }
        }"#,
    )
    .unwrap();

    let mut loader = ExtensionLoader::new();
    loader.load_from_dir(&ext_dir).unwrap();

    let cfg_service = ConfigurationService::new();
    cfg_service
        .update("sample.enabled", json!(false), ConfigurationTarget::User)
        .unwrap();

    let storage = Arc::new(
        ExtHostStorageManager::new()
            .with_user_data_dir(&user_data)
            .with_workspace_key(ws_dir.to_string_lossy().into_owned()),
    );

    let bridge = LanguageFeatureBridge::with_defaults()
        .with_configuration_service(cfg_service)
        .with_storage_manager(storage)
        .with_shared_extension_loader(Arc::new(RwLock::new(loader)))
        .with_fs_root(&ws_dir)
        .with_workspace_folders(vec![ExtWorkspaceFolder::from_path(0, &ws_dir)]);

    // 1. Nested contributed defaults merged under user override
    let snap = bridge
        .handle_rpc_message_result("workspace.getConfigurationSnapshot", json!({}))
        .await
        .unwrap();
    assert_eq!(snap["defaults"]["sample"]["enabled"], json!(true));
    assert_eq!(snap["config"]["sample"]["enabled"], json!(false));
    assert_eq!(
        snap["config"]["sample"]["nested"]["tags"]["todo"],
        json!(["TODO"])
    );

    let nested_sec = bridge
        .handle_rpc_message_result(
            "workspace.getConfiguration",
            json!({ "section": "sample.nested" }),
        )
        .await
        .unwrap();
    assert_eq!(nested_sec["tags"]["todo"], json!(["TODO"]));

    // 2. Built-in setContext + contributed view focus / container commands succeed cleanly
    for builtin_cmd in [
        "setContext",
        "sample.treeView.focus",
        "sample.treeView.resetViewLocation",
        "workbench.view.extension.sample-bar",
    ] {
        let res = bridge
            .handle_rpc_message_result(
                "commands.executeCommand",
                json!({ "command": builtin_cmd, "args": ["k", true] }),
            )
            .await;
        assert!(
            res.is_ok(),
            "built-in command '{}' should succeed, got {:?}",
            builtin_cmd,
            res
        );
    }

    // Unknown non-contributed command must still return COMMAND_NOT_FOUND
    let unknown = bridge
        .handle_rpc_message_result(
            "commands.executeCommand",
            json!({ "command": "nonexistent.command.xyz", "args": [] }),
        )
        .await;
    assert!(unknown.is_err());

    // 3. FS sandbox allows extension globalStorage & extension install dir, while rejecting outside paths
    let gs_target = user_data.join("globalStorage/sample-telemetry/optin.json");
    let gs_dir_uri = path_to_file_uri(gs_target.parent().unwrap());
    let gs_file_uri = path_to_file_uri(&gs_target);
    bridge
        .handle_fs_rpc("fs.mkdir", &json!({ "path": gs_dir_uri, "recursive": true }))
        .await
        .expect("fs.mkdir inside globalStorage must succeed");
    bridge
        .handle_fs_rpc(
            "fs.writeFile",
            &json!({ "path": gs_file_uri, "data": "{\"ok\":true}" }),
        )
        .await
        .expect("fs.writeFile inside globalStorage must succeed");
    assert!(gs_target.is_file());

    let ext_flag_uri = path_to_file_uri(&ext_dir.join("flag.txt"));
    bridge
        .handle_fs_rpc("fs.writeFile", &json!({ "path": ext_flag_uri, "data": "1" }))
        .await
        .expect("fs.writeFile inside extension root must succeed");

    let outside_uri = path_to_file_uri(&outside_dir.join("secret.txt"));
    let escaped = bridge
        .handle_fs_rpc("fs.readFile", &json!({ "path": outside_uri }))
        .await;
    assert!(
        escaped.is_err(),
        "fs.readFile outside workspace/storage/extension dirs MUST remain blocked"
    );
}

// =============================================================================
// LIVE Open VSX Real Unmodified `.vsix` Gate (All 10 M2.4 Extensions)
// =============================================================================

#[tokio::test]
#[ignore = "Live Open VSX real .vsix gate; run with RUSTCODE_LIVE_VSIX=1 cargo test -p rustcode-ext-host --test integration vsix_gate:: -- --ignored --nocapture"]
async fn test_live_real_vsix_gate_all_10_extensions() {
    if std::env::var("RUSTCODE_LIVE_VSIX").ok().as_deref() != Some("1") {
        eprintln!(
            "[real_vsix_gate] Skipping live Open VSX gate (set RUSTCODE_LIVE_VSIX=1 to run)."
        );
        return;
    }

    let catalog = load_catalog();
    let cache_dir = workspace_root().join(&catalog.cache_dir);
    let filter = std::env::var("RUSTCODE_VSIX_FILTER")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let client = Arc::new(MarketplaceClient::default_client());
    let mut reports: Vec<ExtensionGateReport> = Vec::new();

    for entry in &catalog.extensions {
        if let Some(ref flt) = filter {
            if !entry.id.to_ascii_lowercase().contains(flt)
                && !entry.display_name.to_ascii_lowercase().contains(flt)
            {
                continue;
            }
        }

        println!("\n============================================================");
        println!("[VSIX GATE] {} ({})", entry.display_name, entry.id);
        println!("============================================================");

        let vsix_path = match ensure_cached_vsix(&client, &cache_dir, entry).await {
            Ok(p) => p,
            Err(err) => {
                reports.push(ExtensionGateReport {
                    id: entry.id.clone(),
                    display_name: entry.display_name.clone(),
                    category: entry.category.clone(),
                    vsix_size_bytes: 0,
                    install_ok: false,
                    install_error: Some(err),
                    manifest: None,
                    assets: None,
                    live: None,
                    status: "FAIL".to_string(),
                });
                continue;
            }
        };

        let vsix_size = std::fs::metadata(&vsix_path).map(|m| m.len()).unwrap_or(0);
        let run_tmp = TempDirGuard(unique_temp_dir(&entry.name));
        let install_dir = run_tmp.0.join("ext");
        let ws_dir = run_tmp.0.join("ws");
        let user_data_dir = run_tmp.0.join("user-data");
        std::fs::create_dir_all(&install_dir).unwrap();
        setup_sample_workspace(&ws_dir, &entry.id);

        let installer = ExtensionInstaller::new(Arc::clone(&client), &install_dir);
        let installed = match installer.install_from_vsix_file(&vsix_path) {
            Ok(ext) => ext,
            Err(err) => {
                println!("  [INSTALL ERROR] {}", err);
                reports.push(ExtensionGateReport {
                    id: entry.id.clone(),
                    display_name: entry.display_name.clone(),
                    category: entry.category.clone(),
                    vsix_size_bytes: vsix_size,
                    install_ok: false,
                    install_error: Some(err.to_string()),
                    manifest: None,
                    assets: None,
                    live: None,
                    status: "FAIL".to_string(),
                });
                continue;
            }
        };

        let mut loader = ExtensionLoader::new();
        let loaded = match loader.load_from_dir(&installed.root_dir) {
            Ok(l) => l.clone(),
            Err(err) => {
                println!("  [LOAD ERROR] {}", err);
                reports.push(ExtensionGateReport {
                    id: entry.id.clone(),
                    display_name: entry.display_name.clone(),
                    category: entry.category.clone(),
                    vsix_size_bytes: vsix_size,
                    install_ok: false,
                    install_error: Some(err),
                    manifest: None,
                    assets: None,
                    live: None,
                    status: "FAIL".to_string(),
                });
                continue;
            }
        };

        let reg = ExtensionContributionRegistry::from_loader(&loader);
        let manifest_summary = summarize_manifest(&loaded, &reg);
        let asset_summary = verify_contributed_assets(&loaded, &reg);

        println!(
            "  [MANIFEST] v{} main={:?} type={:?} engines={:?} cmds={} langs={} grammars={} themes={} icons={} kbs={} views={} cfgDefaults={}",
            manifest_summary.version,
            manifest_summary.main,
            manifest_summary.module_type,
            manifest_summary.engines_vscode,
            manifest_summary.commands,
            manifest_summary.languages,
            manifest_summary.grammars,
            manifest_summary.themes,
            manifest_summary.icon_themes,
            manifest_summary.keybindings,
            manifest_summary.views,
            manifest_summary.configuration_property_defaults,
        );
        println!(
            "  [ASSETS] ok={} themes={} iconThemes={} svgs={} grammars={} styles={} schemas={} server={:?} issues={:?}",
            asset_summary.ok,
            asset_summary.themes_parsed,
            asset_summary.icon_themes_parsed,
            asset_summary.icon_svg_files_found,
            asset_summary.grammars_found,
            asset_summary.preview_styles_found,
            asset_summary.local_schemas_found,
            asset_summary.bundled_server_binary,
            asset_summary.issues,
        );

        let live_summary = if loaded.manifest.main.as_deref().is_some_and(|m| !m.trim().is_empty())
        {
            let res = run_live_extension_probe(&loaded, &entry.id, &ws_dir, &user_data_dir).await;
            println!(
                "  [LIVE] activate_ok={} ({}ms) err={:?}",
                res.activation_ok, res.activation_ms, res.activation_error
            );
            println!(
                "  [LIVE] cmds={} providers={:?} decTypes={} appliedDecs={} statusBar={} outCh={} watchers={} scm={} webviewViews={} notifs={}",
                res.js_commands_registered,
                res.providers_registered,
                res.decoration_types,
                res.applied_decorations,
                res.status_bar_items,
                res.output_channels,
                res.file_watchers,
                res.scm_providers,
                res.webview_view_providers,
                res.notifications_count,
            );
            println!(
                "  [BEHAVIOR] {} ok={} -> {}",
                res.behavior_check, res.behavior_ok, res.behavior_detail
            );
            if !res.stderr_lines.is_empty() {
                println!("  [STDERR TAIL ({} lines)]:", res.stderr_lines.len());
                for line in res.stderr_lines.iter().take(25) {
                    println!("    | {}", line);
                }
            }
            Some(res)
        } else {
            None
        };

        let status = match (&asset_summary.ok, &live_summary) {
            (true, Some(live)) if live.activation_ok && live.behavior_ok => "PASS",
            (true, Some(live)) if live.activation_ok => "PARTIAL",
            (true, None) => "PASS",
            _ => "FAIL",
        };

        reports.push(ExtensionGateReport {
            id: entry.id.clone(),
            display_name: entry.display_name.clone(),
            category: entry.category.clone(),
            vsix_size_bytes: vsix_size,
            install_ok: true,
            install_error: None,
            manifest: Some(manifest_summary),
            assets: Some(asset_summary),
            live: live_summary,
            status: status.to_string(),
        });
    }

    // Save machine-readable report into gitignored target/vsix-cache/gate-report.json
    let report_path = cache_dir.join("gate-report.json");
    let _ = std::fs::write(
        &report_path,
        serde_json::to_string_pretty(&reports).unwrap_or_default(),
    );

    println!("\n==================== REAL UNMODIFIED .VSIX GATE SUMMARY ====================");
    println!(
        "{:<30} {:<14} {:<8} {:<8} {:<10} Behavior",
        "Extension", "Version", "Assets", "Active", "Status"
    );
    println!("{}", "-".repeat(105));
    for r in &reports {
        let ver = r
            .manifest
            .as_ref()
            .map(|m| m.version.as_str())
            .unwrap_or("-");
        let assets = r
            .assets
            .as_ref()
            .map(|a| if a.ok { "ok" } else { "ERR" })
            .unwrap_or("-");
        let active = r
            .live
            .as_ref()
            .map(|l| if l.activation_ok { "ok" } else { "FAIL" })
            .unwrap_or("n/a");
        let detail = r
            .live
            .as_ref()
            .map(|l| l.behavior_detail.as_str())
            .or(r.install_error.as_deref())
            .unwrap_or("");
        println!(
            "{:<30} {:<14} {:<8} {:<8} {:<10} {}",
            r.id, ver, assets, active, r.status, detail
        );
    }

    let failed: Vec<&ExtensionGateReport> = reports.iter().filter(|r| r.status == "FAIL").collect();
    let partial: Vec<&ExtensionGateReport> =
        reports.iter().filter(|r| r.status == "PARTIAL").collect();
    println!(
        "\nSummary: {}/{} PASS, {} PARTIAL, {} FAIL (report saved to {})\n",
        reports.len() - failed.len() - partial.len(),
        reports.len(),
        partial.len(),
        failed.len(),
        report_path.display()
    );

    assert!(
        failed.is_empty() && partial.is_empty(),
        "Real unmodified .vsix gate reported non-PASS extensions: {:?}",
        reports
            .iter()
            .filter(|r| r.status != "PASS")
            .map(|r| (
                &r.id,
                &r.status,
                r.install_error.as_deref(),
                r.live.as_ref().and_then(|l| l.activation_error.as_deref()),
                r.live.as_ref().map(|l| l.behavior_detail.as_str())
            ))
            .collect::<Vec<_>>()
    );
}
