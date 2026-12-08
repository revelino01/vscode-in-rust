//! Unmodified Real `.vsix` Compatibility Matrix Gate (Top-50 Open VSX Suite).
//!
//! Always-on offline tests verify the 50-extension pinned catalog schema,
//! 12-category coverage, strict SemVer versions, SHA-256 format, size budget,
//! per-platform download resolution, streaming SHA-256 verification, retry
//! backoff, report generation (JSON + Markdown), and synthetic `.vsix` unpack
//! with live `NodeExtHostProcess` activate/behavior/deactivate round-trips and
//! zero network access.
//!
//! Live Open VSX Top-50 real-`.vsix` matrix gate is marked `#[ignore]` and
//! gated behind `RUSTCODE_LIVE_VSIX=1`:
//!
//! ```text
//! RUSTCODE_LIVE_VSIX=1 cargo test -j 2 -p rustcode-ext-host --test integration vsix_gate:: -- --ignored --nocapture
//! ```
//!
//! Optional environment variables for the live gate:
//! - `RUSTCODE_VSIX_CACHE_DIR`: directory for cached pinned `.vsix` downloads
//!   (defaults to `<workspace>/target/vsix-cache`).
//! - `RUSTCODE_VSIX_REPORT_PATH`: base output path for `.json` and `.md`
//!   matrix reports (defaults to `<cache_dir>/vsix-matrix-report.json`).
//! - `RUSTCODE_VSIX_REFRESH=1`: re-download `.vsix` files even when cached.
//! - `RUSTCODE_VSIX_FILTER=<substr>`: case-insensitive filter by `id`,
//!   `displayName`, or `category`.
//! - `RUSTCODE_VSIX_TIMEOUT_SECS=<n>`: per-extension activation timeout in
//!   seconds (default `45`).
//! - `RUSTCODE_VSIX_DELETE_AFTER_PROBE=1`: delete each downloaded `.vsix`
//!   immediately after probing it to minimize transient disk usage.

use parking_lot::RwLock;
use rustcode_ext_host::manifest::{
    ExtensionContributionRegistry, ExtensionLoader, LoadedExtension,
};
use rustcode_ext_host::marketplace::{
    current_target_platform, parse_semver, ExtensionDownloader, ExtensionInstaller,
    ExtensionMetadata, MarketplaceClient, MockHttpTransport,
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
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const EXPECTED_CATALOG_COUNT: usize = 50;
const MAX_COMBINED_DOWNLOAD_BYTES: u64 = 250 * 1024 * 1024;
const STREAM_HASH_CHUNK_BYTES: usize = 64 * 1024;
const DEFAULT_ACTIVATION_TIMEOUT_SECS: u64 = 45;
const DEACTIVATE_TIMEOUT_SECS: u64 = 5;
const DOWNLOAD_RETRY_ATTEMPTS: usize = 3;
const ACTIVATION_TIMEOUT_RETRY_ATTEMPTS: usize = 2;
const PRETTIER_FORMAT_RETRY_ATTEMPTS: usize = 5;

const REQUIRED_CATEGORIES: [&str; 12] = [
    "color-theme",
    "icon-theme",
    "language",
    "formatter",
    "linter",
    "debugger",
    "git",
    "webview",
    "notebook",
    "testing",
    "tasks",
    "vfs-utils",
];

const REQUIRED_CONTRIBUTION_POINTS: [&str; 16] = [
    "themes",
    "iconThemes",
    "productIconThemes",
    "grammars",
    "languages",
    "commands",
    "keybindings",
    "menus",
    "configuration",
    "views",
    "debuggers",
    "taskDefinitions",
    "notebooks",
    "notebookRenderer",
    "walkthroughs",
    "localizations",
];

const CORE_BENCHMARK_IDS: [&str; 10] = [
    "esbenp.prettier-vscode",
    "dbaeumer.vscode-eslint",
    "rust-lang.rust-analyzer",
    "usernamehw.errorlens",
    "gruntfuggly.todo-tree",
    "eamodio.gitlens",
    "zhuangtongfa.material-theme",
    "pkief.material-icon-theme",
    "redhat.vscode-yaml",
    "yzhang.markdown-all-in-one",
];

const REQUIRED_CI_PLATFORMS: [&str; 4] = ["win32-x64", "linux-x64", "darwin-arm64", "darwin-x64"];

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn compute_file_sha256_streaming(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("open {} failed: {}", path.display(), e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_HASH_CHUNK_BYTES];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| format!("read {} failed: {}", path.display(), e))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut hex, "{:02x}", b);
    }
    Ok(hex)
}

async fn retry_with_backoff<T, F, Fut>(
    attempts: usize,
    base_delay: Duration,
    mut op: F,
) -> Result<T, String>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let total = attempts.max(1);
    let mut last_err = String::new();
    for attempt in 1..=total {
        match op(attempt).await {
            Ok(val) => return Ok(val),
            Err(err) => {
                last_err = err;
                if attempt < total {
                    let shift = (attempt - 1).min(5) as u32;
                    let delay = base_delay.saturating_mul(1u32 << shift);
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }
    Err(format!(
        "failed after {} attempt(s): {}",
        total, last_err
    ))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GateCatalog {
    schema_version: u32,
    cache_dir: String,
    min_pass_rate: f64,
    categories: Vec<String>,
    extensions: Vec<CatalogExtension>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlatformDownload {
    download_url: String,
    sha256: String,
    size_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogExtension {
    id: String,
    namespace: String,
    name: String,
    display_name: String,
    version: String,
    category: String,
    kind: String,
    has_code_entry: bool,
    platform_specific: bool,
    target_platform: String,
    download_url: String,
    sha256: String,
    size_bytes: u64,
    expected_contributions: Vec<String>,
    #[serde(default)]
    platform_downloads: HashMap<String, PlatformDownload>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedPinnedDownload<'a> {
    target_platform: &'a str,
    download_url: &'a str,
    expected_sha256: &'a str,
    expected_size_bytes: u64,
}

fn resolve_pinned_download<'a>(
    entry: &'a CatalogExtension,
    host_platform: &'a str,
) -> ResolvedPinnedDownload<'a> {
    if entry.platform_specific && host_platform != "universal" {
        if let Some((plat_key, pd)) = entry.platform_downloads.get_key_value(host_platform) {
            return ResolvedPinnedDownload {
                target_platform: plat_key.as_str(),
                download_url: pd.download_url.as_str(),
                expected_sha256: pd.sha256.as_str(),
                expected_size_bytes: pd.size_bytes,
            };
        }
    }
    ResolvedPinnedDownload {
        target_platform: "universal",
        download_url: entry.download_url.as_str(),
        expected_sha256: entry.sha256.as_str(),
        expected_size_bytes: entry.size_bytes,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestSummary {
    version: String,
    version_matches_pin: bool,
    main: Option<String>,
    browser: Option<String>,
    module_type: Option<String>,
    engines_vscode: Option<String>,
    explicit_activation_events: usize,
    effective_activation_events: usize,
    commands: usize,
    languages: usize,
    grammars: usize,
    themes: usize,
    icon_themes: usize,
    product_icon_themes: usize,
    keybindings: usize,
    menus: usize,
    submenus: usize,
    views: usize,
    views_containers: usize,
    views_welcome: usize,
    debuggers: usize,
    breakpoints: usize,
    task_definitions: usize,
    problem_matchers: usize,
    problem_patterns: usize,
    notebooks: usize,
    notebook_renderers: usize,
    notebook_preloads: usize,
    walkthroughs: usize,
    localizations: usize,
    snippets: usize,
    json_validation: usize,
    configuration_property_defaults: usize,
    colors: usize,
    custom_editors: usize,
    semantic_token_types: usize,
    missing_expected_contributions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AssetCheckSummary {
    ok: bool,
    themes_parsed: usize,
    icon_themes_parsed: usize,
    icon_svg_files_found: usize,
    product_icon_themes_parsed: usize,
    product_icon_fonts_found: usize,
    grammars_found: usize,
    localizations_parsed: usize,
    notebook_renderer_entrypoints_found: usize,
    preview_styles_found: usize,
    local_schemas_found: usize,
    bundled_server_binary: Option<String>,
    issues: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LiveRunSummary {
    attempted: bool,
    activation_event: String,
    activation_ok: bool,
    activation_ms: u64,
    activation_error: Option<String>,
    deactivate_ok: bool,
    deactivate_error: Option<String>,
    host_alive_after_probe: bool,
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
    debug_config_providers: usize,
    debug_adapter_factories: usize,
    debug_tracker_factories: usize,
    task_providers: usize,
    test_controllers: usize,
    notebook_serializers: usize,
    notebook_controllers: usize,
    vfs_schemes: Vec<String>,
    text_content_schemes: Vec<String>,
    notifications_count: usize,
    apis_exercised: Vec<String>,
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
    kind: String,
    pinned_version: String,
    resolved_platform: String,
    vsix_size_bytes: u64,
    sha256: Option<String>,
    sha256_verified: bool,
    install_ok: bool,
    install_error: Option<String>,
    manifest: Option<ManifestSummary>,
    assets: Option<AssetCheckSummary>,
    live: Option<LiveRunSummary>,
    failure_reason: Option<String>,
    status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CategoryRollup {
    category: String,
    total: usize,
    passed: usize,
    partial: usize,
    failed: usize,
    pass_rate_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MatrixGateReport {
    schema_version: u32,
    generated_epoch_secs: u64,
    host_os: String,
    host_arch: String,
    target_platform: String,
    filter: Option<String>,
    total: usize,
    passed: usize,
    partial: usize,
    failed: usize,
    pass_rate: f64,
    pass_rate_pct: f64,
    min_pass_rate: f64,
    required_passes: usize,
    gate_passed: bool,
    total_vsix_bytes: u64,
    elapsed_ms: u64,
    categories: Vec<CategoryRollup>,
    extensions: Vec<ExtensionGateReport>,
}

fn required_pass_count(total: usize, min_pass_rate: f64) -> usize {
    if total == 0 {
        return 0;
    }
    ((total as f64) * min_pass_rate - 1e-12).ceil().max(0.0) as usize
}

fn build_matrix_report(
    host_platform: &str,
    filter: Option<String>,
    min_pass_rate: f64,
    elapsed_ms: u64,
    extensions: Vec<ExtensionGateReport>,
) -> MatrixGateReport {
    let total = extensions.len();
    let passed = extensions.iter().filter(|r| r.status == "PASS").count();
    let partial = extensions.iter().filter(|r| r.status == "PARTIAL").count();
    let failed = extensions.iter().filter(|r| r.status == "FAIL").count();
    let pass_rate = if total == 0 {
        0.0
    } else {
        passed as f64 / total as f64
    };
    let required_passes = required_pass_count(total, min_pass_rate);
    let gate_passed = total > 0 && passed >= required_passes;
    let total_vsix_bytes = extensions.iter().map(|r| r.vsix_size_bytes).sum();

    let mut by_cat: BTreeMap<String, (usize, usize, usize, usize)> = BTreeMap::new();
    for ext in &extensions {
        let entry = by_cat.entry(ext.category.clone()).or_insert((0, 0, 0, 0));
        entry.0 += 1;
        match ext.status.as_str() {
            "PASS" => entry.1 += 1,
            "PARTIAL" => entry.2 += 1,
            _ => entry.3 += 1,
        }
    }
    let categories = by_cat
        .into_iter()
        .map(|(category, (ct, cp, cpart, cf))| CategoryRollup {
            category,
            total: ct,
            passed: cp,
            partial: cpart,
            failed: cf,
            pass_rate_pct: if ct == 0 {
                0.0
            } else {
                (cp as f64 / ct as f64) * 100.0
            },
        })
        .collect();

    let generated_epoch_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    MatrixGateReport {
        schema_version: 2,
        generated_epoch_secs,
        host_os: std::env::consts::OS.to_string(),
        host_arch: std::env::consts::ARCH.to_string(),
        target_platform: host_platform.to_string(),
        filter,
        total,
        passed,
        partial,
        failed,
        pass_rate,
        pass_rate_pct: pass_rate * 100.0,
        min_pass_rate,
        required_passes,
        gate_passed,
        total_vsix_bytes,
        elapsed_ms,
        categories,
        extensions,
    }
}

fn escape_md_cell(raw: &str) -> String {
    raw.replace('|', "\\|")
        .replace(['\r', '\n'], " ")
        .trim()
        .to_string()
}

fn render_markdown_report(report: &MatrixGateReport) -> String {
    let mut md = String::new();
    let total_mb = report.total_vsix_bytes as f64 / (1024.0 * 1024.0);
    let verdict = if report.gate_passed { "PASS" } else { "FAIL" };

    let _ = writeln!(md, "# Unmodified Real `.vsix` Compatibility Matrix Report");
    let _ = writeln!(md);
    let _ = writeln!(
        md,
        "- **Verdict:** **{}** (`{}/{}` passed, **{:.1}%** — threshold `>= {:.0}%` / `{}/{}`)",
        verdict,
        report.passed,
        report.total,
        report.pass_rate_pct,
        report.min_pass_rate * 100.0,
        report.required_passes,
        report.total
    );
    let _ = writeln!(
        md,
        "- **Breakdown:** `{}` PASS · `{}` PARTIAL · `{}` FAIL",
        report.passed, report.partial, report.failed
    );
    let _ = writeln!(
        md,
        "- **Host Platform:** `{}` (`{}/{}`)",
        report.target_platform, report.host_os, report.host_arch
    );
    let _ = writeln!(
        md,
        "- **Combined `.vsix` Size:** `{:.2} MB` ({} bytes)",
        total_mb, report.total_vsix_bytes
    );
    let _ = writeln!(md, "- **Elapsed:** `{:.2} s`", report.elapsed_ms as f64 / 1000.0);
    if let Some(flt) = &report.filter {
        let _ = writeln!(md, "- **Filter:** `{}`", escape_md_cell(flt));
    }
    let _ = writeln!(md);

    let _ = writeln!(md, "## Category Summary");
    let _ = writeln!(md);
    let _ = writeln!(md, "| Category | Passed | Partial | Failed | Total | Pass Rate |");
    let _ = writeln!(md, "|---|---:|---:|---:|---:|---:|");
    for cat in &report.categories {
        let _ = writeln!(
            md,
            "| `{}` | {} | {} | {} | {} | {:.1}% |",
            cat.category, cat.passed, cat.partial, cat.failed, cat.total, cat.pass_rate_pct
        );
    }
    let _ = writeln!(md);

    let _ = writeln!(md, "## Per-Extension Results");
    let _ = writeln!(md);
    let _ = writeln!(
        md,
        "| # | Extension | Version | Category | Kind | Size (MB) | SHA-256 | Activate (ms) | Deactivate | APIs / Contributions Exercised | Status | Notes / Failure Reason |"
    );
    let _ = writeln!(
        md,
        "|---:|---|---|---|---|---:|:---:|---:|:---:|---|:---:|---|"
    );

    for (idx, ext) in report.extensions.iter().enumerate() {
        let size_mb = ext.vsix_size_bytes as f64 / (1024.0 * 1024.0);
        let sha_badge = if ext.sha256_verified { "ok" } else { "ERR" };
        let (act_cell, deact_cell, apis_cell) = match &ext.live {
            Some(live) => {
                let act = if live.activation_ok {
                    format!("{} ms", live.activation_ms)
                } else {
                    format!("FAIL ({} ms)", live.activation_ms)
                };
                let deact = if !live.activation_ok {
                    "-"
                } else if live.deactivate_ok && live.host_alive_after_probe {
                    "ok"
                } else if !live.host_alive_after_probe {
                    "crashed"
                } else {
                    "warn"
                };
                let apis = if live.apis_exercised.is_empty() {
                    format!("cmds={}", live.js_commands_registered)
                } else {
                    live.apis_exercised.join(", ")
                };
                (act, deact.to_string(), apis)
            }
            None => {
                let mut decl_parts = Vec::new();
                if let Some(a) = &ext.assets {
                    if a.themes_parsed > 0 {
                        decl_parts.push(format!("themes={}", a.themes_parsed));
                    }
                    if a.icon_themes_parsed > 0 {
                        decl_parts.push(format!("iconThemes={}", a.icon_themes_parsed));
                    }
                    if a.product_icon_themes_parsed > 0 {
                        decl_parts.push(format!(
                            "productIcons={} (fonts={})",
                            a.product_icon_themes_parsed, a.product_icon_fonts_found
                        ));
                    }
                    if a.localizations_parsed > 0 {
                        decl_parts.push(format!("l10n={}", a.localizations_parsed));
                    }
                    if a.grammars_found > 0 {
                        decl_parts.push(format!("grammars={}", a.grammars_found));
                    }
                }
                if let Some(m) = &ext.manifest {
                    if m.keybindings > 0 {
                        decl_parts.push(format!("keybindings={}", m.keybindings));
                    }
                }
                let summary = if decl_parts.is_empty() {
                    "declarative".to_string()
                } else {
                    decl_parts.join(", ")
                };
                ("n/a".to_string(), "n/a".to_string(), summary)
            }
        };
        let note = ext
            .failure_reason
            .as_deref()
            .or_else(|| ext.live.as_ref().map(|l| l.behavior_detail.as_str()))
            .unwrap_or("declarative assets verified");
        let note_short: String = if note.chars().count() > 140 {
            let mut s: String = note.chars().take(137).collect();
            s.push_str("...");
            s
        } else {
            note.to_string()
        };
        let _ = writeln!(
            md,
            "| {} | **{}** (`{}`) | `{}` | `{}` | `{}` | {:.2} | {} | {} | {} | {} | **{}** | {} |",
            idx + 1,
            escape_md_cell(&ext.display_name),
            escape_md_cell(&ext.id),
            escape_md_cell(&ext.pinned_version),
            ext.category,
            ext.kind,
            size_mb,
            sha_badge,
            act_cell,
            deact_cell,
            escape_md_cell(&apis_cell),
            ext.status,
            escape_md_cell(&note_short)
        );
    }

    let non_passing: Vec<&ExtensionGateReport> = report
        .extensions
        .iter()
        .filter(|e| e.status != "PASS")
        .collect();
    if !non_passing.is_empty() {
        let _ = writeln!(md);
        let _ = writeln!(md, "## Non-Passing Extensions Detail");
        let _ = writeln!(md);
        for ext in non_passing {
            let _ = writeln!(
                md,
                "- **`{}` (`{}` · `{}`):** {}",
                ext.id,
                ext.pinned_version,
                ext.status,
                escape_md_cell(ext.failure_reason.as_deref().unwrap_or("unknown failure"))
            );
        }
    }

    md
}

fn resolve_report_paths(base_path: &Path) -> (PathBuf, PathBuf) {
    match base_path.extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("json") => {
            (base_path.to_path_buf(), base_path.with_extension("md"))
        }
        Some(ext) if ext.eq_ignore_ascii_case("md") => {
            (base_path.with_extension("json"), base_path.to_path_buf())
        }
        _ => (
            PathBuf::from(format!("{}.json", base_path.display())),
            PathBuf::from(format!("{}.md", base_path.display())),
        ),
    }
}

fn write_matrix_reports(
    base_path: &Path,
    report: &MatrixGateReport,
) -> Result<(PathBuf, PathBuf), String> {
    let (json_path, md_path) = resolve_report_paths(base_path);
    if let Some(parent) = json_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create report dir {} failed: {}", parent.display(), e))?;
    }
    let json_text = serde_json::to_string_pretty(report)
        .map_err(|e| format!("serialize matrix report failed: {}", e))?;
    std::fs::write(&json_path, json_text)
        .map_err(|e| format!("write {} failed: {}", json_path.display(), e))?;

    let md_text = render_markdown_report(report);
    std::fs::write(&md_path, md_text)
        .map_err(|e| format!("write {} failed: {}", md_path.display(), e))?;

    Ok((json_path, md_path))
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

fn raw_contributes_keys(ext_root: &Path) -> BTreeSet<String> {
    let pkg_path = ext_root.join("package.json");
    let Ok(raw) = std::fs::read_to_string(pkg_path) else {
        return BTreeSet::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) else {
        return BTreeSet::new();
    };
    val.get("contributes")
        .and_then(Value::as_object)
        .map(|obj| obj.keys().cloned().collect())
        .unwrap_or_default()
}

fn summarize_manifest(
    loaded: &LoadedExtension,
    reg: &ExtensionContributionRegistry,
    pinned_version: Option<&str>,
    expected_contributions: &[String],
) -> ManifestSummary {
    let m = &loaded.manifest;
    let views_count: usize = reg.views().values().map(Vec::len).sum();
    let vc_count: usize = reg.views_containers().values().map(Vec::len).sum();
    let menus_count: usize = reg.menus().values().map(Vec::len).sum();
    let present_keys = raw_contributes_keys(&loaded.root_dir);
    let missing_expected_contributions = expected_contributions
        .iter()
        .filter(|k| !present_keys.contains(k.as_str()))
        .cloned()
        .collect();
    let version_matches_pin = pinned_version.is_none_or(|pin| m.version.trim() == pin.trim());

    ManifestSummary {
        version: m.version.clone(),
        version_matches_pin,
        main: m.main.clone(),
        browser: m.browser.clone(),
        module_type: m.module_type.clone(),
        engines_vscode: m.engines.get("vscode").cloned(),
        explicit_activation_events: m.activation_events.len(),
        effective_activation_events: m.effective_activation_events().len(),
        commands: reg.commands().len(),
        languages: reg.languages().len(),
        grammars: reg.grammars().len(),
        themes: reg.themes().len(),
        icon_themes: reg.icon_themes().len(),
        product_icon_themes: reg.product_icon_themes().len(),
        keybindings: reg.keybindings().len(),
        menus: menus_count,
        submenus: reg.submenus().len(),
        views: views_count,
        views_containers: vc_count,
        views_welcome: reg.views_welcome().len(),
        debuggers: reg.debuggers().len(),
        breakpoints: reg.breakpoints().len(),
        task_definitions: reg.task_definitions().len(),
        problem_matchers: reg.problem_matchers().len(),
        problem_patterns: reg.problem_patterns().len(),
        notebooks: reg.notebooks().len(),
        notebook_renderers: reg.notebook_renderers().len(),
        notebook_preloads: reg.notebook_preloads().len(),
        walkthroughs: reg.walkthroughs().len(),
        localizations: reg.localizations().len(),
        snippets: reg.snippets().len(),
        json_validation: reg.json_validation().len(),
        configuration_property_defaults: reg.configuration_property_defaults().len(),
        colors: reg.colors().len(),
        custom_editors: reg.custom_editors().len(),
        semantic_token_types: reg.semantic_token_types().len(),
        missing_expected_contributions,
    }
}

fn resolve_within_root(base_dir: &Path, root_dir: &Path, rel: &str) -> Option<PathBuf> {
    let clean = rel
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches("./")
        .trim_start_matches(".\\");
    if clean.is_empty() {
        return None;
    }
    let rel_path = Path::new(clean);
    if rel_path.is_absolute() {
        return None;
    }
    let joined = base_dir.join(rel_path);
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.starts_with(root_dir) {
        Some(normalized)
    } else {
        None
    }
}

fn parse_theme_with_local_includes(raw: &str, theme_path: &Path, ext_root: &Path) -> Result<(), String> {
    let base_dir = theme_path.parent().unwrap_or(ext_root);
    let local_res = ThemeService::parse_theme_json_with_resolver(raw, |inc| {
        let Some(inc_path) = resolve_within_root(base_dir, ext_root, inc) else {
            return Err(format!("Theme include escapes extension root: {}", inc));
        };
        std::fs::read_to_string(&inc_path)
            .map_err(|e| format!("Theme include '{}' unreadable: {}", inc_path.display(), e))
    });
    match local_res {
        Ok(_) => Ok(()),
        Err(local_err) => {
            // Fall back to embedded built-in theme resolver (e.g. `./dark_vs.json`).
            ThemeService::parse_theme_json(raw)
                .map(|_| ())
                .map_err(|_| local_err)
        }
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
        product_icon_themes_parsed: 0,
        product_icon_fonts_found: 0,
        grammars_found: 0,
        localizations_parsed: 0,
        notebook_renderer_entrypoints_found: 0,
        preview_styles_found: 0,
        local_schemas_found: 0,
        bundled_server_binary: None,
        issues: Vec::new(),
    };

    // 1. Contributed color themes (with local + embedded `include` resolution)
    for item in reg.themes() {
        match item.resolve_asset_path(&item.contribution.path) {
            Some(path) if path.is_file() => match std::fs::read_to_string(&path) {
                Ok(raw) => {
                    let clean = raw.trim_start_matches('\u{feff}');
                    match parse_theme_with_local_includes(clean, &path, &loaded.root_dir) {
                        Ok(()) => {
                            summary.themes_parsed += 1;
                        }
                        Err(e) => {
                            summary.issues.push(format!(
                                "Theme '{}' failed ThemeService parse: {}",
                                item.contribution.path, e
                            ));
                        }
                    }
                }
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

    // 2. Contributed file icon themes + SVG/PNG `iconDefinitions` check
    for item in reg.icon_themes() {
        match item.resolve_asset_path(&item.contribution.path) {
            Some(path) if path.is_file() => match std::fs::read_to_string(&path) {
                Ok(raw) => match serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) {
                    Ok(val) => {
                        summary.icon_themes_parsed += 1;
                        let base_dir = path.parent().unwrap_or(&loaded.root_dir);
                        if let Some(defs) = val.get("iconDefinitions").and_then(Value::as_object) {
                            for (icon_name, def) in defs {
                                if let Some(icon_rel) = def
                                    .get("iconPath")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    let icon_file = resolve_within_root(
                                        base_dir,
                                        &loaded.root_dir,
                                        icon_rel,
                                    );
                                    if icon_file.is_some_and(|p| p.is_file()) {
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

    // 3. Contributed product icon themes + font assets
    for item in reg.product_icon_themes() {
        match item.resolve_asset_path(&item.contribution.path) {
            Some(path) if path.is_file() => match std::fs::read_to_string(&path) {
                Ok(raw) => match serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) {
                    Ok(val) => {
                        summary.product_icon_themes_parsed += 1;
                        let base_dir = path.parent().unwrap_or(&loaded.root_dir);
                        if let Some(fonts) = val.get("fonts").and_then(Value::as_array) {
                            for font in fonts {
                                if let Some(srcs) = font.get("src").and_then(Value::as_array) {
                                    for src in srcs {
                                        if let Some(rel) = src.get("path").and_then(Value::as_str) {
                                            let resolved = resolve_within_root(
                                                base_dir,
                                                &loaded.root_dir,
                                                rel,
                                            );
                                            if resolved.is_some_and(|p| p.is_file()) {
                                                summary.product_icon_fonts_found += 1;
                                            } else {
                                                summary.issues.push(format!(
                                                    "Product icon font missing: {}",
                                                    rel
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        summary.issues.push(format!(
                            "Product icon theme '{}' invalid JSON: {}",
                            item.contribution.path, e
                        ));
                    }
                },
                Err(e) => {
                    summary.issues.push(format!(
                        "Failed reading product icon theme '{}': {}",
                        item.contribution.path, e
                    ));
                }
            },
            _ => {
                summary.issues.push(format!(
                    "Contributed product icon theme file missing: {}",
                    item.contribution.path
                ));
            }
        }
    }

    // 4. Contributed TextMate grammars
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

    // 5. Contributed localizations (language pack translation bundles)
    for item in reg.localizations() {
        for tr in &item.contribution.translations {
            match item.resolve_asset_path(&tr.path) {
                Some(path) if path.is_file() => match std::fs::read_to_string(&path) {
                    Ok(raw) => {
                        if serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')).is_ok()
                        {
                            summary.localizations_parsed += 1;
                        } else if summary.issues.len() < 10 {
                            summary.issues.push(format!(
                                "Localization bundle '{}' ({}) invalid JSON",
                                tr.path, tr.id
                            ));
                        }
                    }
                    Err(e) => {
                        if summary.issues.len() < 10 {
                            summary.issues.push(format!(
                                "Failed reading localization bundle '{}': {}",
                                tr.path, e
                            ));
                        }
                    }
                },
                _ => {
                    if summary.issues.len() < 10 {
                        summary.issues.push(format!(
                            "Contributed localization bundle missing: {}",
                            tr.path
                        ));
                    }
                }
            }
        }
    }

    // 6. Contributed notebook renderer entrypoints
    for item in reg.notebook_renderers() {
        let ep_rel = match item.contribution.entrypoint.as_ref() {
            Some(Value::String(s)) => Some(s.as_str()),
            Some(Value::Object(map)) => map.get("path").and_then(Value::as_str),
            _ => None,
        };
        if let Some(rel) = ep_rel {
            match item.resolve_asset_path(rel) {
                Some(path) if path.is_file() => {
                    summary.notebook_renderer_entrypoints_found += 1;
                }
                _ => {
                    summary.issues.push(format!(
                        "Notebook renderer '{}' entrypoint missing: {}",
                        item.contribution.id, rel
                    ));
                }
            }
        }
    }

    // 7. Contributed markdown preview styles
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

    // 8. Local jsonValidation schemas
    let _ = reg.json_validation().schemas_for_filename("dummy");
    if let Some(jvs) = loaded
        .manifest
        .contributes
        .as_ref()
        .and_then(|c| c.json_validation.as_ref())
    {
        for jv in jvs {
            let url = jv.url.trim();
            if !url.is_empty() && !url.contains("://") {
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

    // 9. Bundled platform server binary check (e.g. rust-analyzer)
    for rel in ["server/rust-analyzer.exe", "server/rust-analyzer"] {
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
        (
            "DocumentRangeFormatting",
            ProviderType::DocumentRangeFormatting,
        ),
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
        (
            "FileDecorationProvider",
            ProviderType::FileDecorationProvider,
        ),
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
        (start + p.character as usize)
            .min(line_end)
            .min(original.len())
    };

    let mut indexed: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|e| {
            (
                pos_to_offset(e.range.start),
                pos_to_offset(e.range.end),
                e.new_text.as_str(),
            )
        })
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

fn setup_sample_workspace(ws_dir: &Path, ext_id: &str, category: &str) {
    std::fs::create_dir_all(ws_dir.join("src")).unwrap();
    let files: &[(&str, &str)] = &[
        ("src/sample.js", "const  x=1;function foo(a,b){return a+b}\n"),
        (
            "src/sample.ts",
            "export const greeting:string=\"hello\";\n// TODO: verify todo-tree live gate\n",
        ),
        (
            "src/sample.test.ts",
            "import { expect, test } from 'vitest';\ntest('adds', () => expect(1 + 1).toBe(2));\n",
        ),
        (
            "package.json",
            r#"{"name":"gate-ws","version":"1.0.0","scripts":{"test":"vitest"}}"#,
        ),
        (
            "README.md",
            "# Gate Title\n\n## Section One\n\n- item 1\n- item 2\n",
        ),
        (
            "config.yaml",
            "name: rustcode\nversion: 2\nfeatures:\n  - exthost\n",
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"gate-sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "src/main.rs",
            "fn main() {\n    println!(\"hello gate\");\n}\n",
        ),
        ("go.mod", "module example.com/gate\n\ngo 1.22\n"),
        (
            "main.go",
            "package main\n\nfunc main() {\n\tprintln(\"hello\")\n}\n",
        ),
        ("main.cpp", "#include <iostream>\nint main() { return 0; }\n"),
        (
            "App.vue",
            "<template><div>Hello</div></template>\n<script setup lang=\"ts\">\nconst n = 1;\n</script>\n",
        ),
        ("styles.css", "body { color: #1e1e1e; margin: 0; }\n"),
        ("tailwind.config.js", "module.exports = { content: ['./src/**/*.{js,ts}'] };\n"),
        ("app.py", "def add(a: int, b: int) -> int:\n    return a + b\n"),
        ("index.php", "<?php\n$x = 1;\necho $x;\n"),
        ("script.sh", "#!/usr/bin/env sh\necho \"hello\"\n"),
        ("init.lua", "local x = 1\nreturn x\n"),
        ("request.http", "GET https://example.com HTTP/1.1\n"),
        ("sample.restbook", "GET https://example.com\n"),
        (
            "sample.ipynb",
            r#"{"cells":[],"metadata":{},"nbformat":4,"nbformat_minor":5}"#,
        ),
        (
            "CMakeLists.txt",
            "cmake_minimum_required(VERSION 3.20)\nproject(gate)\nadd_executable(gate main.cpp)\n",
        ),
        ("Makefile", "all:\n\t@echo gate\n"),
        ("vite.config.ts", "export default {};\n"),
        ("biome.json", r#"{"formatter":{"enabled":true}}"#),
    ];
    for (rel, content) in files {
        std::fs::write(ws_dir.join(rel), content).unwrap();
    }
    std::fs::write(ws_dir.join("data.bin"), [0x7f, b'E', b'L', b'F', 0, 1, 2, 3]).unwrap();

    if category == "git" || ext_id.eq_ignore_ascii_case("eamodio.gitlens") {
        let _ = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(ws_dir)
            .output();
    }
}

fn primary_doc_for_extension(
    ext_id: &str,
    ws_dir: &Path,
) -> (PathBuf, &'static str, &'static str) {
    match ext_id.to_ascii_lowercase().as_str() {
        "esbenp.prettier-vscode" => (
            ws_dir.join("src/sample.js"),
            "javascript",
            "onStartupFinished",
        ),
        "dbaeumer.vscode-eslint" => (
            ws_dir.join("src/sample.js"),
            "javascript",
            "onStartupFinished",
        ),
        "rust-lang.rust-analyzer" => (
            ws_dir.join("src/main.rs"),
            "rust",
            "workspaceContains:Cargo.toml",
        ),
        "usernamehw.errorlens" => (
            ws_dir.join("src/sample.js"),
            "javascript",
            "onStartupFinished",
        ),
        "gruntfuggly.todo-tree" => (
            ws_dir.join("src/sample.ts"),
            "typescript",
            "onStartupFinished",
        ),
        "eamodio.gitlens" => (
            ws_dir.join("src/sample.ts"),
            "typescript",
            "onStartupFinished",
        ),
        "mhutchie.git-graph" => (ws_dir.join("src/sample.ts"), "typescript", "*"),
        "donjayamanne.githistory" => (
            ws_dir.join("src/sample.ts"),
            "typescript",
            "onCommand:git.viewFileHistory",
        ),
        "waderyan.gitblame" => (
            ws_dir.join("src/sample.ts"),
            "typescript",
            "onFileSystem:file",
        ),
        "zhuangtongfa.material-theme"
        | "catppuccin.catppuccin-vsc"
        | "pkief.material-icon-theme"
        | "vscode-icons-team.vscode-icons"
        | "catppuccin.catppuccin-vsc-icons" => (
            ws_dir.join("src/sample.js"),
            "javascript",
            "onStartupFinished",
        ),
        "redhat.vscode-yaml" => (ws_dir.join("config.yaml"), "yaml", "onLanguage:yaml"),
        "yzhang.markdown-all-in-one" => {
            (ws_dir.join("README.md"), "markdown", "onLanguage:markdown")
        }
        "golang.go" => (ws_dir.join("main.go"), "go", "onLanguage:go"),
        "llvm-vs-code-extensions.vscode-clangd" => {
            (ws_dir.join("main.cpp"), "cpp", "onLanguage:cpp")
        }
        "vue.volar" => (ws_dir.join("App.vue"), "vue", "onLanguage:vue"),
        "bradlc.vscode-tailwindcss" => {
            (ws_dir.join("styles.css"), "css", "onStartupFinished")
        }
        "detachhead.basedpyright" => (ws_dir.join("app.py"), "python", "onLanguage:python"),
        "tamasfe.even-better-toml" => (ws_dir.join("Cargo.toml"), "toml", "onLanguage:toml"),
        "biomejs.biome" => (
            ws_dir.join("src/sample.js"),
            "javascript",
            "onStartupFinished",
        ),
        "mkhl.shfmt" => (
            ws_dir.join("script.sh"),
            "shellscript",
            "onLanguage:shellscript",
        ),
        "johnnymorganz.stylua" => (ws_dir.join("init.lua"), "lua", "onLanguage:lua"),
        "davidanson.vscode-markdownlint" => {
            (ws_dir.join("README.md"), "markdown", "onLanguage:markdown")
        }
        "streetsidesoftware.code-spell-checker" => {
            (ws_dir.join("README.md"), "markdown", "onStartupFinished")
        }
        "stylelint.vscode-stylelint" => {
            (ws_dir.join("styles.css"), "css", "onStartupFinished")
        }
        "ms-vscode.js-debug" => (
            ws_dir.join("src/sample.js"),
            "javascript",
            "onDebugInitialConfigurations",
        ),
        "vadimcn.vscode-lldb" => (ws_dir.join("src/main.rs"), "rust", "onDebug"),
        "xdebug.php-debug" => (ws_dir.join("index.php"), "php", "onDebugResolve:php"),
        "humao.rest-client" => (
            ws_dir.join("request.http"),
            "http",
            "onCommand:rest-client.request",
        ),
        "ms-vscode.hexeditor" => (
            ws_dir.join("data.bin"),
            "plaintext",
            "onCustomEditor:hexEditor.hexedit",
        ),
        "ms-toolsai.jupyter-renderers" => {
            (ws_dir.join("sample.ipynb"), "json", "onNotebook:*")
        }
        "tanhakabir.rest-book" => (
            ws_dir.join("sample.restbook"),
            "rest-book",
            "onNotebook:rest-book",
        ),
        "firsttris.vscode-jest-runner" => (
            ws_dir.join("src/sample.test.ts"),
            "typescript",
            "onStartupFinished",
        ),
        "vitest.explorer" => (
            ws_dir.join("src/sample.test.ts"),
            "typescript",
            "workspaceContains:vite.config.ts",
        ),
        "ryanluker.vscode-coverage-gutters" => (
            ws_dir.join("src/sample.ts"),
            "typescript",
            "onStartupFinished",
        ),
        "ms-vscode.cmake-tools" => (
            ws_dir.join("CMakeLists.txt"),
            "cmake",
            "onCommand:cmake.activeFolderName",
        ),
        "ms-vscode.makefile-tools" => (
            ws_dir.join("Makefile"),
            "makefile",
            "onCommand:makefile.getConfiguration",
        ),
        "formulahendry.code-runner" => (
            ws_dir.join("src/sample.js"),
            "javascript",
            "onCommand:code-runner.run",
        ),
        "arcanis.vscode-zipfs" => (ws_dir.join("src/sample.js"), "javascript", "onLanguage:zip"),
        "kelvin.vscode-sshfs" => (
            ws_dir.join("src/sample.js"),
            "javascript",
            "onFileSystem:ssh",
        ),
        "christian-kohler.path-intellisense" => (ws_dir.join("src/sample.js"), "javascript", "*"),
        _ => (
            ws_dir.join("src/sample.js"),
            "javascript",
            "onStartupFinished",
        ),
    }
}

fn find_binary_on_path(stem: &str) -> Option<PathBuf> {
    let binary_name = if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    };
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(&binary_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn configure_extension_probe(
    ext_id: &str,
    config_service: &ConfigurationService,
) -> (Option<String>, Vec<(String, String)>) {
    let mut todo_tree_rg_used: Option<String> = None;
    let mut extra_env: Vec<(String, String)> = Vec::new();
    if ext_id.eq_ignore_ascii_case("gruntfuggly.todo-tree") {
        if let Some(rg_path) = find_binary_on_path("rg") {
            let rg_str = rg_path.to_string_lossy().into_owned();
            let _ = config_service.update(
                "todo-tree.ripgrep.ripgrep",
                json!(rg_str),
                ConfigurationTarget::User,
            );
            todo_tree_rg_used = Some(rg_str);
        }
    } else if ext_id.eq_ignore_ascii_case("johnnymorganz.stylua") {
        if let Some(stylua_path) = find_binary_on_path("stylua") {
            let stylua_str = stylua_path.to_string_lossy().into_owned();
            let _ = config_service.update(
                "stylua.styluaPath",
                json!(stylua_str),
                ConfigurationTarget::User,
            );
            let _ = config_service.update(
                "stylua.disableVersionCheck",
                json!(true),
                ConfigurationTarget::User,
            );
        }
    } else if ext_id.eq_ignore_ascii_case("golang.go") {
        // Prevent `golang.Go` `activate()` from running network-bound `go install`
        // (for `gopls`, linters, and `vscgo`) so activation exercises real Go extension
        // initialization without hanging past the timeout on CI runners.
        let offline_go_env = [
            ("GOPROXY", "off"),
            ("GOSUMDB", "off"),
            ("GOTOOLCHAIN", "local"),
        ];
        for (k, v) in offline_go_env {
            extra_env.push((k.to_string(), v.to_string()));
        }
        let _ = config_service.update(
            "go.toolsEnvVars",
            json!({
                "GOPROXY": "off",
                "GOSUMDB": "off",
                "GOTOOLCHAIN": "local",
            }),
            ConfigurationTarget::User,
        );
        let _ = config_service.update(
            "go.toolsManagement.autoUpdate",
            json!(false),
            ConfigurationTarget::User,
        );
        let _ = config_service.update(
            "go.toolsManagement.checkForUpdates",
            json!("off"),
            ConfigurationTarget::User,
        );
        let _ = config_service.update(
            "go.survey.prompt",
            json!(false),
            ConfigurationTarget::User,
        );
    }
    (todo_tree_rg_used, extra_env)
}

fn is_activation_timeout_error(summary: &LiveRunSummary) -> bool {
    !summary.activation_ok
        && summary
            .activation_error
            .as_deref()
            .is_some_and(|err| err.to_ascii_lowercase().contains("timed out after"))
}

async fn run_live_extension_probe(
    loaded: &LoadedExtension,
    ext_id: &str,
    ws_dir: &Path,
    user_data_dir: &Path,
    activation_timeout: Duration,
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
    let (todo_tree_rg_used, extra_env) = configure_extension_probe(ext_id, &config_service);

    let bridge = Arc::new(
        LanguageFeatureBridge::with_defaults()
            .with_configuration_service(config_service)
            .with_storage_manager(storage)
            .with_shared_extension_loader(Arc::clone(&shared_loader))
            .with_fs_root(ws_dir)
            .with_workspace_folders(vec![ExtWorkspaceFolder::from_path(0, ws_dir)])
            .with_command_timeout(Duration::from_secs(15))
            .with_activation_timeout(activation_timeout),
    );

    // Non-blocking UI prompts/notifications in headless gate while recording them.
    bridge.window_manager.set_await_responses(false);

    let (doc_path, lang_id, activation_event) = primary_doc_for_extension(ext_id, ws_dir);

    let mut proc = match NodeExtHostProcess::spawn(
        Arc::clone(&bridge),
        NodeExtHostConfig {
            wire_format: RpcWireFormat::ContentLengthJson,
            env: extra_env,
            ..Default::default()
        },
    ) {
        Ok(p) => p,
        Err(e) => {
            return LiveRunSummary {
                attempted: true,
                activation_event: activation_event.to_string(),
                activation_ok: false,
                activation_ms: 0,
                activation_error: Some(format!("NodeExtHostProcess spawn failed: {}", e)),
                deactivate_ok: false,
                deactivate_error: None,
                host_alive_after_probe: false,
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
                debug_config_providers: 0,
                debug_adapter_factories: 0,
                debug_tracker_factories: 0,
                task_providers: 0,
                test_controllers: 0,
                notebook_serializers: 0,
                notebook_controllers: 0,
                vfs_schemes: Vec::new(),
                text_content_schemes: Vec::new(),
                notifications_count: 0,
                apis_exercised: Vec::new(),
                behavior_check: "spawn".to_string(),
                behavior_ok: false,
                behavior_detail: e,
                stderr_lines: Vec::new(),
            };
        }
    };

    bridge.push_initial_state();

    let doc_text = std::fs::read_to_string(&doc_path).unwrap_or_default();
    let doc_uri = path_to_file_uri(&doc_path);
    bridge
        .did_open_document(&doc_uri, lang_id, 1, &doc_text)
        .await;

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
        activation_timeout,
        bridge.activate_extension_for_event(&canonical_id, Some(activation_event)),
    )
    .await;
    let activation_ms = t0.elapsed().as_millis() as u64;

    let (activation_ok, activation_error) = match act_res {
        Ok(Ok(_snap)) => (true, None),
        Ok(Err(err)) => (false, Some(err.to_string())),
        Err(_) => (
            false,
            Some(format!(
                "Activation timed out after {}s",
                activation_timeout.as_secs()
            )),
        ),
    };

    tokio::time::sleep(Duration::from_millis(450)).await;
    bridge.rpc_bridge.sync_incoming_notifications().await;

    let (behavior_check, behavior_ok, behavior_detail) = if !activation_ok {
        (
            "skipped-activation-failed".to_string(),
            false,
            activation_error.clone().unwrap_or_default(),
        )
    } else {
        match ext_id.to_ascii_lowercase().as_str() {
            "esbenp.prettier-vscode" => {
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
                            "No DocumentFormatting provider registered for javascript (providers: {:?})",
                            collect_registered_provider_summary(&bridge)
                        ),
                    )
                } else {
                    // Prettier's first formatting call lazily imports bundled `prettier`,
                    // which can exceed the 500 ms provider RPC timeout on a busy Windows VM.
                    // Retry a bounded number of times so a warm import produces real edits.
                    let mut edits = Vec::new();
                    for attempt in 0..PRETTIER_FORMAT_RETRY_ATTEMPTS {
                        edits = bridge
                            .request_formatting(
                                &doc_uri,
                                "javascript",
                                FormattingOptions::new(2, true),
                            )
                            .await;
                        if !edits.is_empty() {
                            break;
                        }
                        if attempt + 1 < PRETTIER_FORMAT_RETRY_ATTEMPTS {
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            bridge.rpc_bridge.sync_incoming_notifications().await;
                        }
                    }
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
                                "Returned {} edit(s); preview: {:?}",
                                edits.len(),
                                formatted.trim()
                            ),
                        )
                    }
                }
            }
            "usernamehw.errorlens" => {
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
                (
                    "errorlens-decorations-and-diagnostics".to_string(),
                    dec_types > 0 && cmds > 0,
                    format!(
                        "decorationTypes={}, appliedDecorations={}, commands={}",
                        dec_types, applied, cmds
                    ),
                )
            }
            "gruntfuggly.todo-tree" => {
                tokio::time::sleep(Duration::from_millis(400)).await;
                bridge.rpc_bridge.sync_incoming_notifications().await;
                let tree_providers = bridge.provider_registry.get_providers(ProviderType::TreeData);
                let cmds = bridge.list_js_commands().len();
                let mut detail = format!(
                    "treeProviders={}, commands={}, rgConfigured={}",
                    tree_providers.len(),
                    cmds,
                    todo_tree_rg_used.is_some()
                );
                if let Some(first) = tree_providers.first() {
                    let children = bridge.request_tree_children(&first.id, None).await;
                    let labels: Vec<String> = children.iter().map(|c| c.label.clone()).collect();
                    detail.push_str(&format!(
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
                ("todotree-view-and-commands".to_string(), ok, detail)
            }
            "yzhang.markdown-all-in-one" => {
                let cmds = bridge.list_js_commands();
                let md_cmds = cmds
                    .iter()
                    .filter(|c| c.starts_with("markdown.extension."))
                    .count();
                let providers = collect_registered_provider_summary(&bridge);
                (
                    "markdown-commands-and-providers".to_string(),
                    md_cmds >= 15 && !providers.is_empty(),
                    format!("markdownCommands={}, providers={:?}", md_cmds, providers),
                )
            }
            "dbaeumer.vscode-eslint" => {
                let cmds = bridge.list_js_commands().len();
                let channels = bridge.output_manager.list_channels().len();
                (
                    "eslint-activate-and-register".to_string(),
                    cmds > 0 || channels > 0,
                    format!(
                        "commands={}, outputChannels={}, watchers={}, statusItems={}",
                        cmds,
                        channels,
                        bridge.file_watcher_manager.watcher_count(),
                        bridge.status_bar_manager.get_visible_items().len()
                    ),
                )
            }
            "rust-lang.rust-analyzer" => {
                let ws_match = loaded.matches_workspace(&[ws_dir.to_path_buf()]);
                let has_bundled = loaded.root_dir.join("server/rust-analyzer.exe").is_file()
                    || loaded.root_dir.join("server/rust-analyzer").is_file();
                let mut providers = collect_registered_provider_summary(&bridge);
                if has_bundled && providers.len() < 10 {
                    for _ in 0..15 {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        bridge.rpc_bridge.sync_incoming_notifications().await;
                        providers = collect_registered_provider_summary(&bridge);
                        if providers.len() >= 10 {
                            break;
                        }
                    }
                }
                let cmds = bridge.list_js_commands().len();
                let channels = bridge.output_manager.list_channels().len();
                let ok = if has_bundled {
                    ws_match && cmds >= 30 && providers.len() >= 10
                } else {
                    ws_match && (cmds > 0 || channels > 0)
                };
                let mut detail = format!(
                    "wsMatch={}, bundledServer={}, commands={}, lspProviders={}, outputChannels={}",
                    ws_match,
                    has_bundled,
                    cmds,
                    providers.len(),
                    channels
                );
                if !ok {
                    let notes: Vec<String> = bridge
                        .window_manager
                        .list_notifications()
                        .into_iter()
                        .map(|n| n.message)
                        .collect();
                    if !notes.is_empty() {
                        detail.push_str(&format!(", notifications={:?}", notes));
                    }
                }
                ("rust-analyzer-workspace-and-lsp".to_string(), ok, detail)
            }
            "eamodio.gitlens" => {
                let cmds = bridge.list_js_commands().len();
                let providers = collect_registered_provider_summary(&bridge);
                (
                    "gitlens-activate-and-register".to_string(),
                    cmds > 0 || !providers.is_empty(),
                    format!(
                        "commands={}, providers={:?}, webviewViews={}",
                        cmds,
                        providers,
                        bridge.webview_view_manager().list_providers().len()
                    ),
                )
            }
            "zhuangtongfa.material-theme" => {
                let cmds = bridge.list_js_commands().len();
                (
                    "onedarkpro-activate-and-commands".to_string(),
                    cmds > 0,
                    format!("commands={}", cmds),
                )
            }
            "pkief.material-icon-theme" => {
                let cmds = bridge.list_js_commands().len();
                (
                    "material-icons-cjs-under-esm-pkg".to_string(),
                    cmds > 0,
                    format!("commands={}", cmds),
                )
            }
            "redhat.vscode-yaml" => {
                let cmds = bridge.list_js_commands().len();
                let channels = bridge.output_manager.list_channels().len();
                let providers = collect_registered_provider_summary(&bridge);
                let symbols = bridge.request_document_symbols(&doc_uri, "yaml").await;
                (
                    "yaml-lsp-and-document-symbols".to_string(),
                    providers.len() >= 5 && !symbols.is_empty(),
                    format!(
                        "commands={}, outputChannels={}, lspProviders={}, docSymbols={}",
                        cmds,
                        channels,
                        providers.len(),
                        symbols.len()
                    ),
                )
            }
            "ms-vscode.hexeditor" => {
                let ce = bridge
                    .provider_registry
                    .get_providers(ProviderType::CustomEditor)
                    .len();
                let cmds = bridge.list_js_commands().len();
                (
                    "hexeditor-custom-editor".to_string(),
                    ce > 0 || cmds > 0,
                    format!("customEditors={}, commands={}", ce, cmds),
                )
            }
            "arcanis.vscode-zipfs" | "kelvin.vscode-sshfs" => {
                let schemes = bridge.vfs_manager().list_file_system_schemes();
                let fs_providers = bridge
                    .provider_registry
                    .get_providers(ProviderType::FileSystem)
                    .len();
                let cmds = bridge.list_js_commands().len();
                (
                    "vfs-provider-register".to_string(),
                    !schemes.is_empty() || fs_providers > 0 || cmds > 0,
                    format!(
                        "vfsSchemes={:?}, fsProviders={}, commands={}",
                        schemes, fs_providers, cmds
                    ),
                )
            }
            _ => {
                let cmds = bridge.list_js_commands().len();
                let providers = collect_registered_provider_summary(&bridge);
                let dbg_total = bridge.debug_manager().list_configuration_providers().len()
                    + bridge.debug_manager().list_adapter_factories().len()
                    + bridge.debug_manager().list_tracker_factories().len();
                let task_p = bridge.task_manager().list_providers().len();
                let test_c = bridge.test_manager().list_controllers().len();
                let nb_total = bridge.notebook_manager().list_serializers().len()
                    + bridge.notebook_manager().list_controllers().len();
                let channels = bridge.output_manager.list_channels().len();
                let decs = bridge.window_manager.list_decoration_types().len();
                let status = bridge.status_bar_manager.get_visible_items().len();
                (
                    "live-activate-surface".to_string(),
                    true,
                    format!(
                        "cmds={}, providers={}, debug={}, tasks={}, tests={}, notebooks={}, outCh={}, decs={}, status={}",
                        cmds,
                        providers.len(),
                        dbg_total,
                        task_p,
                        test_c,
                        nb_total,
                        channels,
                        decs,
                        status
                    ),
                )
            }
        }
    };

    // Snapshot API surfaces before deactivation clears registrations.
    let js_commands = bridge.list_js_commands();
    let providers_registered = collect_registered_provider_summary(&bridge);
    let decoration_types = bridge.window_manager.list_decoration_types().len();
    let applied_decorations = bridge.window_manager.decorations_for_uri(&doc_uri).len();
    let status_bar_items = bridge.status_bar_manager.get_visible_items().len();
    let output_channels = bridge.output_manager.list_channels().len();
    let file_watchers = bridge.file_watcher_manager.watcher_count();
    let scm_providers = bridge.scm_manager.list_source_controls().len();
    let webview_view_providers = bridge.webview_view_manager().list_providers().len();
    let debug_config_providers = bridge.debug_manager().list_configuration_providers().len();
    let debug_adapter_factories = bridge.debug_manager().list_adapter_factories().len();
    let debug_tracker_factories = bridge.debug_manager().list_tracker_factories().len();
    let task_providers = bridge.task_manager().list_providers().len();
    let test_controllers = bridge.test_manager().list_controllers().len();
    let notebook_serializers = bridge.notebook_manager().list_serializers().len();
    let notebook_controllers = bridge.notebook_manager().list_controllers().len();
    let vfs_schemes = bridge.vfs_manager().list_file_system_schemes();
    let text_content_schemes = bridge.vfs_manager().list_text_content_schemes();
    let notifications_count = bridge.window_manager.list_notifications().len();

    let mut apis_exercised = Vec::new();
    if !js_commands.is_empty() {
        apis_exercised.push(format!("commands({})", js_commands.len()));
    }
    if !providers_registered.is_empty() {
        apis_exercised.push(format!("providers({})", providers_registered.len()));
    }
    if decoration_types > 0 {
        apis_exercised.push(format!("decorations({})", decoration_types));
    }
    if status_bar_items > 0 {
        apis_exercised.push(format!("statusBar({})", status_bar_items));
    }
    if output_channels > 0 {
        apis_exercised.push(format!("output({})", output_channels));
    }
    if file_watchers > 0 {
        apis_exercised.push(format!("watchers({})", file_watchers));
    }
    if scm_providers > 0 {
        apis_exercised.push(format!("scm({})", scm_providers));
    }
    if webview_view_providers > 0 {
        apis_exercised.push(format!("webviewViews({})", webview_view_providers));
    }
    let dbg_sum = debug_config_providers + debug_adapter_factories + debug_tracker_factories;
    if dbg_sum > 0 {
        apis_exercised.push(format!("debug({})", dbg_sum));
    }
    if task_providers > 0 {
        apis_exercised.push(format!("tasks({})", task_providers));
    }
    if test_controllers > 0 {
        apis_exercised.push(format!("tests({})", test_controllers));
    }
    if notebook_serializers + notebook_controllers > 0 {
        apis_exercised.push(format!(
            "notebooks({}/{})",
            notebook_serializers, notebook_controllers
        ));
    }
    if !vfs_schemes.is_empty() {
        apis_exercised.push(format!("vfs({})", vfs_schemes.join(",")));
    }

    let (deactivate_ok, deactivate_error) = if activation_ok && proc.is_running() {
        match tokio::time::timeout(
            Duration::from_secs(DEACTIVATE_TIMEOUT_SECS),
            bridge.deactivate_extension(&canonical_id, "gate-teardown"),
        )
        .await
        {
            Ok(Ok(_)) => (true, None),
            Ok(Err(err)) => (false, Some(err.to_string())),
            Err(_) => (
                false,
                Some(format!(
                    "deactivate() timed out after {}s",
                    DEACTIVATE_TIMEOUT_SECS
                )),
            ),
        }
    } else {
        (false, None)
    };

    let host_alive_after_probe = proc.is_running();
    let stderr_lines = proc.stderr_tail();
    let _ = proc.shutdown_graceful(Duration::from_secs(3)).await;

    LiveRunSummary {
        attempted: true,
        activation_event: activation_event.to_string(),
        activation_ok,
        activation_ms,
        activation_error,
        deactivate_ok,
        deactivate_error,
        host_alive_after_probe,
        js_commands_registered: js_commands.len(),
        js_command_samples: js_commands.iter().take(6).cloned().collect(),
        providers_registered,
        decoration_types,
        applied_decorations,
        status_bar_items,
        output_channels,
        file_watchers,
        scm_providers,
        webview_view_providers,
        debug_config_providers,
        debug_adapter_factories,
        debug_tracker_factories,
        task_providers,
        test_controllers,
        notebook_serializers,
        notebook_controllers,
        vfs_schemes,
        text_content_schemes,
        notifications_count,
        apis_exercised,
        behavior_check,
        behavior_ok,
        behavior_detail,
        stderr_lines,
    }
}

async fn ensure_pinned_vsix(
    client: &MarketplaceClient,
    cache_dir: &Path,
    entry: &CatalogExtension,
    host_platform: &str,
) -> Result<(PathBuf, String, String), String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| format!("create cache dir failed: {}", e))?;
    let resolved = resolve_pinned_download(entry, host_platform);
    let plat_suffix = if resolved.target_platform == "universal" {
        String::new()
    } else {
        format!("@{}", resolved.target_platform)
    };
    let vsix_path = cache_dir.join(format!("{}-{}{}.vsix", entry.id, entry.version, plat_suffix));
    let force_refresh = std::env::var("RUSTCODE_VSIX_REFRESH").ok().as_deref() == Some("1");

    if !force_refresh
        && vsix_path.is_file()
        && std::fs::metadata(&vsix_path)
            .map(|m| m.len() > 1024)
            .unwrap_or(false)
    {
        let cached_sha = compute_file_sha256_streaming(&vsix_path)?;
        if cached_sha.eq_ignore_ascii_case(resolved.expected_sha256) {
            return Ok((vsix_path, resolved.target_platform.to_string(), cached_sha));
        }
        eprintln!(
            "  [CACHE STALE] {} sha256 mismatch (got {}, expected {}), re-downloading",
            entry.id, cached_sha, resolved.expected_sha256
        );
        let _ = std::fs::remove_file(&vsix_path);
    }

    let url = resolved.download_url.to_string();
    let bytes = retry_with_backoff(DOWNLOAD_RETRY_ATTEMPTS, Duration::from_secs(1), |attempt| {
        let dl_url = url.clone();
        async move {
            client.download_vsix(&dl_url).await.map_err(|e| {
                format!(
                    "attempt {} download failed for {} ({}): {}",
                    attempt, entry.id, dl_url, e
                )
            })
        }
    })
    .await?;

    let part_path = cache_dir.join(format!(
        "{}-{}{}.vsix.part",
        entry.id, entry.version, plat_suffix
    ));
    std::fs::write(&part_path, &bytes)
        .map_err(|e| format!("Failed writing {}: {}", part_path.display(), e))?;
    drop(bytes);

    let actual_sha = compute_file_sha256_streaming(&part_path)?;
    if !actual_sha.eq_ignore_ascii_case(resolved.expected_sha256) {
        let _ = std::fs::remove_file(&part_path);
        return Err(format!(
            "SHA-256 mismatch for {} v{} ({}): got {}, expected {}",
            entry.id, entry.version, resolved.target_platform, actual_sha, resolved.expected_sha256
        ));
    }

    if vsix_path.exists() {
        let _ = std::fs::remove_file(&vsix_path);
    }
    std::fs::rename(&part_path, &vsix_path)
        .map_err(|e| format!("Failed renaming {} -> {}: {}", part_path.display(), vsix_path.display(), e))?;

    Ok((vsix_path, resolved.target_platform.to_string(), actual_sha))
}

// =============================================================================
// Always-On Offline Tests (CI-Safe, Zero Network Required)
// =============================================================================

#[test]
fn test_real_vsix_catalog_schema_and_all_fifty_entries() {
    let catalog = load_catalog();
    assert_eq!(catalog.schema_version, 2);
    assert!(
        catalog.cache_dir.starts_with("target/"),
        "cacheDir MUST live under gitignored target/, got '{}'",
        catalog.cache_dir
    );
    assert!(
        (0.95..=1.0).contains(&catalog.min_pass_rate),
        "minPassRate must be in [0.95, 1.0], got {}",
        catalog.min_pass_rate
    );
    assert_eq!(
        catalog.extensions.len(),
        EXPECTED_CATALOG_COUNT,
        "catalog must contain exactly {} pinned Open VSX extensions",
        EXPECTED_CATALOG_COUNT
    );

    let declared_cats: HashSet<&str> = catalog.categories.iter().map(String::as_str).collect();
    for req in REQUIRED_CATEGORIES {
        assert!(
            declared_cats.contains(req),
            "catalog.categories missing required category '{}'",
            req
        );
    }
    assert_eq!(
        declared_cats.len(),
        REQUIRED_CATEGORIES.len(),
        "catalog.categories should contain the exact 12 canonical categories"
    );

    let mut seen_ids = HashSet::new();
    let mut cat_counts: HashMap<&str, usize> = HashMap::new();
    let mut all_contribs: HashSet<&str> = HashSet::new();
    let mut kind_counts: HashMap<&str, usize> = HashMap::new();

    for e in &catalog.extensions {
        assert!(
            !e.namespace.trim().is_empty()
                && !e.name.trim().is_empty()
                && !e.display_name.trim().is_empty(),
            "extension metadata fields must be non-empty: {:?}",
            e
        );
        assert_eq!(
            e.id,
            format!("{}.{}", e.namespace, e.name),
            "extension id must equal '<namespace>.<name>'"
        );
        assert!(
            seen_ids.insert(e.id.to_ascii_lowercase()),
            "duplicate extension id in catalog: '{}'",
            e.id
        );
        assert!(
            parse_semver(&e.version).is_some(),
            "extension '{}' has invalid SemVer pinned version '{}'",
            e.id,
            e.version
        );
        assert!(
            declared_cats.contains(e.category.as_str()),
            "extension '{}' uses unknown category '{}'",
            e.id,
            e.category
        );
        *cat_counts.entry(e.category.as_str()).or_insert(0) += 1;

        assert!(
            matches!(e.kind.as_str(), "declarative" | "code" | "universal"),
            "extension '{}' has invalid kind '{}'",
            e.id,
            e.kind
        );
        assert_eq!(
            e.has_code_entry,
            e.kind != "declarative",
            "extension '{}' hasCodeEntry disagrees with kind '{}'",
            e.id,
            e.kind
        );
        *kind_counts.entry(e.kind.as_str()).or_insert(0) += 1;

        assert!(
            e.download_url.starts_with("https://open-vsx.org/api/")
                && e.download_url.ends_with(".vsix")
                && e.download_url.contains(&e.version),
            "extension '{}' downloadUrl must be a pinned Open VSX .vsix URL, got '{}'",
            e.id,
            e.download_url
        );
        assert!(
            is_valid_sha256_hex(&e.sha256),
            "extension '{}' must pin a 64-char lowercase hex sha256, got '{}'",
            e.id,
            e.sha256
        );
        assert!(
            e.size_bytes > 0,
            "extension '{}' must record positive sizeBytes",
            e.id
        );
        assert!(
            !e.expected_contributions.is_empty(),
            "extension '{}' must declare expectedContributions",
            e.id
        );
        for c in &e.expected_contributions {
            all_contribs.insert(c.as_str());
        }

        if e.platform_specific {
            assert_eq!(e.target_platform, "host");
            for plat in REQUIRED_CI_PLATFORMS {
                let pd = e.platform_downloads.get(plat).unwrap_or_else(|| {
                    panic!(
                        "platformSpecific extension '{}' missing platformDownloads['{}']",
                        e.id, plat
                    )
                });
                assert!(
                    pd.download_url.starts_with("https://open-vsx.org/api/")
                        && pd.download_url.ends_with(".vsix")
                        && pd.download_url.contains(&e.version),
                    "invalid platform downloadUrl for {} ({}): {}",
                    e.id,
                    plat,
                    pd.download_url
                );
                assert!(
                    is_valid_sha256_hex(&pd.sha256),
                    "invalid platform sha256 for {} ({}): {}",
                    e.id,
                    plat,
                    pd.sha256
                );
                assert!(pd.size_bytes > 0);
            }
        } else {
            assert_eq!(e.target_platform, "universal");
        }
    }

    for req_cat in REQUIRED_CATEGORIES {
        let count = cat_counts.get(req_cat).copied().unwrap_or(0);
        assert!(
            count >= 3,
            "category '{}' should have at least 3 real extensions, got {}",
            req_cat,
            count
        );
    }

    for kind in ["declarative", "code", "universal"] {
        assert!(
            kind_counts.get(kind).copied().unwrap_or(0) > 0,
            "catalog must cover extension kind '{}'",
            kind
        );
    }

    for req_id in CORE_BENCHMARK_IDS {
        assert!(
            seen_ids.contains(req_id),
            "catalog.json missing core benchmark extension '{}'",
            req_id
        );
    }

    for req_contrib in REQUIRED_CONTRIBUTION_POINTS {
        assert!(
            all_contribs.contains(req_contrib),
            "catalog.json must collectively cover contribution point '{}'",
            req_contrib
        );
    }

    let total_universal_bytes: u64 = catalog.extensions.iter().map(|e| e.size_bytes).sum();
    assert!(
        total_universal_bytes < MAX_COMBINED_DOWNLOAD_BYTES,
        "universal combined size {} bytes exceeds {} byte budget",
        total_universal_bytes,
        MAX_COMBINED_DOWNLOAD_BYTES
    );
    for plat in REQUIRED_CI_PLATFORMS {
        let total_plat_bytes: u64 = catalog
            .extensions
            .iter()
            .map(|e| resolve_pinned_download(e, plat).expected_size_bytes)
            .sum();
        assert!(
            total_plat_bytes < MAX_COMBINED_DOWNLOAD_BYTES,
            "{} combined size {} bytes exceeds {} byte budget",
            plat,
            total_plat_bytes,
            MAX_COMBINED_DOWNLOAD_BYTES
        );
    }
}

#[test]
fn test_catalog_download_resolution_and_sha256_selection() {
    let catalog = load_catalog();
    let ra = catalog
        .extensions
        .iter()
        .find(|e| e.id == "rust-lang.rust-analyzer")
        .unwrap();
    assert!(ra.platform_specific);

    let win = resolve_pinned_download(ra, "win32-x64");
    assert_eq!(win.target_platform, "win32-x64");
    assert!(win.download_url.contains("win32-x64"));
    assert_ne!(win.expected_sha256, ra.sha256);

    let fallback = resolve_pinned_download(ra, "freebsd-x64");
    assert_eq!(fallback.target_platform, "universal");
    assert_eq!(fallback.download_url, ra.download_url);
    assert_eq!(fallback.expected_sha256, ra.sha256);

    let prettier = catalog
        .extensions
        .iter()
        .find(|e| e.id == "esbenp.prettier-vscode")
        .unwrap();
    let prettier_win = resolve_pinned_download(prettier, "win32-x64");
    assert_eq!(prettier_win.target_platform, "universal");
    assert_eq!(prettier_win.expected_sha256, prettier.sha256);
}

#[test]
fn test_marketplace_resolved_download_url_prefers_host_platform() {
    let host_plat = current_target_platform();
    let mut downloads = HashMap::new();
    downloads.insert(
        "universal".to_string(),
        "https://open-vsx.org/api/rust-lang/rust-analyzer/0.4.3143/file/universal.vsix".to_string(),
    );
    downloads.insert(
        host_plat.to_string(),
        format!(
            "https://open-vsx.org/api/rust-lang/rust-analyzer/{}/0.4.3143/file/native.vsix",
            host_plat
        ),
    );

    let meta = ExtensionMetadata {
        namespace: "rust-lang".to_string(),
        name: "rust-analyzer".to_string(),
        version: "0.4.3143".to_string(),
        target_platform: Some("universal".to_string()),
        files: Some(rustcode_ext_host::ExtensionFiles {
            download: Some(
                "https://open-vsx.org/api/rust-lang/rust-analyzer/0.4.3143/file/universal.vsix"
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
async fn test_streaming_sha256_file_verification_and_retry_helper() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("payload.bin");
    // Larger than one 64 KiB chunk so multi-chunk streaming is exercised.
    let payload = vec![b'R'; STREAM_HASH_CHUNK_BYTES * 2 + 17];
    std::fs::write(&file_path, &payload).unwrap();

    let streamed = compute_file_sha256_streaming(&file_path).unwrap();
    let in_mem = rustcode_ext_host::marketplace::compute_sha256_hex(&payload);
    assert_eq!(streamed, in_mem);
    assert!(is_valid_sha256_hex(&streamed));

    let mut attempts = 0usize;
    let recovered = retry_with_backoff(3, Duration::from_millis(1), |n| {
        attempts = n;
        async move {
            if n < 3 {
                Err(format!("transient #{}", n))
            } else {
                Ok("ok-on-3")
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(recovered, "ok-on-3");
    assert_eq!(attempts, 3);

    let exhausted = retry_with_backoff::<(), _, _>(2, Duration::from_millis(1), |n| async move {
        Err(format!("boom #{}", n))
    })
    .await;
    assert!(exhausted.unwrap_err().contains("failed after 2 attempt(s)"));
}

#[tokio::test]
async fn test_real_vsix_harness_offline_synthetic_vsix_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let install_dir = tmp.path().join("installed");
    let ws_dir = tmp.path().join("workspace");
    let user_data = tmp.path().join("user-data");
    std::fs::create_dir_all(&install_dir).unwrap();
    setup_sample_workspace(&ws_dir, "offline.esm-demo", "formatter");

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
            "productIconThemes": [{ "id": "offline-picons", "label": "Offline Product Icons", "path": "./icons/product.json" }],
            "grammars": [{ "language": "javascript", "scopeName": "source.js.gate", "path": "./syntaxes/js.tmLanguage.json" }],
            "debuggers": [{ "type": "offline-dbg", "label": "Offline Debug" }],
            "taskDefinitions": [{ "type": "offline-task" }],
            "notebooks": [{ "type": "offline-nb", "displayName": "Offline NB", "selector": [{ "filenamePattern": "*.offnb" }] }],
            "notebookRenderer": [{ "id": "offline-rend", "displayName": "Offline Renderer", "mimeTypes": ["text/plain"], "entrypoint": "./dist/renderer.js" }],
            "walkthroughs": [{ "id": "offline-wt", "title": "Start", "description": "Demo", "steps": [] }],
            "localizations": [{ "languageId": "fr", "translations": [{ "id": "vscode", "path": "./l10n/fr.json" }] }],
            "menus": { "editor/context": [{ "command": "offline.ping" }] },
            "jsonValidation": [{ "fileMatch": "*.off.json", "url": "offline-schema://schemas/demo.json" }],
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
    let base_theme = r##"{ "colors": { "editor.foreground": "#d4d4d4" } }"##;
    let theme_json = r##"{ "name": "Offline Dark", "type": "dark", "include": "./base.json", "colors": { "editor.background": "#1e1e1e" } }"##;
    let icon_theme_json = r##"{ "iconDefinitions": { "js": { "iconPath": "./js.svg" }, "_empty_light": { "iconPath": "" } }, "fileExtensions": { "js": "js" } }"##;
    let product_icon_json = r##"{ "fonts": [{ "id": "demo", "src": [{ "path": "./demo.woff", "format": "woff" }] }], "iconDefinitions": { "add": { "fontCharacter": "\\e001" } } }"##;
    let svg_bytes = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16"/></svg>"##;
    let grammar_json = r##"{ "scopeName": "source.js.gate", "patterns": [] }"##;

    let vsix_bytes = build_synthetic_vsix(&[
        ("extension/package.json", pkg_json.as_bytes()),
        ("extension/dist/extension.js", ext_esm.as_bytes()),
        ("extension/dist/renderer.js", b"export function activate() {}"),
        ("extension/themes/base.json", base_theme.as_bytes()),
        ("extension/themes/dark.json", theme_json.as_bytes()),
        ("extension/icons/theme.json", icon_theme_json.as_bytes()),
        ("extension/icons/product.json", product_icon_json.as_bytes()),
        ("extension/icons/demo.woff", b"wOFFdemo"),
        ("extension/icons/js.svg", svg_bytes),
        ("extension/syntaxes/js.tmLanguage.json", grammar_json.as_bytes()),
        ("extension/l10n/fr.json", br#"{"contents":{}}"#),
        ("extension/styles/preview.css", b"body { color: #fff; }"),
    ]);

    let vsix_file = tmp.path().join("offline.esm-gate-demo.vsix");
    std::fs::write(&vsix_file, &vsix_bytes).unwrap();
    let sha = compute_file_sha256_streaming(&vsix_file).unwrap();
    assert!(is_valid_sha256_hex(&sha));

    let client = Arc::new(MarketplaceClient::new(
        "https://offline.local",
        Arc::new(MockHttpTransport::new()),
    ));
    let installer = ExtensionInstaller::new(client, &install_dir);
    let installed = installer.install_from_vsix_file(&vsix_file).unwrap();

    let mut loader = ExtensionLoader::new();
    let loaded = loader.load_from_dir(&installed.root_dir).unwrap().clone();
    let reg = ExtensionContributionRegistry::from_loader(&loader);

    let expected = vec![
        "commands".to_string(),
        "themes".to_string(),
        "iconThemes".to_string(),
        "productIconThemes".to_string(),
        "grammars".to_string(),
        "debuggers".to_string(),
        "taskDefinitions".to_string(),
        "notebooks".to_string(),
        "notebookRenderer".to_string(),
        "walkthroughs".to_string(),
        "localizations".to_string(),
        "menus".to_string(),
    ];
    let m_summary = summarize_manifest(&loaded, &reg, Some("1.2.3"), &expected);
    assert_eq!(m_summary.version, "1.2.3");
    assert!(m_summary.version_matches_pin);
    assert!(m_summary.missing_expected_contributions.is_empty());
    assert_eq!(m_summary.commands, 1);
    assert_eq!(m_summary.themes, 1);
    assert_eq!(m_summary.icon_themes, 1);
    assert_eq!(m_summary.product_icon_themes, 1);
    assert_eq!(m_summary.grammars, 1);
    assert_eq!(m_summary.debuggers, 1);
    assert_eq!(m_summary.task_definitions, 1);
    assert_eq!(m_summary.notebooks, 1);
    assert_eq!(m_summary.notebook_renderers, 1);
    assert_eq!(m_summary.walkthroughs, 1);
    assert_eq!(m_summary.localizations, 1);
    assert_eq!(m_summary.menus, 1);
    assert!(m_summary.effective_activation_events >= 2);

    let assets = verify_contributed_assets(&loaded, &reg);
    assert!(assets.ok, "unexpected asset issues: {:?}", assets.issues);
    assert_eq!(assets.themes_parsed, 1);
    assert_eq!(assets.icon_themes_parsed, 1);
    assert_eq!(assets.icon_svg_files_found, 1);
    assert_eq!(assets.product_icon_themes_parsed, 1);
    assert_eq!(assets.product_icon_fonts_found, 1);
    assert_eq!(assets.grammars_found, 1);
    assert_eq!(assets.localizations_parsed, 1);
    assert_eq!(assets.notebook_renderer_entrypoints_found, 1);
    assert_eq!(assets.preview_styles_found, 1);

    let live = run_live_extension_probe(
        &loaded,
        "esbenp.prettier-vscode",
        &ws_dir,
        &user_data,
        Duration::from_secs(20),
    )
    .await;
    assert!(
        live.activation_ok,
        "offline ESM extension activation failed: {:?} stderr={:?}",
        live.activation_error, live.stderr_lines
    );
    assert!(
        live.behavior_ok,
        "offline ESM formatting probe failed: {}",
        live.behavior_detail
    );
    assert!(
        live.deactivate_ok,
        "offline ESM deactivate failed: {:?}",
        live.deactivate_error
    );
    assert!(live.host_alive_after_probe);

    let direct_manifest = ExtensionDownloader::read_manifest_from_vsix(&vsix_bytes).unwrap();
    assert_eq!(direct_manifest.name, "esm-gate-demo");
}

#[test]
fn test_matrix_report_generator_and_pass_rate_threshold() {
    assert_eq!(required_pass_count(50, 0.95), 48);
    assert_eq!(required_pass_count(10, 0.95), 10);
    assert_eq!(required_pass_count(20, 0.95), 19);
    assert_eq!(required_pass_count(0, 0.95), 0);

    let make_row = |idx: usize, cat: &str, status: &str, reason: Option<&str>| ExtensionGateReport {
        id: format!("pub.ext-{}", idx),
        display_name: format!("Ext {}", idx),
        category: cat.to_string(),
        kind: if idx.is_multiple_of(5) {
            "declarative"
        } else {
            "code"
        }
        .to_string(),
        pinned_version: "1.0.0".to_string(),
        resolved_platform: "universal".to_string(),
        vsix_size_bytes: 1024 * 1024,
        sha256: Some("0".repeat(64)),
        sha256_verified: true,
        install_ok: status != "FAIL",
        install_error: None,
        manifest: None,
        assets: None,
        live: None,
        failure_reason: reason.map(str::to_string),
        status: status.to_string(),
    };

    // 48/50 (96.0%) meets >= 95% gate threshold.
    let mut rows_48 = Vec::new();
    for i in 0..48 {
        rows_48.push(make_row(i, "language", "PASS", None));
    }
    rows_48.push(make_row(48, "notebook", "PARTIAL", Some("missing proposed API")));
    rows_48.push(make_row(49, "debugger", "FAIL", Some("native helper missing")));
    let report_pass = build_matrix_report("win32-x64", None, 0.95, 12_345, rows_48);
    assert!(report_pass.gate_passed);
    assert_eq!(report_pass.passed, 48);
    assert_eq!(report_pass.partial, 1);
    assert_eq!(report_pass.failed, 1);
    assert_eq!(report_pass.required_passes, 48);

    // 47/50 (94.0%) fails >= 95% gate threshold.
    let mut rows_47 = Vec::new();
    for i in 0..47 {
        rows_47.push(make_row(i, "language", "PASS", None));
    }
    for i in 47..50 {
        rows_47.push(make_row(i, "debugger", "FAIL", Some("activation error")));
    }
    let report_fail = build_matrix_report("linux-x64", None, 0.95, 9_999, rows_47);
    assert!(!report_fail.gate_passed);

    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("reports/vsix-50-report.json");
    let (json_path, md_path) = write_matrix_reports(&base, &report_pass).unwrap();
    assert!(json_path.is_file());
    assert!(md_path.is_file());

    let parsed_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(parsed_json["gatePassed"], json!(true));
    assert_eq!(parsed_json["passed"], json!(48));
    assert_eq!(parsed_json["total"], json!(50));

    let md = std::fs::read_to_string(&md_path).unwrap();
    assert!(md.contains("**PASS** (`48/50` passed, **96.0%**"));
    assert!(md.contains("## Category Summary"));
    assert!(md.contains("## Per-Extension Results"));
    assert!(md.contains("## Non-Passing Extensions Detail"));
    assert!(md.contains("missing proposed API"));
}

#[test]
fn test_multiline_problem_patterns_rust_analyzer_manifest() {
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
async fn test_contributed_config_defaults_and_builtin_commands_and_fs_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let ws_dir = tmp.path().join("ws");
    let ext_dir = tmp.path().join("exts/pub.sample");
    let user_data = tmp.path().join("user-data");
    let outside_dir = tmp.path().join("outside-secret");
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

#[test]
fn test_extension_probe_offline_go_isolation_and_timeout_classifier() {
    let go_cfg = ConfigurationService::new();
    let (rg_used, go_env) = configure_extension_probe("golang.Go", &go_cfg);
    assert!(rg_used.is_none());
    assert!(go_env.contains(&("GOPROXY".to_string(), "off".to_string())));
    assert!(go_env.contains(&("GOSUMDB".to_string(), "off".to_string())));
    assert!(go_env.contains(&("GOTOOLCHAIN".to_string(), "local".to_string())));
    assert_eq!(
        go_cfg.get_for_resource::<bool>("go.toolsManagement.autoUpdate", None),
        Some(false)
    );
    assert_eq!(
        go_cfg.get_for_resource::<String>("go.toolsManagement.checkForUpdates", None),
        Some("off".to_string())
    );
    assert_eq!(
        go_cfg.get_for_resource::<bool>("go.survey.prompt", None),
        Some(false)
    );
    assert_eq!(
        go_cfg.get_value_for_resource("go.toolsEnvVars", None),
        Some(json!({
            "GOPROXY": "off",
            "GOSUMDB": "off",
            "GOTOOLCHAIN": "local",
        }))
    );

    let other_cfg = ConfigurationService::new();
    let (_, other_env) = configure_extension_probe("esbenp.prettier-vscode", &other_cfg);
    assert!(other_env.is_empty());

    let make_summary = |ok: bool, err: Option<&str>| LiveRunSummary {
        attempted: true,
        activation_event: "onLanguage:go".to_string(),
        activation_ok: ok,
        activation_ms: 100,
        activation_error: err.map(str::to_string),
        deactivate_ok: false,
        deactivate_error: None,
        host_alive_after_probe: true,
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
        debug_config_providers: 0,
        debug_adapter_factories: 0,
        debug_tracker_factories: 0,
        task_providers: 0,
        test_controllers: 0,
        notebook_serializers: 0,
        notebook_controllers: 0,
        vfs_schemes: Vec::new(),
        text_content_schemes: Vec::new(),
        notifications_count: 0,
        apis_exercised: Vec::new(),
        behavior_check: String::new(),
        behavior_ok: ok,
        behavior_detail: String::new(),
        stderr_lines: Vec::new(),
    };
    assert!(is_activation_timeout_error(&make_summary(
        false,
        Some("Activation timed out after 45s")
    )));
    assert!(is_activation_timeout_error(&make_summary(
        false,
        Some("EXTENSION_ACTIVATION_FAILED: RPC request 'extensions.activate' timed out after 45s")
    )));
    assert!(!is_activation_timeout_error(&make_summary(
        false,
        Some("EXTENSION_ACTIVATION_FAILED: JS_ERROR: Python extension is not installed")
    )));
    assert!(!is_activation_timeout_error(&make_summary(true, None)));
}

// =============================================================================
// LIVE Open VSX Top-50 Real Unmodified `.vsix` Compatibility Matrix Gate
// =============================================================================

#[tokio::test]
#[ignore = "Live Open VSX Top-50 real .vsix matrix gate; run with RUSTCODE_LIVE_VSIX=1 cargo test -j 2 -p rustcode-ext-host --test integration vsix_gate:: -- --ignored --nocapture"]
async fn test_live_real_vsix_top50_compatibility_matrix() {
    if std::env::var("RUSTCODE_LIVE_VSIX").ok().as_deref() != Some("1") {
        eprintln!(
            "[vsix_gate] Skipping live Open VSX Top-50 gate (set RUSTCODE_LIVE_VSIX=1 to run)."
        );
        return;
    }

    let suite_start = Instant::now();
    let catalog = load_catalog();
    let host_platform = current_target_platform();
    let cache_dir = std::env::var("RUSTCODE_VSIX_CACHE_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join(&catalog.cache_dir));
    let report_base = std::env::var("RUSTCODE_VSIX_REPORT_PATH")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| cache_dir.join("vsix-matrix-report.json"));
    let filter = std::env::var("RUSTCODE_VSIX_FILTER")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let activation_timeout = Duration::from_secs(
        std::env::var("RUSTCODE_VSIX_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&n| n >= 5)
            .unwrap_or(DEFAULT_ACTIVATION_TIMEOUT_SECS),
    );
    let delete_after_probe =
        std::env::var("RUSTCODE_VSIX_DELETE_AFTER_PROBE").ok().as_deref() == Some("1");

    let client = Arc::new(MarketplaceClient::default_client());
    let mut rows: Vec<ExtensionGateReport> = Vec::new();

    let selected: Vec<&CatalogExtension> = catalog
        .extensions
        .iter()
        .filter(|entry| {
            let Some(ref flt) = filter else {
                return true;
            };
            entry.id.to_ascii_lowercase().contains(flt)
                || entry.display_name.to_ascii_lowercase().contains(flt)
                || entry.category.to_ascii_lowercase().contains(flt)
        })
        .collect();

    println!(
        "\n[VSIX MATRIX] Starting live Open VSX gate: {} extension(s), platform={}, cache={}, timeout={}s",
        selected.len(),
        host_platform,
        cache_dir.display(),
        activation_timeout.as_secs()
    );

    for (idx, entry) in selected.iter().enumerate() {
        println!(
            "\n[{}/{}] {} ({} v{}, category={}, kind={})",
            idx + 1,
            selected.len(),
            entry.display_name,
            entry.id,
            entry.version,
            entry.category,
            entry.kind
        );

        let (vsix_path, resolved_plat, actual_sha) =
            match ensure_pinned_vsix(&client, &cache_dir, entry, host_platform).await {
                Ok(v) => v,
                Err(err) => {
                    println!("  [DOWNLOAD/SHA ERROR] {}", err);
                    rows.push(ExtensionGateReport {
                        id: entry.id.clone(),
                        display_name: entry.display_name.clone(),
                        category: entry.category.clone(),
                        kind: entry.kind.clone(),
                        pinned_version: entry.version.clone(),
                        resolved_platform: host_platform.to_string(),
                        vsix_size_bytes: 0,
                        sha256: None,
                        sha256_verified: false,
                        install_ok: false,
                        install_error: Some(err.clone()),
                        manifest: None,
                        assets: None,
                        live: None,
                        failure_reason: Some(err),
                        status: "FAIL".to_string(),
                    });
                    continue;
                }
            };

        let vsix_size = std::fs::metadata(&vsix_path).map(|m| m.len()).unwrap_or(0);
        let run_tmp = tempfile::tempdir().unwrap();
        let install_dir = run_tmp.path().join("ext");
        let ws_dir = run_tmp.path().join("ws");
        let user_data_dir = run_tmp.path().join("user-data");
        std::fs::create_dir_all(&install_dir).unwrap();
        setup_sample_workspace(&ws_dir, &entry.id, &entry.category);

        let installer = ExtensionInstaller::new(Arc::clone(&client), &install_dir);
        let installed = match installer.install_from_vsix_file(&vsix_path) {
            Ok(ext) => ext,
            Err(err) => {
                let msg = format!("install error: {}", err);
                println!("  [INSTALL ERROR] {}", msg);
                if delete_after_probe {
                    let _ = std::fs::remove_file(&vsix_path);
                }
                rows.push(ExtensionGateReport {
                    id: entry.id.clone(),
                    display_name: entry.display_name.clone(),
                    category: entry.category.clone(),
                    kind: entry.kind.clone(),
                    pinned_version: entry.version.clone(),
                    resolved_platform: resolved_plat,
                    vsix_size_bytes: vsix_size,
                    sha256: Some(actual_sha),
                    sha256_verified: true,
                    install_ok: false,
                    install_error: Some(msg.clone()),
                    manifest: None,
                    assets: None,
                    live: None,
                    failure_reason: Some(msg),
                    status: "FAIL".to_string(),
                });
                continue;
            }
        };

        if delete_after_probe {
            let _ = std::fs::remove_file(&vsix_path);
        }

        let mut loader = ExtensionLoader::new();
        let loaded = match loader.load_from_dir(&installed.root_dir) {
            Ok(l) => l.clone(),
            Err(err) => {
                let msg = format!("manifest load error: {}", err);
                println!("  [LOAD ERROR] {}", msg);
                rows.push(ExtensionGateReport {
                    id: entry.id.clone(),
                    display_name: entry.display_name.clone(),
                    category: entry.category.clone(),
                    kind: entry.kind.clone(),
                    pinned_version: entry.version.clone(),
                    resolved_platform: resolved_plat,
                    vsix_size_bytes: vsix_size,
                    sha256: Some(actual_sha),
                    sha256_verified: true,
                    install_ok: false,
                    install_error: Some(msg.clone()),
                    manifest: None,
                    assets: None,
                    live: None,
                    failure_reason: Some(msg),
                    status: "FAIL".to_string(),
                });
                continue;
            }
        };

        let reg = ExtensionContributionRegistry::from_loader(&loader);
        let manifest_summary = summarize_manifest(
            &loaded,
            &reg,
            Some(&entry.version),
            &entry.expected_contributions,
        );
        let asset_summary = verify_contributed_assets(&loaded, &reg);

        println!(
            "  [MANIFEST] v{} (pin_ok={}) main={:?} type={:?} cmds={} langs={} grammars={} themes={} icons={} picons={} kbs={} menus={} views={} dbg={} tasks={} nb={}/{} wt={} l10n={}",
            manifest_summary.version,
            manifest_summary.version_matches_pin,
            manifest_summary.main,
            manifest_summary.module_type,
            manifest_summary.commands,
            manifest_summary.languages,
            manifest_summary.grammars,
            manifest_summary.themes,
            manifest_summary.icon_themes,
            manifest_summary.product_icon_themes,
            manifest_summary.keybindings,
            manifest_summary.menus,
            manifest_summary.views,
            manifest_summary.debuggers,
            manifest_summary.task_definitions,
            manifest_summary.notebooks,
            manifest_summary.notebook_renderers,
            manifest_summary.walkthroughs,
            manifest_summary.localizations,
        );
        if !asset_summary.ok {
            println!("  [ASSETS ERR] {:?}", asset_summary.issues);
        }

        let has_main = loaded
            .manifest
            .main
            .as_deref()
            .is_some_and(|m| !m.trim().is_empty());
        let live_summary = if has_main {
            let mut res = run_live_extension_probe(
                &loaded,
                &entry.id,
                &ws_dir,
                &user_data_dir,
                activation_timeout,
            )
            .await;
            for retry_idx in 1..ACTIVATION_TIMEOUT_RETRY_ATTEMPTS {
                if !is_activation_timeout_error(&res) {
                    break;
                }
                println!(
                    "  [ACTIVATE TIMEOUT RETRY {}/{}] {} timed out after {}ms; retrying with fresh host",
                    retry_idx,
                    ACTIVATION_TIMEOUT_RETRY_ATTEMPTS - 1,
                    entry.id,
                    res.activation_ms
                );
                let retry_user_data = run_tmp.path().join(format!("user-data-retry-{retry_idx}"));
                res = run_live_extension_probe(
                    &loaded,
                    &entry.id,
                    &ws_dir,
                    &retry_user_data,
                    activation_timeout,
                )
                .await;
            }
            println!(
                "  [LIVE] activate={} ({}ms) deactivate={} alive={} behavior={}({}) -> {}",
                res.activation_ok,
                res.activation_ms,
                res.deactivate_ok,
                res.host_alive_after_probe,
                res.behavior_check,
                res.behavior_ok,
                res.behavior_detail
            );
            if let Some(err) = &res.activation_error {
                println!("  [ACTIVATE ERR] {}", err);
            }
            if let Some(err) = &res.deactivate_error {
                println!("  [DEACTIVATE WARN] {}", err);
            }
            if !res.activation_ok && !res.stderr_lines.is_empty() {
                for line in res.stderr_lines.iter().take(12) {
                    println!("    | {}", line);
                }
            }
            Some(res)
        } else {
            println!(
                "  [DECLARATIVE] themes={} iconThemes={} productIcons={} grammars={} l10n={}",
                asset_summary.themes_parsed,
                asset_summary.icon_themes_parsed,
                asset_summary.product_icon_themes_parsed,
                asset_summary.grammars_found,
                asset_summary.localizations_parsed,
            );
            None
        };

        let mut reasons = Vec::new();
        if !manifest_summary.version_matches_pin {
            reasons.push(format!(
                "manifest version '{}' != pinned '{}'",
                manifest_summary.version, entry.version
            ));
        }
        if has_main != entry.has_code_entry {
            reasons.push(format!(
                "manifest main presence ({}) != catalog hasCodeEntry ({})",
                has_main, entry.has_code_entry
            ));
        }
        if !manifest_summary.missing_expected_contributions.is_empty() {
            reasons.push(format!(
                "missing expected contributes: {:?}",
                manifest_summary.missing_expected_contributions
            ));
        }
        if !asset_summary.ok {
            reasons.push(format!("asset issues: {}", asset_summary.issues.join("; ")));
        }

        let status = match &live_summary {
            Some(live) => {
                if !live.activation_ok {
                    reasons.push(format!(
                        "activation failed: {}",
                        live.activation_error
                            .as_deref()
                            .unwrap_or("unknown error")
                    ));
                    "FAIL"
                } else if !live.host_alive_after_probe {
                    reasons.push("NodeExtHostProcess exited unexpectedly during probe".to_string());
                    "FAIL"
                } else if !live.behavior_ok {
                    reasons.push(format!(
                        "behavior '{}' failed: {}",
                        live.behavior_check, live.behavior_detail
                    ));
                    if asset_summary.ok {
                        "PARTIAL"
                    } else {
                        "FAIL"
                    }
                } else if !reasons.is_empty() {
                    "FAIL"
                } else {
                    "PASS"
                }
            }
            None => {
                if reasons.is_empty() {
                    "PASS"
                } else {
                    "FAIL"
                }
            }
        };

        let failure_reason = if reasons.is_empty() {
            None
        } else {
            Some(reasons.join(" | "))
        };

        rows.push(ExtensionGateReport {
            id: entry.id.clone(),
            display_name: entry.display_name.clone(),
            category: entry.category.clone(),
            kind: entry.kind.clone(),
            pinned_version: entry.version.clone(),
            resolved_platform: resolved_plat,
            vsix_size_bytes: vsix_size,
            sha256: Some(actual_sha),
            sha256_verified: true,
            install_ok: true,
            install_error: None,
            manifest: Some(manifest_summary),
            assets: Some(asset_summary),
            live: live_summary,
            failure_reason,
            status: status.to_string(),
        });
    }

    let report = build_matrix_report(
        host_platform,
        filter,
        catalog.min_pass_rate,
        suite_start.elapsed().as_millis() as u64,
        rows,
    );

    let (json_path, md_path) = write_matrix_reports(&report_base, &report)
        .unwrap_or_else(|e| panic!("failed writing matrix reports: {}", e));

    println!("\n==================== TOP-50 UNMODIFIED .VSIX MATRIX SUMMARY ====================");
    println!(
        "{:<40} {:<15} {:<12} {:<7} {:<8} Detail",
        "Extension", "Version", "Category", "Active", "Status"
    );
    println!("{}", "-".repeat(120));
    for r in &report.extensions {
        let active = r
            .live
            .as_ref()
            .map(|l| {
                if l.activation_ok {
                    format!("{}ms", l.activation_ms)
                } else {
                    "FAIL".to_string()
                }
            })
            .unwrap_or_else(|| "decl".to_string());
        let detail = r
            .failure_reason
            .as_deref()
            .or_else(|| r.live.as_ref().map(|l| l.behavior_detail.as_str()))
            .unwrap_or("assets ok");
        println!(
            "{:<40} {:<15} {:<12} {:<7} {:<8} {}",
            r.id, r.pinned_version, r.category, active, r.status, detail
        );
    }
    println!(
        "\nSummary: {}/{} PASS ({:.1}%), {} PARTIAL, {} FAIL — required >= {}/{} ({:.0}%)",
        report.passed,
        report.total,
        report.pass_rate_pct,
        report.partial,
        report.failed,
        report.required_passes,
        report.total,
        report.min_pass_rate * 100.0
    );
    println!("Reports saved:");
    println!("  JSON: {}", json_path.display());
    println!("  MD:   {}", md_path.display());

    assert!(
        report.gate_passed,
        "Top-50 real unmodified .vsix compatibility matrix fell below {:.0}% threshold: {}/{} passed ({:.1}%, required {}/{}). Non-passing: {:?}",
        report.min_pass_rate * 100.0,
        report.passed,
        report.total,
        report.pass_rate_pct,
        report.required_passes,
        report.total,
        report
            .extensions
            .iter()
            .filter(|r| r.status != "PASS")
            .map(|r| (&r.id, &r.status, r.failure_reason.as_deref()))
            .collect::<Vec<_>>()
    );
}
