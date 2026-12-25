//! Application runtime loop, disk configuration/theme/extension discovery,
//! SQLite/in-memory state persistence, `FileSystemWatcher`, `AutoSaveService`,
//! and live `NodeExtHostProcess` lifecycle management.

use crate::cli::{CliOptions, GotoTarget, LogLevel, LogSpec, TransientSessionGuard};
use crate::multi_window::is_code_workspace_file;
use crate::RustCodeContext;
use parking_lot::{Mutex, RwLock};
use rustcode_base::disposable::Disposable;
use rustcode_editor::{AutoSaveConfig, AutoSaveMode, AutoSaveService, Position};
use rustcode_ext_host::manifest::ExtensionLoader;
use rustcode_ext_host::marketplace::WorkspaceExtensionsRecommendations;
use rustcode_ext_host::rpc::{NodeExtHostConfig, NodeExtHostProcess, RpcWireFormat};
use rustcode_ext_host::runtime_health::{
    ExtHostSupervisor, ExtHostWatchdog, WatchdogHealth, WatchdogRecoveryOutcome,
};
use rustcode_ext_host::window::NotificationSeverity;
use rustcode_platform::backups::BackupService;
use rustcode_platform::configuration::policy::{
    default_policy_json_path, SystemEnterprisePolicyProvider,
};
use rustcode_platform::configuration::watcher::WatchedConfigTarget;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::fs::{
    file_uri_to_path, is_file_uri, path_to_file_uri, strip_windows_verbatim_prefix,
    FileChangeEvent, FileChangeType, FileSystemWatcher,
};
use rustcode_platform::os_ux::{
    AppPaths, ArboardClipboardBackend, ClipboardBackend, FileDialogBackend,
    InMemoryClipboardBackend, MockFileDialogBackend,
};
#[cfg(feature = "desktop")]
use rustcode_platform::os_ux::RfdFileDialogBackend;
#[cfg(feature = "desktop")]
use rustcode_platform::storage::SqliteStorageService;
use rustcode_platform::storage::{
    load_workbench_layout_recovering, save_workbench_layout, InMemoryStorageBackend, MementoScope,
    PanelLocation, PersistedEditorGroup, PersistedEditorTab, PersistedPanelLayout,
    PersistedSidebarLayout, PersistedSplitNode, PersistedTabState, PersistedWorkbenchLayout,
    PersistedWorkspaceState, SidebarLocation, SplitOrientation, StorageBackend, StorageError,
    WORKBENCH_LAYOUT_SCHEMA_VERSION,
};
use rustcode_platform::theme::ThemeService;
use rustcode_platform::trust::WorkspaceTrustService;
use rustcode_platform::resolve_locale;
use rustcode_workbench::editor_area::session_plan::{SessionGroupPlan, SessionTabPlan};
use rustcode_workbench::workbench_view::FocusedRegion;
use rustcode_workbench::WorkbenchWindow;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::task::{Context, RawWaker, RawWakerVTable, Waker};
use std::time::{Duration, Instant};

const DEFAULT_EMPTY_WORKSPACE_KEY: &str = "__default_empty_workspace__";

/// Configuration for `RuntimeLoop`.
#[derive(Debug, Clone)]
pub struct RuntimeLoopConfig {
    pub disable_extensions: bool,
    pub spawn_ext_host_on_startup: bool,
    pub node_binary: Option<PathBuf>,
    pub ext_host_entry: Option<PathBuf>,
    pub ext_host_wire_format: RpcWireFormat,
    pub max_ext_host_restarts: usize,
    pub ext_host_restart_backoff: Duration,
    pub ext_host_healthy_reset_after: Duration,
    pub tick_interval: Duration,
    /// Extension IDs disabled only for this session (`--disable-extension <id>`).
    pub disabled_extensions: HashSet<String>,
    /// Optional Node.js V8 inspector port (`--inspect-extensions <port>`).
    pub inspect_extensions: Option<u16>,
    /// Optional Node.js V8 break-on-start inspector port (`--inspect-brk-extensions <port>`).
    pub inspect_brk_extensions: Option<u16>,
    /// Global log level (`--verbose` / `--log <level>`).
    pub log_level: LogLevel,
    /// Per-target log specs (`--log <ext>:<level>`).
    pub log_specs: Vec<LogSpec>,
    /// Whether `--verbose` was passed on the CLI.
    pub verbose: bool,
}

impl Default for RuntimeLoopConfig {
    fn default() -> Self {
        Self {
            disable_extensions: false,
            spawn_ext_host_on_startup: false,
            node_binary: None,
            ext_host_entry: None,
            ext_host_wire_format: RpcWireFormat::ContentLengthJson,
            max_ext_host_restarts: 3,
            ext_host_restart_backoff: Duration::from_millis(150),
            ext_host_healthy_reset_after: Duration::from_secs(60),
            tick_interval: Duration::from_millis(50),
            disabled_extensions: HashSet::new(),
            inspect_extensions: None,
            inspect_brk_extensions: None,
            log_level: LogLevel::Info,
            log_specs: Vec::new(),
            verbose: false,
        }
    }
}

/// Build an [`rustcode_ext_host::marketplace::ExtensionInstaller`] using native
/// `reqwest` (`MarketplaceClient::from_configuration` / `ReqwestHttpClient::from_configuration`)
/// and configured Ed25519 signature verification (`SignatureVerificationPolicy` +
/// `PublisherKeyring::load_from_file`).
pub fn build_configured_extension_installer(
    app_paths: &AppPaths,
    config: &ConfigurationService,
) -> rustcode_ext_host::marketplace::ExtensionInstaller {
    use rustcode_ext_host::marketplace::{
        resolve_marketplace_url_from_config, ExtensionInstaller, MarketplaceClient,
        PublisherKeyring, ReqwestHttpClient, SignatureVerificationPolicy,
    };
    let client = match MarketplaceClient::from_configuration(config) {
        Ok(c) => Arc::new(c),
        Err(_) => {
            let url = resolve_marketplace_url_from_config(config);
            let transport = ReqwestHttpClient::from_configuration(config)
                .unwrap_or_else(|_| ReqwestHttpClient::new());
            Arc::new(MarketplaceClient::new(url, Arc::new(transport)))
        }
    };
    let keyring_path = app_paths.user_data_dir.join("publisher-keyring.json");
    let keyring = Arc::new(PublisherKeyring::load_from_file(&keyring_path).unwrap_or_default());
    let policy = SignatureVerificationPolicy::from_configuration(config);
    ExtensionInstaller::new(client, &app_paths.extensions_dir)
        .with_signature_verification(policy, keyring)
}

/// Dispatcher forwarding validated `rustcode://` / `rustcode-insiders://` URLs into a live window.
struct WindowProtocolDispatcher<'a> {
    window: &'a mut WorkbenchWindow,
}

impl rustcode_platform::os_ux::ProtocolUriDispatcher for WindowProtocolDispatcher<'_> {
    fn dispatch(
        &mut self,
        action: rustcode_platform::os_ux::ProtocolAction,
    ) -> Result<(), String> {
        use rustcode_platform::os_ux::ProtocolAction;
        match action {
            ProtocolAction::OpenFile {
                path,
                line,
                column,
                ..
            } => {
                if path.is_dir() {
                    self.window.open_workspace(&path);
                } else {
                    self.window.open_path(&path, false);
                    if let Some(line_num) = line {
                        let target_line = line_num.saturating_sub(1);
                        let target_col = column.unwrap_or(1).saturating_sub(1);
                        let uri = path_to_file_uri(&path);
                        self.window
                            .view
                            .editor_area
                            .for_each_editor_for_uri_mut(&uri, |ed| {
                                ed.set_primary_position(Position::new(target_line, target_col));
                            });
                    }
                }
                Ok(())
            }
            ProtocolAction::OpenSettings { setting_key, .. } => {
                self.window.open_settings();
                if let Some(key) = setting_key {
                    if let Some(sv) = self
                        .window
                        .view
                        .editor_area
                        .settings_views
                        .get_mut("rustcode://settings")
                    {
                        sv.state.search_query = key;
                    }
                }
                Ok(())
            }
            ProtocolAction::ExtensionUri {
                extension_id,
                path,
                query,
                fragment,
                raw_uri,
                ..
            } => {
                if let Some(bridge) = self.window.language_bridge.clone() {
                    bridge.rpc_bridge.notify(
                        "window.handleUri",
                        serde_json::json!({
                            "extensionId": extension_id,
                            "uri": raw_uri,
                            "path": path,
                            "query": query,
                            "fragment": fragment,
                        }),
                    );
                }
                self.window.view.notifications.push_builtin_info(
                    "builtin:protocolUri",
                    &format!("Dispatched URI to extension '{extension_id}'."),
                    &[],
                );
                Ok(())
            }
        }
    }
}

/// Parse and dispatch a `rustcode://` or `rustcode-insiders://` protocol URI to `window`.
pub fn dispatch_rustcode_uri_to_window(
    window: &mut WorkbenchWindow,
    raw_uri: &str,
) -> Result<rustcode_platform::os_ux::ProtocolAction, String> {
    let mut dispatcher = WindowProtocolDispatcher { window };
    rustcode_platform::os_ux::dispatch_rustcode_uri(raw_uri, &mut dispatcher)
}

fn editor_grid_to_persisted(
    window: &WorkbenchWindow,
    node: &rustcode_workbench::editor_area::EditorGridNode,
) -> PersistedSplitNode {
    use rustcode_workbench::editor_area::{EditorGridNode, SplitDirection};
    match node {
        EditorGridNode::Leaf(group_id) => {
            let mut tabs = Vec::new();
            let mut active_tab_index = None;
            let mut locked = false;
            let mut preview_tab_index = None;
            if let Some(group) = window.view.editor_area.model.group_by_id(*group_id) {
                locked = group.is_locked;
                for (idx, tab) in group.tabs.iter().enumerate() {
                    // Unsaved untitled tabs are kept too, so their backups return to this group
                    // and position.
                    if tab.uri.starts_with("settings://") {
                        continue;
                    }
                    let persisted_idx = tabs.len();
                    if group.active_tab_index == Some(idx) {
                        active_tab_index = Some(persisted_idx);
                    }
                    if tab.is_preview && preview_tab_index.is_none() {
                        preview_tab_index = Some(persisted_idx);
                    }
                    let (cursor_line, cursor_col, scroll_top, scroll_left) = window
                        .view
                        .editor_area
                        .any_editor_for_uri(&tab.uri)
                        .map(|ed| {
                            let pos = ed.primary_position();
                            (pos.line, pos.column, ed.scroll_top, ed.scroll_left)
                        })
                        .unwrap_or((0, 0, 0.0, 0.0));
                    tabs.push(PersistedEditorTab {
                        uri: tab.uri.clone(),
                        title: Some(tab.title.clone()),
                        view_type: None,
                        cursor_line,
                        cursor_col,
                        scroll_top,
                        scroll_left,
                        pinned: tab.is_pinned,
                        preview: tab.is_preview,
                        sticky: false,
                    });
                }
            }
            PersistedSplitNode::Leaf {
                group: PersistedEditorGroup {
                    id: (*group_id as u64).saturating_add(1),
                    tabs,
                    active_tab_index,
                    locked,
                    preview_tab_index,
                },
            }
        }
        EditorGridNode::Split {
            direction,
            ratio,
            first,
            second,
        } => {
            let clamped = if ratio.is_finite() {
                ratio.clamp(0.1, 0.9)
            } else {
                0.5
            };
            PersistedSplitNode::Split {
                orientation: match direction {
                    SplitDirection::Horizontal => SplitOrientation::Horizontal,
                    SplitDirection::Vertical => SplitOrientation::Vertical,
                },
                ratios: vec![clamped, 1.0 - clamped],
                children: vec![
                    editor_grid_to_persisted(window, first),
                    editor_grid_to_persisted(window, second),
                ],
            }
        }
    }
}

/// Capture the full recursive [`PersistedWorkbenchLayout`] for `window`.
pub fn capture_workbench_layout(window: &WorkbenchWindow) -> PersistedWorkbenchLayout {
    let (sb_vis, sec_sb_vis, pan_vis, tb_vis) =
        if let Some(snap) = &window.view.layout.zen_snapshot {
            (
                snap.sidebar_visible,
                snap.secondary_sidebar_visible,
                snap.panel_visible,
                snap.title_bar_visible,
            )
        } else {
            (
                window.view.layout.sidebar_visible,
                window.view.layout.secondary_sidebar_visible,
                window.view.layout.panel_visible,
                window.view.layout.title_bar_visible,
            )
        };
    let sidebar_loc = match window.view.layout.sidebar_location {
        rustcode_workbench::layout::SideBarLocation::Left => SidebarLocation::Left,
        rustcode_workbench::layout::SideBarLocation::Right => SidebarLocation::Right,
    };
    PersistedWorkbenchLayout {
        schema_version: WORKBENCH_LAYOUT_SCHEMA_VERSION,
        editor_layout: editor_grid_to_persisted(window, &window.view.editor_area.model.grid),
        active_group_id: Some(
            (window.view.editor_area.model.active_group_id() as u64).saturating_add(1),
        ),
        primary_sidebar: PersistedSidebarLayout {
            visible: sb_vis,
            location: sidebar_loc,
            width: window.view.layout.sidebar_width,
            active_viewlet_id: Some(window.view.layout.active_sidebar_view.clone()),
        },
        secondary_sidebar: PersistedSidebarLayout {
            visible: sec_sb_vis,
            location: match sidebar_loc {
                SidebarLocation::Left => SidebarLocation::Right,
                SidebarLocation::Right => SidebarLocation::Left,
            },
            width: window.view.layout.secondary_sidebar_width,
            active_viewlet_id: Some(window.view.layout.active_secondary_sidebar_view.clone()),
        },
        panel: PersistedPanelLayout {
            visible: pan_vis,
            location: PanelLocation::from_config_str(window.view.layout.panel_position.as_str()),
            height: window.view.layout.panel_height,
            width: window.view.layout.panel_width,
            maximized: false,
            active_panel_id: Some(window.view.layout.active_panel_tab.clone()),
        },
        activity_bar_visible: window.view.layout.activity_bar_visible,
        status_bar_visible: window.view.layout.status_bar_visible,
        title_bar_visible: tb_vis,
        zoom_level: window.view.layout.zoom_level,
        zen_mode: window.view.layout.zen_mode,
        active_theme_id: Some(window.theme.current().name.clone()),
        ..PersistedWorkbenchLayout::default()
    }
}

fn apply_persisted_split_groups(
    window: &mut WorkbenchWindow,
    node: &PersistedSplitNode,
    is_root: bool,
    plan: &mut SessionTabPlan,
    group_ids: &mut Vec<(u64, usize)>,
) {
    use rustcode_workbench::editor_area::SplitDirection;
    match node {
        PersistedSplitNode::Leaf { group } => {
            let group_id = window.view.editor_area.model.active_group_id();
            group_ids.push((group.id, group_id));
            plan.groups.push(SessionGroupPlan {
                group_id,
                uris: group.tabs.iter().map(|t| t.uri.clone()).collect(),
                active_uri: group
                    .active_tab_index
                    .and_then(|i| group.tabs.get(i))
                    .map(|t| t.uri.clone()),
            });
            if !is_root {
                window
                    .view
                    .editor_area
                    .model
                    .current_group()
                    .tabs
                    .clear();
                window
                    .view
                    .editor_area
                    .model
                    .current_group()
                    .active_tab_index = None;
            }
            for tab in &group.tabs {
                let path = if is_file_uri(&tab.uri) {
                    file_uri_to_path(&tab.uri)
                } else {
                    PathBuf::from(&tab.uri)
                };
                if path.is_file() {
                    window.open_path(&path, tab.preview);
                    if tab.pinned {
                        let cur = window.view.editor_area.model.current_group();
                        if let Some(pos) = cur.tabs.iter().position(|t| t.uri == tab.uri) {
                            cur.pin_tab(pos);
                        }
                    }
                }
            }
            let cur = window.view.editor_area.model.current_group();
            cur.is_locked = group.locked;
            // The saved index counts tabs that may not open (unsaved untitled ones), so find
            // the active tab by its URI.
            let active_uri = group.active_tab_index.and_then(|i| group.tabs.get(i));
            if let Some(idx) =
                active_uri.and_then(|tab| cur.tabs.iter().position(|t| t.uri == tab.uri))
            {
                cur.active_tab_index = Some(idx);
            }
        }
        PersistedSplitNode::Split {
            orientation,
            children,
            ..
        } => {
            let dir = match orientation {
                SplitOrientation::Horizontal => SplitDirection::Horizontal,
                SplitOrientation::Vertical => SplitDirection::Vertical,
            };
            if let Some((first, rest)) = children.split_first() {
                apply_persisted_split_groups(window, first, is_root, plan, group_ids);
                for child in rest {
                    window.view.editor_area.model.split_active_group(dir);
                    apply_persisted_split_groups(window, child, false, plan, group_ids);
                }
            }
        }
    }
}

/// Apply extra CLI launch actions (`--profile`, `-a`/`--add`, `--remove`, `-d`/`--diff`,
/// `-m`/`--merge`, `--open-url` / `rustcode://` URIs) to a bootstrapped window.
pub fn apply_extended_cli_options(window: &mut WorkbenchWindow, opts: &CliOptions) {
    if let Some(ref profile_id) = opts.profile {
        let _ = window.profile_manager.load_from_disk();
        if let Err(err) = window.switch_profile_by_id(profile_id) {
            eprintln!("Warning: could not activate profile '{profile_id}': {err}");
        }
    }
    for folder in &opts.add_folders {
        if folder.is_dir() {
            window.add_folder_to_workspace(folder, None);
        }
    }
    for folder in &opts.remove_folders {
        window.remove_folder_from_workspace(folder);
    }
    for pair in &opts.diff {
        let left_text = std::fs::read_to_string(&pair.left).unwrap_or_default();
        let right_text = std::fs::read_to_string(&pair.right).unwrap_or_default();
        let left_name = pair
            .left
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("left");
        let right_name = pair
            .right
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("right");
        let title = format!("{left_name} <-> {right_name}");
        let uri = format!(
            "diff://{}::{}",
            pair.left.to_string_lossy(),
            pair.right.to_string_lossy()
        );
        window
            .view
            .editor_area
            .open_diff(&uri, &title, &left_text, &right_text);
    }
    if let Some(ref merge) = opts.merge {
        let ours = std::fs::read_to_string(&merge.path1).unwrap_or_default();
        let theirs = std::fs::read_to_string(&merge.path2).unwrap_or_default();
        let base = std::fs::read_to_string(&merge.base).ok();
        let synthesized = rustcode_editor::merge::synthesize_conflict_markers(
            base.as_deref(),
            &ours,
            &theirs,
        );
        let rel = merge
            .result
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("merge-result")
            .to_string();
        let mut model = rustcode_workbench::merge_editor::MergeEditorModel::from_conflict_text(
            merge.result.clone(),
            rel.clone(),
            &synthesized,
        );
        model.base_full_text = base;
        model.current_full_text = Some(ours);
        model.incoming_full_text = Some(theirs);
        let view = rustcode_workbench::merge_editor::MergeEditorView::new(model);
        let uri = format!("merge://{}", merge.result.to_string_lossy());
        window
            .view
            .editor_area
            .open_merge_editor(&uri, &format!("Merge: {rel}"), view);
    }
    for raw_url in &opts.open_urls {
        if let Err(err) = dispatch_rustcode_uri_to_window(window, raw_url) {
            eprintln!("Warning: ignored invalid protocol URI '{raw_url}': {err}");
        }
    }
}

/// Bootstrapped application container ready for headless or desktop execution.
pub struct BootstrappedApp {
    pub context: RustCodeContext,
    pub window: WorkbenchWindow,
    pub app_paths: AppPaths,
    pub runtime_loop: RuntimeLoop,
}

enum RuntimeHandle {
    Owned(tokio::runtime::Runtime),
    Borrowed(tokio::runtime::Handle),
}

impl RuntimeHandle {
    fn acquire() -> Result<Self, String> {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            Ok(Self::Borrowed(handle))
        } else {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .thread_name("rustcode-tokio")
                .build()
                .map_err(|e| format!("Failed to build Tokio runtime: {e}"))?;
            Ok(Self::Owned(rt))
        }
    }

    fn handle(&self) -> &tokio::runtime::Handle {
        match self {
            Self::Owned(rt) => rt.handle(),
            Self::Borrowed(h) => h,
        }
    }
}

/// Open the default `StorageBackend` for `AppPaths` (`SqliteStorageService` under `desktop`,
/// `InMemoryStorageBackend` otherwise).
pub fn open_storage_backend(app_paths: &AppPaths) -> Result<Arc<dyn StorageBackend>, StorageError> {
    #[cfg(feature = "desktop")]
    {
        let sqlite = SqliteStorageService::open(&app_paths.state_db_file)?;
        Ok(Arc::new(sqlite))
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = app_paths;
        Ok(Arc::new(InMemoryStorageBackend::new()))
    }
}

/// Open default storage backend, logging and falling back to in-memory storage on error.
pub fn open_storage_backend_with_fallback(app_paths: &AppPaths) -> Arc<dyn StorageBackend> {
    match open_storage_backend(app_paths) {
        Ok(backend) => backend,
        Err(err) => {
            eprintln!(
                "Warning: failed to initialize persistent storage at '{}': {}; using in-memory fallback",
                app_paths.state_db_file.display(),
                err
            );
            Arc::new(InMemoryStorageBackend::new())
        }
    }
}

/// Construct default OS backends (`ArboardClipboardBackend` + `RfdFileDialogBackend` under `desktop`)
/// or deterministic in-memory backends for tests.
pub fn default_os_ux_backends(
    use_os_backends: bool,
) -> (Arc<dyn ClipboardBackend>, Arc<dyn FileDialogBackend>) {
    let clipboard: Arc<dyn ClipboardBackend> = if use_os_backends {
        Arc::new(ArboardClipboardBackend::new())
    } else {
        Arc::new(InMemoryClipboardBackend::new())
    };

    #[cfg(feature = "desktop")]
    let file_dialog: Arc<dyn FileDialogBackend> = if use_os_backends {
        Arc::new(RfdFileDialogBackend::new())
    } else {
        Arc::new(MockFileDialogBackend::new())
    };

    #[cfg(not(feature = "desktop"))]
    let file_dialog: Arc<dyn FileDialogBackend> = Arc::new(MockFileDialogBackend::new());

    (clipboard, file_dialog)
}

/// Discover and load extensions from `dir` (either an extensions container directory
/// containing `<ext>/package.json` subdirectories, or a single extension directory).
pub fn scan_extensions_dir(loader: &mut ExtensionLoader, dir: &Path) -> usize {
    scan_extensions_dir_for_locale(loader, dir, "en")
}

/// Discover and load extensions from `dir`, applying `package.nls*.json` for `locale`.
pub fn scan_extensions_dir_for_locale(
    loader: &mut ExtensionLoader,
    dir: &Path,
    locale: &str,
) -> usize {
    if !dir.is_dir() {
        return 0;
    }

    let mut loaded_count = 0usize;
    let mut existing_ids: HashSet<String> = loader
        .loaded_extensions()
        .iter()
        .map(|ext| ext.id().to_ascii_lowercase())
        .collect();

    let mut try_load = |ext_dir: &Path| {
        let manifest_path = ext_dir.join("package.json");
        if !manifest_path.is_file() {
            return;
        }
        let Ok(content) = std::fs::read_to_string(&manifest_path) else {
            return;
        };
        let Ok(manifest) = ExtensionLoader::parse_manifest(&content) else {
            return;
        };
        let ext_id = rustcode_ext_host::marketplace::ExtensionInstaller::extension_id(
            &manifest.publisher,
            &manifest.name,
        )
        .to_ascii_lowercase();
        if existing_ids.contains(&ext_id) {
            return;
        }
        if loader.load_from_dir_for_locale(ext_dir, locale).is_ok() {
            existing_ids.insert(ext_id);
            loaded_count += 1;
        }
    };

    if dir.join("package.json").is_file() {
        try_load(dir);
        return loaded_count;
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut subdirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        for sub in subdirs {
            try_load(&sub);
        }
    }

    loaded_count
}

fn discover_builtin_language_packs(ctx: &mut RustCodeContext, locale: &str) {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("resources").join("language-packs"));
            candidates.push(dir.join("..").join("Resources").join("language-packs"));
        }
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("resources")
            .join("language-packs"),
    );

    let mut pack_loader = ExtensionLoader::new();
    for dir in candidates {
        if dir.is_dir() {
            scan_extensions_dir_for_locale(&mut pack_loader, &dir, locale);
        }
    }
    for ext in pack_loader.loaded_extensions() {
        for pack in ext.localization_packs() {
            ctx.localizer.register_language_pack(pack);
        }
    }
    for ext in ctx.ext_loader.loaded_extensions() {
        for pack in ext.localization_packs() {
            ctx.localizer.register_language_pack(pack);
        }
    }
    let _ = ctx.localizer.activate_registered_pack_for_locale();
}

fn resolve_contained_extension_path(extension_root: &Path, rel_path: &str) -> Option<PathBuf> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Guard against Windows-style separators or drive prefixes on Unix hosts before canonicalize.
    if trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.split(['/', '\\']).any(|seg| seg == "..")
        || trimmed
            .as_bytes()
            .get(1)
            .is_some_and(|&b| b == b':' && trimmed.as_bytes()[0].is_ascii_alphabetic())
    {
        return None;
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return None;
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let canon_root = std::fs::canonicalize(extension_root).ok()?;
    let canon_target = std::fs::canonicalize(extension_root.join(rel)).ok()?;
    if !canon_target.starts_with(&canon_root) || !canon_target.is_file() {
        return None;
    }
    Some(canon_target)
}

/// Load any theme JSON files contributed by loaded extensions into `ThemeService`.
pub fn load_extension_themes(themes: &mut ThemeService, loader: &ExtensionLoader) {
    for ext in loader.loaded_extensions() {
        if let Some(contribs) = &ext.manifest.contributes {
            if let Some(theme_contribs) = &contribs.themes {
                for contrib in theme_contribs {
                    let Some(theme_path) =
                        resolve_contained_extension_path(&ext.root_dir, &contrib.path)
                    else {
                        continue;
                    };
                    if let Ok(loaded) = themes.load_theme_from_disk(&theme_path) {
                        if !contrib.label.trim().is_empty() {
                            themes.register_alias(&contrib.label, &loaded.name);
                        }
                    }
                }
            }
        }
    }
}

/// Load any snippet JSON files contributed by loaded extensions into `SnippetRegistry`.
pub fn load_extension_snippets(
    registry: &mut rustcode_editor::SnippetRegistry,
    loader: &ExtensionLoader,
) {
    for ext in loader.loaded_extensions() {
        if let Some(contribs) = &ext.manifest.contributes {
            if let Some(snippet_contribs) = &contribs.snippets {
                for contrib in snippet_contribs {
                    let Some(snippet_path) =
                        resolve_contained_extension_path(&ext.root_dir, &contrib.path)
                    else {
                        continue;
                    };
                    if let Ok(raw) = std::fs::read_to_string(&snippet_path) {
                        let _ = registry.load_vscode_json(&contrib.language, &raw);
                    }
                }
            }
        }
    }
}

/// Load any `language-configuration.json` files contributed by loaded extensions.
pub fn load_extension_language_configs(
    registry: &mut rustcode_editor::LanguageConfigurationRegistry,
    loader: &ExtensionLoader,
) {
    for ext in loader.loaded_extensions() {
        if let Some(contribs) = &ext.manifest.contributes {
            if let Some(langs) = &contribs.languages {
                for lang in langs {
                    let Some(cfg_rel) = &lang.configuration else {
                        continue;
                    };
                    let Some(cfg_path) =
                        resolve_contained_extension_path(&ext.root_dir, cfg_rel)
                    else {
                        continue;
                    };
                    if let Ok(raw) = std::fs::read_to_string(&cfg_path) {
                        let _ = registry.load_from_json_str(&lang.id, &raw);
                    }
                }
            }
        }
    }
}

/// Register extension `contributes.menus` contributions into `ContextMenuRegistry`.
pub fn load_extension_menus(
    registry: &mut rustcode_workbench::context_menu::ContextMenuRegistry,
    loader: &ExtensionLoader,
) {
    for ext in loader.loaded_extensions() {
        let Some(contribs) = &ext.manifest.contributes else {
            continue;
        };
        let Some(menus) = &contribs.menus else {
            continue;
        };
        let mut command_titles = HashMap::new();
        if let Some(cmds) = &contribs.commands {
            for cmd in cmds {
                command_titles.insert(cmd.command.clone(), cmd.title.clone());
            }
        }
        registry.register_contributions(menus, &command_titles);
    }
}

/// Register `contributes.{iconThemes,productIconThemes,jsonValidation,problemMatchers,submenus}` from loaded extensions.
pub fn load_extension_phase10_contribs(ctx: &mut RustCodeContext) {
    for ext in ctx.ext_loader.loaded_extensions() {
        let ext_id = ext.id();
        let Some(contribs) = &ext.manifest.contributes else {
            continue;
        };
        if let Some(icon_themes) = &contribs.icon_themes {
            for it in icon_themes {
                if let Some(path) = resolve_contained_extension_path(&ext.root_dir, &it.path) {
                    let _ = ctx
                        .theme
                        .load_icon_theme_from_disk(&it.id, &it.label, &path);
                }
            }
        }
        if let Some(prod_themes) = &contribs.product_icon_themes {
            for pt in prod_themes {
                if let Some(path) = resolve_contained_extension_path(&ext.root_dir, &pt.path) {
                    let _ = ctx
                        .theme
                        .load_product_icon_theme_from_disk(&pt.id, &pt.label, &path);
                }
            }
        }
        if let Some(json_vals) = &contribs.json_validation {
            for jv in json_vals {
                let _ = ctx.json_validation.register(&ext_id, &ext.root_dir, jv);
            }
        }
        if let Some(matchers) = &contribs.problem_matchers {
            for pm in matchers {
                let _ = ctx.problem_matchers.register(pm.clone());
            }
        }
        if let Some(submenus) = &contribs.submenus {
            ctx.context_menus.register_submenus(submenus);
        }
    }
}

/// Load user settings, user keybindings, workspace settings, built-in themes, and extension discovery.
pub fn load_disk_resources(
    ctx: &mut RustCodeContext,
    app_paths: &AppPaths,
    workspace_roots: &[PathBuf],
    disable_extensions: bool,
) {
    let locale = ctx.localizer.locale();
    load_disk_resources_for_locale(ctx, app_paths, workspace_roots, disable_extensions, &locale);
}

/// Load disk resources and resolve localized extension manifests and language packs for `locale`.
pub fn load_disk_resources_for_locale(
    ctx: &mut RustCodeContext,
    app_paths: &AppPaths,
    workspace_roots: &[PathBuf],
    disable_extensions: bool,
    locale: &str,
) {
    ctx.localizer.set_locale(locale);
    {
        let mut pm = rustcode_platform::profiles::ProfileManager::new(app_paths.profiles_dir());
        let _ = pm.load_from_disk();
        *ctx.profile_manager.lock() = pm;
    }
    if let Err(err) = ctx
        .config
        .load_user_settings_from_disk(&app_paths.settings_file)
    {
        eprintln!("Warning: {err}");
    }

    if let Err(err) = ctx
        .keybindings
        .load_user_keybindings_from_disk(&app_paths.keybindings_file)
    {
        eprintln!("Warning: {err}");
    }

    let _ = ctx.theme.register_builtin_themes(None);

    let policy_provider = SystemEnterprisePolicyProvider::default();
    if let Err(err) = ctx.config.load_policy_from_provider(&policy_provider) {
        eprintln!("Warning: {err}");
    }

    if !disable_extensions {
        scan_extensions_dir_for_locale(&mut ctx.ext_loader, &app_paths.extensions_dir, locale);
    }

    let single_root = workspace_roots.len() == 1;
    for root in workspace_roots {
        let ws_paths = AppPaths::workspace_paths(root);
        if single_root {
            if let Err(err) = ctx
                .config
                .load_workspace_settings_from_disk(&ws_paths.settings_file)
            {
                eprintln!("Warning: {err}");
            }
        } else if let Err(err) = ctx.config.load_folder_settings_from_disk(root) {
            eprintln!("Warning: {err}");
        }
        if !disable_extensions {
            scan_extensions_dir_for_locale(&mut ctx.ext_loader, &ws_paths.extensions_dir, locale);
        }
        if let Ok(recs) = WorkspaceExtensionsRecommendations::load_from_workspace(root) {
            for rec in recs.recommendations {
                if !ctx
                    .recommended_extensions
                    .iter()
                    .any(|r| r.eq_ignore_ascii_case(&rec))
                {
                    ctx.recommended_extensions.push(rec);
                }
            }
        }
    }

    load_extension_themes(&mut ctx.theme, &ctx.ext_loader);
    load_extension_phase10_contribs(ctx);
    load_extension_snippets(&mut ctx.snippets, &ctx.ext_loader);
    // User snippets (`<user data>/snippets`, VS Code layout; filled by the VS Code import).
    crate::migration::load_user_snippets(
        &mut ctx.snippets,
        &crate::migration::user_snippets_dir(app_paths),
        &[
            "plaintext", "rust", "javascript", "typescript", "python", "json", "markdown", "go", "c",
            "cpp", "html", "css", "toml", "yaml",
        ],
    );
    load_extension_language_configs(&mut ctx.language_configs, &ctx.ext_loader);
    load_extension_menus(&mut ctx.context_menus, &ctx.ext_loader);
    discover_builtin_language_packs(ctx, locale);
    ctx.config
        .add_restricted_settings(ctx.ext_loader.restricted_configuration_keys());
    let _ = ctx.theme.sync_with_configuration(&ctx.config);
}

/// Derive a stable storage key for workspace persistence.
pub fn workspace_storage_key(workspace_root: Option<&Path>) -> String {
    match workspace_root {
        Some(path) if !path.as_os_str().is_empty() => {
            let cleaned = strip_windows_verbatim_prefix(path.to_path_buf());
            let canonical = std::fs::canonicalize(&cleaned)
                .map(strip_windows_verbatim_prefix)
                .unwrap_or(cleaned);
            canonical.to_string_lossy().into_owned()
        }
        _ => DEFAULT_EMPTY_WORKSPACE_KEY.to_string(),
    }
}

/// Snapshot open tabs, cursor/scroll positions, layout visibility, and active theme.
pub fn capture_workspace_state(window: &WorkbenchWindow) -> PersistedWorkspaceState {
    let current_group = window.view.editor_area.model.current_group_ref();
    let mut open_files = Vec::new();
    let mut tab_states = Vec::new();
    let mut seen_uris = HashSet::new();

    for group in &window.view.editor_area.model.groups {
        for tab in &group.tabs {
            if !seen_uris.insert(tab.uri.clone()) {
                continue;
            }
            if tab.uri.starts_with("settings://") {
                continue;
            }
            open_files.push(tab.uri.clone());
            if let Some(editor) = window.view.editor_area.any_editor_for_uri(&tab.uri) {
                let pos = editor.primary_position();
                tab_states.push(PersistedTabState {
                    uri: tab.uri.clone(),
                    cursor_line: pos.line,
                    cursor_col: pos.column,
                    scroll_top: editor.scroll_top,
                    scroll_left: editor.scroll_left,
                });
            }
        }
    }

    let (sb_vis, sec_sb_vis, pan_vis, tb_vis) =
        if let Some(snap) = &window.view.layout.zen_snapshot {
            (
                snap.sidebar_visible,
                snap.secondary_sidebar_visible,
                snap.panel_visible,
                snap.title_bar_visible,
            )
        } else {
            (
                window.view.layout.sidebar_visible,
                window.view.layout.secondary_sidebar_visible,
                window.view.layout.panel_visible,
                window.view.layout.title_bar_visible,
            )
        };

    let active_uri = current_group
        .active_tab_index
        .and_then(|idx| current_group.tabs.get(idx))
        .map(|tab| tab.uri.clone())
        .filter(|uri| open_files.contains(uri));

    PersistedWorkspaceState {
        open_files,
        active_tab_index: current_group.active_tab_index,
        tab_states,
        sidebar_visible: sb_vis,
        sidebar_width: window.view.layout.sidebar_width,
        panel_visible: pan_vis,
        panel_height: window.view.layout.panel_height,
        active_theme_id: Some(window.theme.current().name.clone()),
        secondary_sidebar_visible: sec_sb_vis,
        secondary_sidebar_width: window.view.layout.secondary_sidebar_width,
        panel_position: window.view.layout.panel_position.as_str().to_string(),
        panel_width: window.view.layout.panel_width,
        title_bar_visible: tb_vis,
        zoom_level: window.view.layout.zoom_level,
        zen_mode: window.view.layout.zen_mode,
        active_uri,
        expanded_folders: window
            .view
            .explorer
            .model
            .expanded_folder_paths()
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    }
}

const LAST_SESSION_MEMENTO_EXT: &str = "rustcode.workbench";
const LAST_SESSION_MEMENTO_KEY: &str = "lastSessionFolder";

/// Remember which folder this window had open, so a plain start reopens it as VS Code does.
fn save_last_session_folder(
    storage: &dyn StorageBackend,
    folder: Option<&Path>,
) -> Result<(), StorageError> {
    let value = folder.map_or(Value::Null, |f| Value::String(f.to_string_lossy().into_owned()));
    storage.memento_update(
        MementoScope::Global,
        LAST_SESSION_MEMENTO_EXT,
        LAST_SESSION_MEMENTO_KEY,
        Some(value),
    )
}

/// The folder the last closed window had open, if it still exists.
pub fn last_session_folder(storage: &dyn StorageBackend) -> Option<PathBuf> {
    let value = storage
        .memento_get(
            MementoScope::Global,
            LAST_SESSION_MEMENTO_EXT,
            LAST_SESSION_MEMENTO_KEY,
        )
        .ok()
        .flatten()?;
    let path = PathBuf::from(value.as_str()?);
    path.is_dir().then_some(path)
}

/// Save tabs and Explorer state when they changed since `last`, so a crash loses little.
/// Returns the state that is now on disk.
pub fn save_workbench_session_if_changed(
    window: &WorkbenchWindow,
    last: Option<&PersistedWorkspaceState>,
) -> Option<PersistedWorkspaceState> {
    let state = capture_workspace_state(window);
    if last == Some(&state) {
        return None;
    }
    let ws_root = window
        .view
        .workspace
        .folders()
        .first()
        .map(|f| f.path.as_path());
    let key = workspace_storage_key(ws_root);
    window.storage_backend.save_workspace_state(&key, &state).ok()?;
    let _ = save_last_session_folder(window.storage_backend.as_ref(), ws_root);
    Some(state)
}

/// Persist current workspace state and recent workspace entry to `window.storage_backend`.
pub fn save_workbench_state(window: &WorkbenchWindow) -> Result<(), StorageError> {
    let ws_root = window
        .view
        .workspace
        .folders()
        .first()
        .map(|f| f.path.as_path());
    if let Some(root) = ws_root {
        window.storage_backend.add_recent_workspace(root)?;
    }
    let key = workspace_storage_key(ws_root);
    let state = capture_workspace_state(window);
    window.storage_backend.save_workspace_state(&key, &state)?;
    save_last_session_folder(window.storage_backend.as_ref(), ws_root)?;
    let layout = capture_workbench_layout(window);
    save_workbench_layout(window.storage_backend.as_ref(), &key, &layout)
}

/// Restore persisted workspace state (layout, theme, open tabs, active tab, cursor/scroll).
pub fn restore_workbench_state(
    window: &mut WorkbenchWindow,
    workspace_root: Option<&Path>,
) -> Result<bool, StorageError> {
    let key = workspace_storage_key(workspace_root);
    let layout_loaded = load_workbench_layout_recovering(window.storage_backend.as_ref(), &key)
        .ok()
        .filter(|(layout, recovered)| !recovered && layout.editor_layout.group_count() > 1);
    let Some(state) = window.storage_backend.load_workspace_state(&key)? else {
        if let Some((layout, _)) = layout_loaded {
            let plan = restore_split_groups(window, &layout);
            window.view.editor_area.apply_session_tab_plan(&plan);
            window.view.editor_area.pending_session_tab_plan = Some(plan);
            window.sync_all();
            return Ok(true);
        }
        return Ok(false);
    };

    window.view.layout.mutate(|l| {
        l.sidebar_visible = state.sidebar_visible;
        if state.sidebar_width.is_finite() && state.sidebar_width > 50.0 {
            l.sidebar_width = state.sidebar_width;
        }
        l.panel_visible = state.panel_visible;
        if state.panel_height.is_finite() && state.panel_height > 40.0 {
            l.panel_height = state.panel_height;
        }
        l.secondary_sidebar_visible = state.secondary_sidebar_visible;
        if state.secondary_sidebar_width.is_finite() && state.secondary_sidebar_width > 50.0 {
            l.secondary_sidebar_width = state.secondary_sidebar_width;
        }
        if !state.panel_position.is_empty() {
            l.panel_position =
                rustcode_workbench::layout::PanelPosition::from_str_lossy(&state.panel_position);
        }
        if state.panel_width.is_finite() && state.panel_width > 50.0 {
            l.panel_width = state.panel_width;
        }
        l.title_bar_visible = state.title_bar_visible;
        if state.zoom_level.is_finite() {
            l.zoom_level = state.zoom_level.clamp(-5.0, 5.0);
        }
        l.zen_mode = false;
        l.zen_snapshot = None;
        if state.zen_mode {
            l.toggle_zen_mode();
        }
    });

    // `workbench.colorTheme` decides the theme, as in VS Code; the saved name only
    // stands in when the configured theme is not registered (yet).
    let configured_theme_known = window
        .config
        .get::<String>("workbench.colorTheme")
        .is_some_and(|name| window.theme.get_theme(&name).is_some());
    if let Some(theme_name) = state
        .active_theme_id
        .as_ref()
        .filter(|_| !configured_theme_known)
    {
        if window.theme.set_theme_by_name(theme_name).is_ok() {
            let active_theme = window.theme.current().clone();
            window.view.editor_area.for_each_editor_mut(|_, ed| {
                ed.set_theme(active_theme.clone());
            });
        }
    }

    let mut plan = SessionTabPlan::default();
    if let Some((layout, _)) = layout_loaded {
        plan = restore_split_groups(window, &layout);
    } else {
        for uri in &state.open_files {
            let path = if is_file_uri(uri) {
                file_uri_to_path(uri)
            } else {
                PathBuf::from(uri)
            };
            if path.is_file() {
                window.open_path(&path, false);
            }
        }
    }

    for tab_state in &state.tab_states {
        window
            .view
            .editor_area
            .for_each_editor_for_uri_mut(&tab_state.uri, |ed| {
                let line_count = ed.buffer.read().line_count().max(1);
                let line = tab_state.cursor_line.min(line_count - 1);
                let line_len = ed
                    .buffer
                    .read()
                    .get_line_content(line)
                    .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
                let col = tab_state.cursor_col.min(line_len);
                ed.set_primary_position(Position::new(line, col));
                if tab_state.scroll_top.is_finite() && tab_state.scroll_top >= 0.0 {
                    ed.scroll_top = tab_state.scroll_top;
                }
                if tab_state.scroll_left.is_finite() && tab_state.scroll_left >= 0.0 {
                    ed.scroll_left = tab_state.scroll_left;
                }
            });
    }

    let expanded: Vec<PathBuf> = state.expanded_folders.iter().map(PathBuf::from).collect();
    window
        .view
        .explorer
        .model
        .restore_expanded_folders(&expanded);

    let active_by_uri = state.active_uri.as_ref().and_then(|uri| {
        window
            .view
            .editor_area
            .model
            .current_group_ref()
            .tabs
            .iter()
            .position(|tab| &tab.uri == uri)
    });
    if let Some(idx) = active_by_uri.or(state.active_tab_index) {
        let tab_count = window.view.editor_area.model.current_group_ref().tabs.len();
        if idx < tab_count {
            window
                .view
                .editor_area
                .model
                .current_group()
                .active_tab_index = Some(idx);
            window.view.editor_area.sync_editor_focus();
            window
                .view
                .editor_area
                .sync_breadcrumbs(Some(&window.view.workspace));
        }
    }

    if plan.groups.is_empty() && window.view.editor_area.model.groups.len() == 1 {
        plan = SessionTabPlan {
            groups: vec![SessionGroupPlan {
                group_id: window.view.editor_area.model.active_group_id(),
                uris: state.open_files.clone(),
                active_uri: state.active_uri.clone(),
            }],
            active_group_id: None,
        };
    }
    // Unsaved files come back later from their backups; the plan puts them in place and
    // restores the active tab and group after them.
    window.view.editor_area.apply_session_tab_plan(&plan);
    window
        .view
        .editor_area
        .sync_breadcrumbs(Some(&window.view.workspace));
    window.view.editor_area.pending_session_tab_plan = Some(plan);

    window.sync_all();
    Ok(true)
}

/// Recreate the saved editor groups and return where each tab and the focus belong.
fn restore_split_groups(
    window: &mut WorkbenchWindow,
    layout: &PersistedWorkbenchLayout,
) -> SessionTabPlan {
    let mut plan = SessionTabPlan::default();
    let mut group_ids = Vec::new();
    apply_persisted_split_groups(
        window,
        &layout.editor_layout,
        true,
        &mut plan,
        &mut group_ids,
    );
    plan.active_group_id = layout.active_group_id.and_then(|saved| {
        group_ids
            .iter()
            .find(|(old, _)| *old == saved)
            .map(|(_, new)| *new)
    });
    plan
}

/// Persist or query extension `Memento` (`globalState` / `workspaceState`) via `StorageBackend`.
pub fn memento_get(
    storage: &dyn StorageBackend,
    scope: MementoScope,
    ext_id: &str,
    key: &str,
) -> Result<Option<Value>, StorageError> {
    storage.memento_get(scope, ext_id, key)
}

pub fn memento_update(
    storage: &dyn StorageBackend,
    scope: MementoScope,
    ext_id: &str,
    key: &str,
    value: Option<Value>,
) -> Result<(), StorageError> {
    storage.memento_update(scope, ext_id, key, value)
}

fn apply_paths_and_goto(
    window: &mut WorkbenchWindow,
    paths: &[PathBuf],
    goto: &[GotoTarget],
    restore_saved: bool,
    allow_empty_restore: bool,
) {
    let mut code_workspace_files = Vec::new();
    let mut workspace_dirs = Vec::new();
    let mut file_paths = Vec::new();

    for path in paths {
        // `rustcode .` names the folder after the directory, not ".".
        let path = std::path::absolute(path).unwrap_or_else(|_| path.clone());
        if is_code_workspace_file(&path) {
            code_workspace_files.push(path);
        } else if path.is_dir() {
            workspace_dirs.push(path);
        } else {
            file_paths.push(path);
        }
    }

    let restore_mode = window
        .config
        .get::<String>("window.restoreWindows")
        .map(|s| rustcode_platform::WindowRestoreMode::from_config_str(&s))
        .unwrap_or_default();

    if let Some(ws_file) = code_workspace_files.first() {
        if let Err(err) = window.open_workspace_file(ws_file) {
            eprintln!(
                "Warning: failed to open workspace file '{}': {err}",
                ws_file.display()
            );
        }
        for extra_dir in &workspace_dirs {
            let cleaned = strip_windows_verbatim_prefix(extra_dir.clone());
            let _ = window.add_folder_to_workspace(&cleaned, None);
        }
        let restore_key_path = window
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.clone())
            .unwrap_or_else(|| ws_file.clone());
        if restore_saved
            && restore_mode.should_restore_workbench_session(true)
            && file_paths.is_empty()
            && goto.is_empty()
        {
            let _ = restore_workbench_state(window, Some(&restore_key_path));
        }
    } else if let Some(first_dir) = workspace_dirs.first() {
        if window.view.workspace.folders().is_empty() {
            window.open_workspace(first_dir);
            for extra_dir in workspace_dirs.iter().skip(1) {
                let cleaned = strip_windows_verbatim_prefix(extra_dir.clone());
                let _ = window.add_folder_to_workspace(&cleaned, None);
            }
        } else {
            for dir in &workspace_dirs {
                let cleaned = strip_windows_verbatim_prefix(dir.clone());
                let _ = window.add_folder_to_workspace(&cleaned, None);
            }
        }
        if workspace_dirs.len() > 1 {
            window
                .view
                .explorer
                .model
                .sync_from_workspace(&window.view.workspace);
        }
        if restore_saved
            && restore_mode.should_restore_workbench_session(true)
            && file_paths.is_empty()
            && goto.is_empty()
        {
            let _ = restore_workbench_state(window, Some(first_dir));
        }
    } else if restore_saved && file_paths.is_empty() && goto.is_empty() && allow_empty_restore {
        // A plain start reopens the folder of the last session, with its tabs.
        let last_folder = last_session_folder(window.storage_backend.as_ref())
            .filter(|_| window.view.workspace.folders().is_empty());
        match last_folder {
            Some(folder) if restore_mode.should_restore_workbench_session(true) => {
                window.open_workspace(&folder);
                let _ = restore_workbench_state(window, Some(&folder));
            }
            _ if restore_mode.should_restore_workbench_session(false) => {
                let _ = restore_workbench_state(window, None);
            }
            _ => {}
        }
    }

    for file in &file_paths {
        window.open_path(file, false);
    }

    for target in goto {
        open_goto_target(window, target);
    }
}

/// Finalize dirty-buffer backups on window close or application shutdown per `files.hotExit`.
pub fn finalize_window_hot_exit(window: &mut WorkbenchWindow, app_exiting: bool) {
    window.sync_hot_exit_config();
    if window.backs_up_on_close(app_exiting) {
        window.flush_backups();
    } else {
        window.backup_service.clear_tracked_backups();
    }
}

/// Whether a change at this workspace-relative path can alter what source control shows.
/// Build output and git's own bookkeeping change constantly and are left out.
fn affects_source_control(relative: &Path) -> bool {
    let mut parts = relative.components().map(|c| c.as_os_str().to_string_lossy());
    while let Some(part) = parts.next() {
        match part.as_ref() {
            "node_modules" | "target" => return false,
            ".git" => {
                return matches!(
                    parts.next().as_deref(),
                    None | Some("HEAD" | "index" | "refs" | "MERGE_HEAD" | "packed-refs")
                );
            }
            _ => {}
        }
    }
    true
}

/// Apply CLI positional `[path...]` and `--goto <file:line[:col]>` arguments to `window`.
pub fn apply_cli_targets(window: &mut WorkbenchWindow, opts: &CliOptions, restore_saved: bool) {
    let allow_empty_restore =
        !opts.headless && opts.smoke_screenshot.is_none() && opts.test_driver.is_none();
    apply_paths_and_goto(
        window,
        &opts.paths,
        &opts.goto,
        restore_saved,
        allow_empty_restore,
    );
}

/// Apply an IPC [`crate::multi_window::OpenRequest`] to an existing or newly opened window.
pub fn apply_open_request(
    window: &mut WorkbenchWindow,
    req: &crate::multi_window::OpenRequest,
) {
    let had_folders = !window.view.workspace.folders().is_empty();
    apply_paths_and_goto(window, &req.paths, &req.goto, !had_folders, false);
    window.sync_all();
}

/// Open a `--goto` file and jump cursor to its clamped 0-based line & column.
pub fn open_goto_target(window: &mut WorkbenchWindow, target: &GotoTarget) {
    window.open_path(&target.path, false);
    if let Some(editor) = window.view.editor_area.active_editor_mut() {
        let line_count = editor.buffer.read().line_count().max(1);
        let line = target.line_zero_based().min(line_count - 1);
        let line_utf16_len = editor
            .buffer
            .read()
            .get_line_content(line)
            .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
        let col = target.col_zero_based().min(line_utf16_len);
        editor.jump_to_position_and_unfold(Position::new(line, col));
    }
}

/// Configure isolated storage roots, persistent Memento storage (`with_sqlite_path` under
/// `desktop`), clipboard, OS secrets, and production interactive `await_responses` handling on a
/// window's `LanguageFeatureBridge`.
pub fn configure_window_ext_host_bridge(
    bridge: &rustcode_ext_host::LanguageFeatureBridge,
    app_paths: &AppPaths,
    workspace_root: Option<&Path>,
    storage_backend: &Arc<dyn StorageBackend>,
    clipboard_backend: &Arc<dyn ClipboardBackend>,
    use_os_backends: bool,
) {
    bridge
        .storage_manager
        .set_user_data_dir(&app_paths.user_data_dir);
    bridge
        .storage_manager
        .set_workspace_key(workspace_root.map(|r| workspace_storage_key(Some(r))));
    #[cfg(feature = "desktop")]
    {
        if (*bridge.storage_manager)
            .clone()
            .with_sqlite_path(&app_paths.state_db_file)
            .is_err()
        {
            bridge
                .storage_manager
                .set_storage_backend(Arc::clone(storage_backend));
        }
    }
    #[cfg(not(feature = "desktop"))]
    {
        bridge
            .storage_manager
            .set_storage_backend(Arc::clone(storage_backend));
    }
    bridge
        .env_manager
        .set_storage_roots(&bridge.storage_roots());
    bridge
        .env_manager
        .set_platform_clipboard(Arc::clone(clipboard_backend));
    if use_os_backends {
        bridge.secret_manager.set_backend(Arc::new(
            rustcode_platform::OsKeyringSecretStorageBackend::new(
                "rustcode",
                app_paths.secrets_dir(),
            ),
        ));
        bridge.window_manager.set_await_responses(true);
        bridge
            .window_manager
            .set_response_timeout(Some(Duration::from_secs(300)));
    }
}

/// Resolve the active `bundle.l10n[.<locale>].json` path from loaded extension contributions
/// so the Node.js extension host receives `RUSTCODE_L10N_BUNDLE`.
pub fn resolve_l10n_bundle_path(loader: &ExtensionLoader, locale: &str) -> Option<PathBuf> {
    let registry = loader.contribution_registry();
    for ext in loader.loaded_extensions() {
        if let Some(path) = registry.l10n_bundle_path(&ext.id(), locale) {
            return Some(path);
        }
    }
    None
}

/// Bootstrap a full `RustCodeContext`, `WorkbenchWindow`, and `RuntimeLoop` from `CliOptions`.
pub fn bootstrap_app(
    opts: &CliOptions,
    use_os_backends: bool,
) -> Result<BootstrappedApp, String> {
    let resolved_paths = opts
        .resolve_app_paths()
        .map_err(|e| format!("Failed to resolve application paths: {e}"))?;
    let app_paths = resolved_paths.paths;
    let transient_guard = resolved_paths.transient_guard;

    let storage_backend = open_storage_backend_with_fallback(&app_paths);
    let (clipboard_backend, file_dialog_backend) = default_os_ux_backends(use_os_backends);

    let code_workspace_files: Vec<PathBuf> = opts
        .paths
        .iter()
        .filter(|p| is_code_workspace_file(p))
        .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()))
        .collect();
    let mut workspace_dirs: Vec<PathBuf> = opts
        .paths
        .iter()
        .filter(|p| p.is_dir())
        .cloned()
        .collect();
    if let Some(ws_file) = code_workspace_files.first() {
        if let Ok(ws) = rustcode_workbench::workspace::Workspace::from_code_workspace_file(ws_file) {
            for folder in ws.folders() {
                if !workspace_dirs
                    .iter()
                    .any(|existing| rustcode_platform::paths_equivalent(existing, &folder.path))
                {
                    workspace_dirs.push(folder.path.clone());
                }
            }
        }
    }

    let effective_locale = resolve_locale(opts.locale.as_deref(), Some(&app_paths.argv_file()));
    let mut context = RustCodeContext::new();
    context.localizer.set_locale(&effective_locale);
    if context
        .localizer
        .discover_language_packs_in_dir(&app_paths.extensions_dir)
        > 0
    {
        let _ = context.localizer.activate_registered_pack_for_locale();
    }
    let initial_ws_root = workspace_dirs.first().map(PathBuf::as_path);
    configure_window_ext_host_bridge(
        &context.language_bridge,
        &app_paths,
        initial_ws_root,
        &storage_backend,
        &clipboard_backend,
        use_os_backends,
    );

    rustcode_platform::startup_trace::mark("bootstrap: context created");
    load_disk_resources_for_locale(
        &mut context,
        &app_paths,
        &workspace_dirs,
        opts.disable_extensions,
        &effective_locale,
    );
    rustcode_platform::startup_trace::mark("bootstrap: settings, themes and extensions loaded");
    if let Some(ws_file) = code_workspace_files.first() {
        if let Err(err) = context.config.load_code_workspace_from_disk(ws_file) {
            eprintln!("Warning: {err}");
        }
    }

    let shared_ext_loader = Arc::new(RwLock::new(context.ext_loader.clone()));
    context
        .language_bridge
        .set_extension_loader(Arc::clone(&shared_ext_loader));
    context.set_shared_extension_loader(Arc::clone(&shared_ext_loader));
    context.configure_window_bridge_env(
        app_paths.clone(),
        Arc::clone(&storage_backend),
        Arc::clone(&clipboard_backend),
        use_os_backends,
    );

    let trust_service = WorkspaceTrustService::from_app_paths(&app_paths);
    trust_service.sync_from_config(&context.config);
    let backup_service = Arc::new(BackupService::from_app_paths(&app_paths, initial_ws_root));
    if let Some(program) = context
        .config
        .get::<String>("crash.helperProgram")
        .or_else(|| std::env::var("RUSTCODE_CRASH_HELPER").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let args = context
            .config
            .get::<Vec<String>>("crash.helperArgs")
            .unwrap_or_default();
        crate::crash_recovery::set_out_of_process_crash_helper(Some(
            crate::crash_recovery::OutOfProcessCrashHelper {
                program: PathBuf::from(program),
                args,
            },
        ));
    }
    crate::crash_recovery::install_panic_hook(
        app_paths.crashes_dir(),
        Arc::clone(&backup_service),
    );
    context.extension_installer = Some(Arc::new(build_configured_extension_installer(
        &app_paths,
        &context.config,
    )));
    context.background_marketplace = use_os_backends;

    let disabled_extensions: HashSet<String> = opts
        .disable_extension
        .iter()
        .map(|id| id.trim().to_ascii_lowercase())
        .filter(|id| !id.is_empty())
        .collect();
    let runtime_cfg = RuntimeLoopConfig {
        disable_extensions: opts.disable_extensions,
        disabled_extensions,
        inspect_extensions: opts.inspect_extensions,
        inspect_brk_extensions: opts.inspect_brk_extensions,
        log_level: opts.effective_global_log_level(),
        log_specs: opts.log_specs.clone(),
        verbose: opts.verbose,
        ..RuntimeLoopConfig::default()
    };
    let mut runtime_loop =
        RuntimeLoop::new_with_shared_loader(runtime_cfg, Arc::clone(&shared_ext_loader))?;
    rustcode_platform::startup_trace::mark("bootstrap: runtime loop started");
    runtime_loop._transient_guard = transient_guard;
    runtime_loop
        .updater
        .set_updates_dir(app_paths.user_data_dir.join("updates"));
    runtime_loop.app_paths = Some(app_paths.clone());

    // Enter the Tokio runtime guard during startup window initialization so CLI-opened files
    // immediately have `Handle::try_current()` available for LSP/DAP/TreeView attachment.
    let rt_handle = runtime_loop.tokio_handle().clone();
    let _rt_guard = rt_handle.enter();

    let mut window = context
        .create_window()
        .with_argv_path(app_paths.argv_file())
        .with_user_settings_path(app_paths.settings_file.clone())
        .with_user_keybindings_path(app_paths.keybindings_file.clone())
        .with_trust_service(trust_service)
        .with_backup_service(backup_service)
        .with_storage_backend(storage_backend)
        .with_clipboard_backend(clipboard_backend)
        .with_file_dialog_backend(file_dialog_backend)
        .with_pty_enabled(use_os_backends);

    // Load user snippets (`<user_data_dir>/snippets` — `<lang>.json` & `*.code-snippets`),
    // user tasks (`User/tasks.json`), and configure Local History storage root (`<user_data_dir>/History`).
    let _ = window.load_user_snippets_from_dir(&app_paths.user_data_dir.join("snippets"));
    if let Ok(user_tasks) =
        crate::migration::load_user_tasks(&crate::migration::user_tasks_file(&app_paths))
    {
        window.user_tasks = user_tasks;
    }
    window.set_local_history_root(app_paths.user_data_dir.join("History"));

    // Real OS backends mean a desktop window: enable live background git, shell-integrated
    // local PTYs, terminal-backed tasks, session persistence, and webview state persistence.
    window.background_git = use_os_backends;
    if use_os_backends {
        window.view.terminal_panel.set_default_pty_spawner(Some(Arc::new(
            rustcode_terminal::LocalPtySpawner::new()
                .with_shell_integration(rustcode_terminal::ShellIntegrationConfig::default()),
        )));
        window.task_runner.use_pty_terminal_launcher();
    }

    let interactive_desktop =
        use_os_backends && opts.smoke_screenshot.is_none() && opts.test_driver.is_none();
    window.set_webview_state_path(Some(app_paths.user_data_dir.join("webview-state.json")));
    if use_os_backends {
        let session_path = app_paths.user_data_dir.join("terminal-sessions.json");
        // Restored after the folder opens below, so terminals come back per workspace.
        let _ = window.configure_terminal_session_store(session_path, false);
        if interactive_desktop {
            let _ = window.restore_webview_states();
        }
    }
    apply_paths_and_goto(
        &mut window,
        &opts.paths,
        &opts.goto,
        true,
        interactive_desktop,
    );
    if use_os_backends && interactive_desktop {
        let _ = window.restore_terminal_sessions();
    }
    apply_extended_cli_options(&mut window, opts);
    window.sync_extensions_workspace_context();
    if let Some(bridge) = &window.language_bridge {
        let ws_root = window
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.as_path());
        if let Some(root) = ws_root {
            bridge
                .storage_manager
                .set_workspace_key(Some(workspace_storage_key(Some(root))));
            bridge
                .env_manager
                .set_storage_roots(&bridge.storage_roots());
        }
    }
    window.sync_workspace_backup_root();
    let prior_crashes =
        crate::crash_recovery::detect_unacknowledged_crashes(&app_paths.crashes_dir());
    let has_cli_files = !opts.goto.is_empty()
        || opts
            .paths
            .iter()
            .any(|p| !p.is_dir() && !is_code_workspace_file(p));
    let restored_backups = if !has_cli_files || !prior_crashes.is_empty() {
        window.restore_workspace_backups()
    } else {
        0
    };
    if !prior_crashes.is_empty() {
        window.last_crash_report_path = prior_crashes.last().map(|c| c.path.clone());
        let latest_name = prior_crashes
            .last()
            .map(|c| c.file_name.as_str())
            .unwrap_or("crash-report.txt");
        let detail = format!(
            "Crash report saved to '{}'. Restored {} unsaved buffer(s).",
            latest_name, restored_backups
        );
        window.view.notifications.push_builtin_toast(
            "builtin:crashRecovery",
            NotificationSeverity::Warning,
            "RustCode recovered from a previous crash.",
            Some(&detail),
            &["Open Crash Report", "Dismiss"],
        );
        let _ = crate::crash_recovery::acknowledge_crash_reports(
            &app_paths.crashes_dir(),
            &prior_crashes,
        );
    }
    window.sync_backups();
    window.sync_workspace_trust();
    window.sync_extension_trust_state(&shared_ext_loader.read());
    if interactive_desktop {
        let _ = window.maybe_show_startup_trust_prompt();
    }

    // First run: offer to import from VS Code when it is installed and RustCode has no settings.
    if interactive_desktop && !app_paths.settings_file.exists() {
        let installs = crate::migration::discover_installs(&crate::migration::HostEnv::from_process());
        if let Some(install) = installs.first() {
            window.view.notifications.push_builtin_info(
                "builtin:importVSCode",
                &format!(
                    "Welcome to RustCode! Import your settings, keybindings and extensions from {}?",
                    install.name
                ),
                &["Import", "Not Now"],
            );
        }
    }
    runtime_loop.register_contributed_command_stubs(&mut window);

    if let Some(target) = crate::remote::remote_target(opts)? {
        runtime_loop.connect_remote(&mut window, &target.authority, &target.paths)?;
    }

    drop(_rt_guard);

    Ok(BootstrappedApp {
        context,
        window,
        app_paths,
        runtime_loop,
    })
}

type PendingHeartbeatSlot = Arc<Mutex<Option<(Instant, Result<u64, String>)>>>;
type PendingCommandActivations = Arc<Mutex<Vec<(String, Option<Value>)>>>;
type CommandActivationRoute = (
    Weak<rustcode_workbench::window::WindowCommandSink>,
    PendingCommandActivations,
);
type CommandActivationRoutes = Arc<Mutex<Vec<CommandActivationRoute>>>;
type ActiveCommandWindowSink =
    Arc<Mutex<Option<Weak<rustcode_workbench::window::WindowCommandSink>>>>;
type WakeCallbackSlot = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;

/// How often the remote is asked which ports are listening.
const PORT_POLL: Duration = Duration::from_secs(3);
/// Most ports forwarded without being asked.
const MAX_AUTO_FORWARDS: usize = 20;

#[derive(Default)]
struct PortDetection {
    watcher: rustcode_remote::PortWatcher,
    pending: Option<std::sync::mpsc::Receiver<Vec<u16>>>,
    last_poll: Option<Instant>,
    forwarded: HashSet<u16>,
}

const DEFAULT_WINDOW_STATE_KEY: usize = 0;

fn window_runtime_key(window: &WorkbenchWindow) -> usize {
    Arc::as_ptr(&window.command_sink) as usize
}

/// Isolated per-window extension host supervisor, watchdog, and activation lifecycle state so
/// every desktop window owns its own dedicated `NodeExtHostProcess` / `ExtHostSupervisor`.
struct WindowExtHostState {
    supervisor: Option<Arc<tokio::sync::Mutex<ExtHostSupervisor>>>,
    manual_process: Option<NodeExtHostProcess>,
    bridge: Option<Arc<rustcode_ext_host::LanguageFeatureBridge>>,
    running_flag: Arc<AtomicBool>,
    pid_cache: Arc<AtomicU32>,
    shutting_down: bool,
    spawn_failed_permanently: bool,
    restart_count: usize,
    next_restart_at: Option<Instant>,
    last_healthy_at: Option<Instant>,
    activated_extension_ids: HashSet<String>,
    activating_extension_ids: Arc<Mutex<HashSet<String>>>,
    dispatched_activation_events: HashSet<String>,
    /// Per-window queued `(command_id, optional_args)` waiting for `onCommand:<cmd>` activation + re-execution.
    pending_command_activations: PendingCommandActivations,
    watchdog: ExtHostWatchdog,
    pending_heartbeat_result: PendingHeartbeatSlot,
    pending_recovery_outcome: Arc<Mutex<Option<WatchdogRecoveryOutcome>>>,
    recovery_in_flight: Arc<AtomicBool>,
    manual_restart_pending_outcome: bool,
    recovery_history: Vec<WatchdogRecoveryOutcome>,
    last_supervisor_poll: Option<Instant>,
    watchdog_warning_shown: bool,
    last_workspace_roots: Vec<PathBuf>,
    workspace_contains_checked: bool,
}

impl WindowExtHostState {
    fn new(config: &RuntimeLoopConfig) -> Self {
        let base_wd = ExtHostWatchdog::default();
        let watchdog = ExtHostWatchdog::new(
            base_wd.heartbeat_interval(),
            base_wd.unresponsive_threshold(),
            config.max_ext_host_restarts as u32,
        )
        .with_backoff(
            config.ext_host_restart_backoff,
            config
                .ext_host_restart_backoff
                .saturating_mul(16)
                .max(Duration::from_secs(30)),
        );
        Self {
            supervisor: None,
            manual_process: None,
            bridge: None,
            running_flag: Arc::new(AtomicBool::new(false)),
            pid_cache: Arc::new(AtomicU32::new(0)),
            shutting_down: false,
            spawn_failed_permanently: false,
            restart_count: 0,
            next_restart_at: None,
            last_healthy_at: None,
            activated_extension_ids: HashSet::new(),
            activating_extension_ids: Arc::new(Mutex::new(HashSet::new())),
            dispatched_activation_events: HashSet::new(),
            pending_command_activations: Arc::new(Mutex::new(Vec::new())),
            watchdog,
            pending_heartbeat_result: Arc::new(Mutex::new(None)),
            pending_recovery_outcome: Arc::new(Mutex::new(None)),
            recovery_in_flight: Arc::new(AtomicBool::new(false)),
            manual_restart_pending_outcome: false,
            recovery_history: Vec::new(),
            last_supervisor_poll: None,
            watchdog_warning_shown: false,
            last_workspace_roots: Vec::new(),
            workspace_contains_checked: false,
        }
    }

    fn has_host(&self) -> bool {
        self.supervisor.is_some() || self.manual_process.is_some()
    }

    fn is_running(&self) -> bool {
        if let Some(proc) = &self.manual_process {
            return proc.is_running();
        }
        if let Some(sup) = &self.supervisor {
            if let Ok(guard) = sup.try_lock() {
                let alive = guard.process().is_some_and(NodeExtHostProcess::is_running);
                self.running_flag.store(alive, Ordering::Release);
                return alive;
            }
            return self.running_flag.load(Ordering::Acquire);
        }
        false
    }

    fn pid(&self) -> Option<u32> {
        if let Some(proc) = &self.manual_process {
            return proc.pid();
        }
        if let Some(sup) = &self.supervisor {
            if let Ok(guard) = sup.try_lock() {
                let p = guard.process().and_then(NodeExtHostProcess::pid);
                self.pid_cache.store(p.unwrap_or(0), Ordering::Release);
                return p;
            }
            let cached = self.pid_cache.load(Ordering::Acquire);
            return if cached > 0 { Some(cached) } else { None };
        }
        None
    }
}

/// Isolated per-window file watcher, auto-save, trust, extension host, and config revision state
/// so multiple desktop windows never steal each other's FS events, thrash trust, cross-save
/// buffers, or share a single extension host process.
struct PerWindowRuntimeState {
    watcher: Option<FileSystemWatcher>,
    watched_roots: HashSet<PathBuf>,
    fs_events: Arc<Mutex<Vec<FileChangeEvent>>>,
    _fs_sub: Option<Box<dyn Disposable>>,
    keybindings_watcher: Option<FileSystemWatcher>,
    _keybindings_sub: Option<Box<dyn Disposable>>,
    keybindings_dirty: Arc<AtomicBool>,
    watched_keybindings_path: Option<PathBuf>,
    config_hot_reload_enabled: bool,
    watched_config_folders: HashMap<PathBuf, bool>,
    watched_workspace_file: Option<PathBuf>,
    watched_policy_file: Option<PathBuf>,
    last_watcher_exclude_config_rev: u64,
    auto_save: AutoSaveService,
    tracked_doc_versions: HashMap<PathBuf, u64>,
    last_focused_doc_path: Option<PathBuf>,
    last_focused_region: FocusedRegion,
    conflict_notified_paths: HashSet<PathBuf>,
    last_auto_save_setting: Option<(String, u64)>,
    last_auto_save_config_rev: u64,
    last_hot_exit_config_rev: u64,
    /// Tabs and Explorer state last written for crash recovery, and when.
    last_saved_session: Option<PersistedWorkspaceState>,
    last_session_save_at: Option<Instant>,
    deferred_trust_events: Vec<String>,
    last_known_trusted: Option<bool>,
    attempted_pty_upgrade_ids: HashSet<String>,
    ext_host: WindowExtHostState,
}

impl PerWindowRuntimeState {
    fn new(
        wake_callback: &WakeCallbackSlot,
        config: &RuntimeLoopConfig,
        cfg_service: Option<&ConfigurationService>,
    ) -> Self {
        let fs_events: Arc<Mutex<Vec<FileChangeEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let (watcher, fs_sub) = match FileSystemWatcher::new() {
            Ok(w) => {
                if let Some(cfg_svc) = cfg_service {
                    w.set_exclude_from_config(cfg_svc);
                }
                let q = Arc::clone(&fs_events);
                let wake = Arc::clone(wake_callback);
                let sub = w.on_any_event.event().attach(move |ev| {
                    let was_empty = {
                        let mut guard = q.lock();
                        let empty = guard.is_empty();
                        guard.push(ev.clone());
                        empty
                    };
                    if was_empty {
                        if let Some(cb) = wake.lock().as_ref().cloned() {
                            cb();
                        }
                    }
                });
                (Some(w), Some(sub))
            }
            Err(err) => {
                eprintln!("Warning: failed to initialize FileSystemWatcher: {err}");
                (None, None)
            }
        };

        Self {
            watcher,
            watched_roots: HashSet::new(),
            fs_events,
            _fs_sub: fs_sub,
            keybindings_watcher: None,
            _keybindings_sub: None,
            keybindings_dirty: Arc::new(AtomicBool::new(false)),
            watched_keybindings_path: None,
            config_hot_reload_enabled: false,
            watched_config_folders: HashMap::new(),
            watched_workspace_file: None,
            watched_policy_file: None,
            last_watcher_exclude_config_rev: cfg_service.map_or(u64::MAX, |c| c.revision()),
            auto_save: AutoSaveService::new(AutoSaveConfig::default()),
            tracked_doc_versions: HashMap::new(),
            last_focused_doc_path: None,
            last_focused_region: FocusedRegion::Editor,
            conflict_notified_paths: HashSet::new(),
            last_auto_save_setting: None,
            last_auto_save_config_rev: u64::MAX,
            last_hot_exit_config_rev: u64::MAX,
            last_saved_session: None,
            last_session_save_at: None,
            deferred_trust_events: Vec::new(),
            last_known_trusted: None,
            attempted_pty_upgrade_ids: HashSet::new(),
            ext_host: WindowExtHostState::new(config),
        }
    }

    fn watch_directory(&mut self, dir: &Path) -> Result<(), String> {
        let cleaned = strip_windows_verbatim_prefix(dir.to_path_buf());
        if !cleaned.is_dir() || self.watched_roots.contains(&cleaned) {
            return Ok(());
        }
        if let Some(watcher) = &mut self.watcher {
            watcher
                .watch(&cleaned, true)
                .map_err(|e| format!("Failed to watch '{}': {e}", cleaned.display()))?;
            self.watched_roots.insert(cleaned);
        }
        Ok(())
    }

    fn watch_keybindings_file(&mut self, kb_path: &Path, wake_callback: &WakeCallbackSlot) {
        let cleaned = strip_windows_verbatim_prefix(kb_path.to_path_buf());
        if self
            .watched_keybindings_path
            .as_ref()
            .is_some_and(|existing| rustcode_platform::paths_equivalent(existing, &cleaned))
        {
            return;
        }
        let Some(parent) = cleaned.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return;
        };
        if !parent.is_dir() && std::fs::create_dir_all(parent).is_err() {
            return;
        }
        if let Some(mut old) = self.keybindings_watcher.take() {
            old.dispose();
        }
        self._keybindings_sub = None;
        if let Ok(mut w) = FileSystemWatcher::new() {
            let target = cleaned.clone();
            let dirty = Arc::clone(&self.keybindings_dirty);
            let wake = Arc::clone(wake_callback);
            let sub = w.on_any_event.event().attach(move |ev| {
                if rustcode_platform::paths_equivalent(&ev.path, &target) {
                    dirty.store(true, Ordering::Release);
                    if let Some(cb) = wake.lock().as_ref().cloned() {
                        cb();
                    }
                }
            });
            if w.watch(parent, false).is_ok() {
                self.keybindings_watcher = Some(w);
                self._keybindings_sub = Some(sub);
                self.watched_keybindings_path = Some(cleaned);
            } else {
                w.dispose();
            }
        }
    }

    fn dispose(&mut self) {
        if let Some(mut watcher) = self.watcher.take() {
            watcher.dispose();
        }
        self._fs_sub = None;
        if let Some(mut kb_watcher) = self.keybindings_watcher.take() {
            kb_watcher.dispose();
        }
        self._keybindings_sub = None;
    }
}

type MigrationInstallOutcome = (Vec<String>, Vec<(String, String)>);

/// Live Tokio runtime loop driving `FileSystemWatcher`, `AutoSaveService`,
/// per-window `ExtHostSupervisor` / `NodeExtHostProcess` auto-activation & watchdog recovery,
/// and `WorkbenchWindow::poll_runtime_events()`.
pub struct RuntimeLoop {
    runtime: RuntimeHandle,
    config: RuntimeLoopConfig,
    window_states: HashMap<usize, PerWindowRuntimeState>,
    ext_loader: Arc<RwLock<ExtensionLoader>>,
    /// Per-window routing table mapping each live `WindowCommandSink` to its isolated
    /// `PerWindowRuntimeState::ext_host.pending_command_activations` queue.
    command_activation_routes: CommandActivationRoutes,
    /// Currently focused/active window sink for direct programmatic `CommandRegistry::execute`
    /// invocations outside an explicit window dispatch.
    active_command_window_sink: ActiveCommandWindowSink,
    remote_session: Option<crate::remote::RemoteSession>,
    remote_ext_host_child: Option<rustcode_remote::RemoteChild>,
    remote_was_connected: bool,
    pending_remote_connect: Option<PendingRemoteConnect>,
    /// Local listeners of the ports forwarded from the connected remote.
    port_forwards: Vec<rustcode_remote::PortForward>,
    /// Detection of ports that start listening on the remote.
    port_detection: PortDetection,
    /// Signed delta auto-updater (`update.*` commands and timed checks).
    pub updater: crate::updater::UpdateController,
    /// User data paths for the VS Code import and settings persistence (set by `bootstrap_app`).
    pub app_paths: Option<AppPaths>,
    /// Background Open VSX installs started by the VS Code import.
    migration_installs: Option<std::sync::mpsc::Receiver<MigrationInstallOutcome>>,
    /// Optional event-loop wake callback notified when OS file changes or async work completes.
    wake_callback: WakeCallbackSlot,
    last_update_settings: Option<(u64, crate::updater::UpdateMode, crate::updater::UpdateChannel, String)>,
    /// Shared slot backing the QuickInput-driven `SshAuthPrompter` for interactive `SSH_ASKPASS`.
    ssh_auth_slot: SshAuthPromptSlot,
    /// Whether the currently staged `ssh_auth_slot` entry has already been opened in QuickInput.
    ssh_auth_prompt_shown: bool,
    /// Dual ext-host placement split for the active remote session (`local_ui`, `remote_workspace`).
    remote_extension_partition: Option<(HashSet<String>, HashSet<String>)>,
    /// Keeps `--transient` isolated directories alive while the runtime loop is running.
    _transient_guard: Option<TransientSessionGuard>,
}

type PendingSshPromptEntry = (
    rustcode_remote::SshAuthPrompt,
    tokio::sync::oneshot::Sender<rustcode_remote::SshAuthResponse>,
);
type SshAuthPromptSlot = Arc<Mutex<Option<PendingSshPromptEntry>>>;

struct WindowSshAuthPrompter {
    slot: SshAuthPromptSlot,
    wake: WakeCallbackSlot,
}

impl rustcode_remote::SshAuthPrompter for WindowSshAuthPrompter {
    fn prompt(
        &self,
        request: rustcode_remote::SshAuthPrompt,
    ) -> rustcode_remote::mux::BoxFuture<rustcode_remote::SshAuthResponse> {
        let slot = Arc::clone(&self.slot);
        let wake = Arc::clone(&self.wake);
        Box::pin(async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            {
                let mut guard = slot.lock();
                if let Some((_, prev_tx)) = guard.replace((request, tx)) {
                    let _ = prev_tx.send(rustcode_remote::SshAuthResponse::Cancel);
                }
            }
            if let Some(cb) = wake.lock().as_ref().cloned() {
                cb();
            }
            rx.await
                .unwrap_or(rustcode_remote::SshAuthResponse::Cancel)
        })
    }
}

/// A remote connect running in the background.
struct PendingRemoteConnect {
    label: String,
    paths: Vec<String>,
    rx: std::sync::mpsc::Receiver<Result<rustcode_remote::RemoteConnection, String>>,
}

impl RuntimeLoop {
    pub fn new(config: RuntimeLoopConfig) -> Result<Self, String> {
        Self::new_with_shared_loader(config, Arc::new(RwLock::new(ExtensionLoader::new())))
    }

    pub fn new_with_shared_loader(
        config: RuntimeLoopConfig,
        ext_loader: Arc<RwLock<ExtensionLoader>>,
    ) -> Result<Self, String> {
        let runtime = RuntimeHandle::acquire()?;
        let wake_callback: WakeCallbackSlot = Arc::new(Mutex::new(None));

        Ok(Self {
            runtime,
            config,
            window_states: HashMap::new(),
            ext_loader,
            command_activation_routes: Arc::new(Mutex::new(Vec::new())),
            active_command_window_sink: Arc::new(Mutex::new(None)),
            remote_session: None,
            remote_ext_host_child: None,
            remote_was_connected: false,
            pending_remote_connect: None,
            port_forwards: Vec::new(),
            port_detection: PortDetection::default(),
            updater: crate::updater::UpdateController::new(),
            app_paths: None,
            migration_installs: None,
            wake_callback,
            last_update_settings: None,
            ssh_auth_slot: Arc::new(Mutex::new(None)),
            ssh_auth_prompt_shown: false,
            remote_extension_partition: None,
            _transient_guard: None,
        })
    }

    fn window_state_mut(&mut self, window: &WorkbenchWindow) -> &mut PerWindowRuntimeState {
        let key = window_runtime_key(window);
        let wake = &self.wake_callback;
        let cfg = &self.config;
        let cfg_svc = &window.config;
        self.window_states
            .entry(key)
            .or_insert_with(|| PerWindowRuntimeState::new(wake, cfg, Some(cfg_svc)))
    }

    fn window_state(&self, window: &WorkbenchWindow) -> Option<&PerWindowRuntimeState> {
        self.window_states.get(&window_runtime_key(window))
    }

    fn shutdown_ext_host_state_sync(&self, state: &mut PerWindowRuntimeState, reason: &str) {
        state.ext_host.shutting_down = true;
        state.ext_host.running_flag.store(false, Ordering::Release);
        state.ext_host.pid_cache.store(0, Ordering::Release);
        let sup = state.ext_host.supervisor.take();
        let manual = state.ext_host.manual_process.take();
        let bridge = state.ext_host.bridge.take();
        if sup.is_none() && manual.is_none() && bridge.is_none() {
            return;
        }
        let reason_owned = reason.to_string();
        let fut = async move {
            if let Some(ref b) = bridge {
                let _ = b.deactivate_all_extensions(&reason_owned).await;
            }
            if let Some(s) = sup {
                let _ = s.lock().await.shutdown(Duration::from_secs(2)).await;
            }
            if let Some(mut proc) = manual {
                let _ = proc.shutdown_graceful(Duration::from_secs(2)).await;
            }
        };
        let can_block = matches!(self.runtime, RuntimeHandle::Owned(_))
            || self.runtime.handle().runtime_flavor()
                == tokio::runtime::RuntimeFlavor::MultiThread;
        if can_block {
            let handle = self.runtime.handle().clone();
            tokio::task::block_in_place(|| handle.block_on(fut));
        } else {
            self.runtime.handle().spawn(fut);
        }
    }

    async fn shutdown_ext_host_state_async(state: &mut PerWindowRuntimeState, reason: &str) {
        state.ext_host.shutting_down = true;
        state.ext_host.running_flag.store(false, Ordering::Release);
        state.ext_host.pid_cache.store(0, Ordering::Release);
        let sup = state.ext_host.supervisor.take();
        let manual = state.ext_host.manual_process.take();
        let bridge = state.ext_host.bridge.take();
        if let Some(ref b) = bridge {
            let _ = b.deactivate_all_extensions(reason).await;
        }
        if let Some(s) = sup {
            let _ = s.lock().await.shutdown(Duration::from_secs(2)).await;
        }
        if let Some(mut proc) = manual {
            let _ = proc.shutdown_graceful(Duration::from_secs(2)).await;
        }
    }

    /// Record which window should receive direct programmatic `CommandRegistry::execute`
    /// command-stub activations when no window's `suppress_command` is active.
    pub fn set_active_window(&self, window: &WorkbenchWindow) {
        *self.active_command_window_sink.lock() = Some(Arc::downgrade(&window.command_sink));
    }

    /// Dispose and gracefully shut down isolated watcher/autosave/trust/extension-host state for
    /// a closed window without disturbing any other open window's extension host.
    pub fn cleanup_window(&mut self, window: &WorkbenchWindow) {
        let sink_ptr = Arc::as_ptr(&window.command_sink);
        self.command_activation_routes
            .lock()
            .retain(|(weak, _)| weak.strong_count() > 0 && !std::ptr::eq(weak.as_ptr(), sink_ptr));
        if let Some(mut state) = self.window_states.remove(&window_runtime_key(window)) {
            if state.ext_host.bridge.is_none() {
                state.ext_host.bridge = window.language_bridge.clone();
            }
            self.shutdown_ext_host_state_sync(&mut state, "windowClosed");
            state.dispose();
        }
    }

    /// Install a callback invoked from background threads (e.g. `FileSystemWatcher` or async tasks)
    /// to wake a sleeping desktop event loop without polling.
    pub fn set_wake_callback(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self.wake_callback.lock() = Some(cb);
    }

    /// Connect this window to a remote host (SSH, Dev Container, TCP, local server),
    /// mount its filesystem and open `paths` (remote paths; empty = server default folder).
    pub fn connect_remote(
        &mut self,
        window: &mut WorkbenchWindow,
        authority: &rustcode_remote::RemoteAuthority,
        paths: &[String],
    ) -> Result<(), String> {
        self.close_remote(window);
        crate::remote::set_remote_indicator(
            window,
            &rustcode_remote::RemoteConnectionState::Connecting {
                label: authority.label(),
            },
        );
        let settings = crate::remote::remote_settings(&window.config);
        let session =
            match crate::remote::RemoteSession::connect(self.runtime.handle(), authority, &settings) {
                Ok(session) => session,
                Err(err) => {
                    crate::remote::set_remote_indicator(
                        window,
                        &rustcode_remote::RemoteConnectionState::Disconnected {
                            label: authority.label(),
                            reason: err.clone(),
                        },
                    );
                    return Err(err);
                }
            };
        self.attach_remote_session(window, session, paths);
        Ok(())
    }

    /// Attach an already-connected [`crate::remote::RemoteSession`] to this window.
    pub fn attach_remote_session(
        &mut self,
        window: &mut WorkbenchWindow,
        session: crate::remote::RemoteSession,
        paths: &[String],
    ) {
        let remote_auth = session.connection.authority.to_authority_string();
        let default_remote_folder = session
            .connection
            .default_folder
            .clone()
            .unwrap_or_default();
        let remote_uris: Vec<String> = if paths.is_empty() {
            let trimmed = default_remote_folder.trim_start_matches('/');
            vec![if trimmed.is_empty() {
                format!("vscode-remote://{remote_auth}/")
            } else {
                format!("vscode-remote://{remote_auth}/{trimmed}")
            }]
        } else {
            paths
                .iter()
                .map(|p| {
                    let trimmed = p.trim_start_matches('/');
                    if trimmed.is_empty() {
                        format!("vscode-remote://{remote_auth}/")
                    } else {
                        format!("vscode-remote://{remote_auth}/{trimmed}")
                    }
                })
                .collect()
        };
        session.attach(window, paths);
        let manifests: Vec<rustcode_ext_host::manifest::ExtensionManifest> = self
            .ext_loader
            .read()
            .loaded_extensions()
            .iter()
            .map(|e| e.manifest.clone())
            .collect();
        let (local_ui, remote_ws) = session.partition_extensions(&manifests);
        session.sync_extension_badges(window, &manifests);
        self.remote_extension_partition = Some((
            local_ui
                .into_iter()
                .map(|id| id.to_ascii_lowercase())
                .collect(),
            remote_ws
                .into_iter()
                .map(|id| id.to_ascii_lowercase())
                .collect(),
        ));
        window.remote_label = Some(session.connection.label());
        window.set_remote_trust_uris(remote_uris);
        self.remote_was_connected = true;
        self.remote_session = Some(session);
        // `forwardPorts` of the dev container.
        self.port_forwards.clear();
        self.port_detection = PortDetection::default();
        let configured = self
            .remote_session
            .as_ref()
            .and_then(|s| s.connection.dev_container.as_ref())
            .map(|c| c.plan.forward_ports.clone())
            .unwrap_or_default();
        for port in configured {
            self.forward_port(window, port);
        }
        // Restart the extension host so it follows `remote.extensionHostLocation`.
        if !self.config.disable_extensions
            && self
                .window_state(window)
                .is_some_and(|s| s.ext_host.has_host())
        {
            let _ = self.restart_ext_host(window);
        }
    }

    /// Close the remote connection (if any) and return to a local window.
    pub fn close_remote(&mut self, window: &mut WorkbenchWindow) {
        if let Some(child) = self.remote_ext_host_child.take() {
            let _ = child.kill();
        }
        if let Some(session) = self.remote_session.take() {
            session.close(window);
        }
        window.remote_label = None;
        window.set_remote_trust_uris(Vec::new());
        window.view.ports_view.metadata.clear();
        window.view.remote_explorer.pending_ssh_prompt = None;
        window.view.remote_explorer.extension_badges.clear();
        if let Some((_, tx)) = self.ssh_auth_slot.lock().take() {
            let _ = tx.send(rustcode_remote::SshAuthResponse::Cancel);
        }
        self.ssh_auth_prompt_shown = false;
        self.remote_extension_partition = None;
        self.remote_was_connected = false;
        self.port_forwards.clear();
        self.port_detection = PortDetection::default();
        self.publish_ports(window);
    }

    /// `remote.autoForwardPorts`: forward ports that start listening on the remote.
    fn detect_remote_ports(&mut self, window: &mut WorkbenchWindow) {
        let Some(session) = &self.remote_session else {
            return;
        };
        let enabled = window
            .config
            .get::<bool>("remote.autoForwardPorts")
            .unwrap_or(true);
        if !enabled {
            return;
        }
        if let Some(pending) = &self.port_detection.pending {
            match pending.try_recv() {
                Ok(ports) => {
                    self.port_detection.pending = None;
                    self.apply_listening_ports(window, ports);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.port_detection.pending = None;
                }
            }
            return;
        }
        let recent = self
            .port_detection
            .last_poll
            .is_some_and(|at| at.elapsed() < PORT_POLL);
        if recent {
            return;
        }
        self.port_detection.last_poll = Some(Instant::now());
        let client = Arc::clone(&session.connection.client);
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = Arc::clone(&self.wake_callback);
        self.runtime.handle().spawn(async move {
            if let Ok(ports) = client.listening_ports().await {
                let _ = tx.send(ports);
                if let Some(cb) = wake.lock().as_ref().cloned() {
                    cb();
                }
            }
        });
        self.port_detection.pending = Some(rx);
    }

    fn apply_listening_ports(&mut self, window: &mut WorkbenchWindow, mut ports: Vec<u16>) {
        use rustcode_remote::{DetectedPort, OnAutoForward, PortFilterConfig};
        // When the remote is this machine, the listeners of other forwards show up too.
        ports.retain(|port| {
            !self
                .port_forwards
                .iter()
                .any(|f| f.local_port == *port && f.remote_port != *port)
        });
        let detected: Vec<DetectedPort> = ports
            .into_iter()
            .map(|port| DetectedPort {
                port,
                pid: None,
                process_name: None,
            })
            .collect();
        let mut settings = crate::remote::remote_settings(&window.config);
        if let Some(dc) = self
            .remote_session
            .as_ref()
            .and_then(|s| s.connection.dev_container.as_ref())
        {
            for (k, v) in &dc.plan.ports_attributes {
                settings.ports_attributes.insert(k.clone(), v.clone());
            }
            if dc.plan.other_ports_attributes.is_some() {
                settings.other_ports_attributes = dc.plan.other_ports_attributes.clone();
            }
        }
        let filter = PortFilterConfig::default();
        let (decisions, gone) = self.port_detection.watcher.update_with_policy(
            &detected,
            &settings.ports_attributes,
            settings.other_ports_attributes.as_ref(),
            &filter,
        );
        for port in gone {
            if self.port_detection.forwarded.remove(&port) {
                self.port_forwards.retain(|f| f.remote_port != port);
                window.view.ports_view.metadata.remove(&port);
                self.publish_ports(window);
            }
        }
        for decision in decisions {
            if !decision.should_forward || decision.action == OnAutoForward::Ignore {
                continue;
            }
            let port = decision.port;
            if self.port_detection.forwarded.len() >= MAX_AUTO_FORWARDS
                || self.port_forwards.iter().any(|f| f.remote_port == port)
            {
                continue;
            }
            self.forward_port_with_options(
                window,
                port,
                decision.attributes.require_local_port,
                true,
                None,
            );
            let local = self
                .port_forwards
                .iter()
                .find(|f| f.remote_port == port)
                .map(|f| f.local_port);
            if let Some(local) = local {
                self.port_detection.forwarded.insert(port);
                let url = format!("http://localhost:{local}");
                match decision.action {
                    OnAutoForward::Notify => {
                        let label = decision
                            .attributes
                            .label
                            .as_deref()
                            .map(|l| format!(" ({l})"))
                            .unwrap_or_default();
                        window.view.notifications.push_builtin_info(
                            "builtin:autoForwardedPort",
                            &format!(
                                "Port {port}{label} on the remote is available at localhost:{local}."
                            ),
                            &[],
                        );
                    }
                    OnAutoForward::OpenBrowser | OnAutoForward::OpenBrowserOnce => {
                        if let Some(bridge) = &window.language_bridge {
                            bridge.env_manager.open_external(&url);
                        }
                    }
                    OnAutoForward::OpenPreview => {
                        window.open_simple_browser(Some(&url));
                    }
                    OnAutoForward::Silent | OnAutoForward::Ignore => {}
                }
            }
        }
    }

    fn forward_port(&mut self, window: &mut WorkbenchWindow, port: u16) {
        self.forward_port_with_options(window, port, false, false, None);
    }

    fn forward_port_with_options(
        &mut self,
        window: &mut WorkbenchWindow,
        port: u16,
        require_local_port: bool,
        auto_forwarded: bool,
        process_name: Option<&str>,
    ) {
        if self.port_forwards.iter().any(|f| f.remote_port == port) {
            return;
        }
        let Some(session) = &self.remote_session else {
            return;
        };
        let mux = session.connection.client.mux().clone();
        let result = rustcode_remote::workspace::block_on_handle(
            self.runtime.handle(),
            Duration::from_secs(5),
            rustcode_remote::forward_port_with_options(mux, port, require_local_port),
        );
        match result {
            Ok(forward) => {
                self.port_forwards.push(forward);
                if let Some(session) = &self.remote_session {
                    session.publish_port_metadata(window, port, auto_forwarded, process_name);
                }
                self.publish_ports(window);
            }
            Err(err) => {
                push_warning_notification(window, format!("Could not forward port {port}: {err}"));
            }
        }
    }

    /// Show the forwarded ports in the Ports panel.
    fn publish_ports(&self, window: &mut WorkbenchWindow) {
        window.view.ports_view.ports = self
            .port_forwards
            .iter()
            .map(|f| rustcode_workbench::remote::ForwardedPort {
                remote_port: f.remote_port,
                local_port: f.local_port,
            })
            .collect();
    }

    /// Start connecting to `authority` in the background; the window is attached on a
    /// later [`RuntimeLoop::tick`] once the tunnel is up (the UI stays responsive).
    pub fn begin_remote_connect(
        &mut self,
        window: &mut WorkbenchWindow,
        authority: rustcode_remote::RemoteAuthority,
        paths: Vec<String>,
    ) {
        let settings = crate::remote::remote_settings(&window.config);
        self.begin_remote_connect_with_settings(window, authority, paths, settings);
    }

    fn begin_remote_connect_with_settings(
        &mut self,
        window: &mut WorkbenchWindow,
        authority: rustcode_remote::RemoteAuthority,
        paths: Vec<String>,
        settings: rustcode_remote::RemoteSettings,
    ) {
        let label = authority.label();
        crate::remote::set_remote_indicator(
            window,
            &rustcode_remote::RemoteConnectionState::Connecting {
                label: label.clone(),
            },
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let target = authority.clone();
        let wake = Arc::clone(&self.wake_callback);
        let has_askpass_binary = settings.local_server_binary.is_some()
            || rustcode_remote::locate_server_binary().is_some();
        let prompter: Option<Arc<dyn rustcode_remote::SshAuthPrompter>> =
            has_askpass_binary.then(|| {
                Arc::new(WindowSshAuthPrompter {
                    slot: Arc::clone(&self.ssh_auth_slot),
                    wake: Arc::clone(&self.wake_callback),
                }) as Arc<dyn rustcode_remote::SshAuthPrompter>
            });
        self.runtime.handle().spawn(async move {
            let result = rustcode_remote::connect_with_prompter(&target, &settings, prompter)
                .await
                .map_err(|e| format!("Could not connect to {}: {e}", target.label()));
            let _ = tx.send(result);
            if let Some(cb) = wake.lock().as_ref().cloned() {
                cb();
            }
        });
        self.pending_remote_connect = Some(PendingRemoteConnect { label, paths, rx });
    }

    fn sync_interactive_ssh_auth_prompts(&mut self, window: &mut WorkbenchWindow) {
        // 1. Deliver any user answer from QuickInput back to the waiting SSH_ASKPASS broker.
        for answer in window.take_ssh_auth_responses() {
            self.ssh_auth_prompt_shown = false;
            if let Some((prompt, tx)) = self.ssh_auth_slot.lock().take() {
                let response = match (prompt.kind, answer) {
                    (rustcode_remote::SshAuthPromptKind::HostKeyVerification(_), Some(choice)) => {
                        match choice.trim().to_ascii_lowercase().as_str() {
                            "yes" | "y" | "accept" => rustcode_remote::SshAuthResponse::HostKey(
                                rustcode_remote::HostKeyDecision::Accept,
                            ),
                            "no" | "n" | "reject" => rustcode_remote::SshAuthResponse::HostKey(
                                rustcode_remote::HostKeyDecision::Reject,
                            ),
                            _ => rustcode_remote::SshAuthResponse::HostKey(
                                rustcode_remote::HostKeyDecision::Cancel,
                            ),
                        }
                    }
                    (_, Some(secret)) => rustcode_remote::SshAuthResponse::Secret(secret),
                    (_, None) => rustcode_remote::SshAuthResponse::Cancel,
                };
                let _ = tx.send(response);
            }
        }
        // 2. Surface any newly arrived SSH_ASKPASS challenge into Remote Explorer + QuickInput.
        let staged_view = {
            let guard = self.ssh_auth_slot.lock();
            guard
                .as_ref()
                .map(|(prompt, _)| rustcode_workbench::remote::ssh_auth_prompt_view(prompt))
        };
        if let Some(view) = staged_view {
            window.view.remote_explorer.pending_ssh_prompt = Some(view);
            if !self.ssh_auth_prompt_shown {
                self.ssh_auth_prompt_shown = true;
                window.handle_builtin_command_effects("remote-ssh.respondAuthPrompt");
            }
        } else {
            self.ssh_auth_prompt_shown = false;
        }
    }

    /// Whether a background remote connect is in flight.
    pub fn is_remote_connecting(&self) -> bool {
        self.pending_remote_connect.is_some()
    }

    fn process_remote_requests(&mut self, window: &mut WorkbenchWindow) {
        use rustcode_workbench::remote::RemoteRequest;
        self.sync_interactive_ssh_auth_prompts(window);
        for request in window.take_remote_requests() {
            match request {
                RemoteRequest::Close => {
                    self.pending_remote_connect = None;
                    self.close_remote(window);
                }
                RemoteRequest::ForwardPort { port } => self.forward_port(window, port),
                RemoteRequest::StopForwarding { port } => {
                    self.port_forwards.retain(|f| f.remote_port != port);
                    window.view.ports_view.metadata.remove(&port);
                    self.publish_ports(window);
                }
                RemoteRequest::ConnectWsl { distro: Some(distro) } => {
                    self.begin_remote_connect(
                        window,
                        rustcode_remote::RemoteAuthority::Wsl { distro },
                        Vec::new(),
                    );
                }
                RemoteRequest::ConnectWsl { distro: None } => {
                    let label = "WSL (default)".to_string();
                    crate::remote::set_remote_indicator(
                        window,
                        &rustcode_remote::RemoteConnectionState::Connecting {
                            label: label.clone(),
                        },
                    );
                    let settings = crate::remote::remote_settings(&window.config);
                    let (tx, rx) = std::sync::mpsc::channel();
                    let wake = Arc::clone(&self.wake_callback);
                    self.runtime.handle().spawn(async move {
                        let runner = rustcode_remote::wsl::SystemWslRunner;
                        let result = match rustcode_remote::wsl::resolve_default_distro_with(
                            &runner,
                            rustcode_remote::wsl::DEFAULT_WSL_BINARY,
                        )
                        .await
                        {
                            Ok(distro) => {
                                let authority = rustcode_remote::RemoteAuthority::Wsl { distro };
                                rustcode_remote::connect_with_prompter(&authority, &settings, None)
                                    .await
                                    .map_err(|e| {
                                        format!("Could not connect to {}: {e}", authority.label())
                                    })
                            }
                            Err(err) => Err(format!("Could not resolve default WSL distro: {err}")),
                        };
                        let _ = tx.send(result);
                        if let Some(cb) = wake.lock().as_ref().cloned() {
                            cb();
                        }
                    });
                    self.pending_remote_connect = Some(PendingRemoteConnect {
                        label,
                        paths: Vec::new(),
                        rx,
                    });
                }
                RemoteRequest::ReopenInContainer { folder } => self.begin_remote_connect(
                    window,
                    rustcode_remote::RemoteAuthority::DevContainer {
                        local_folder: folder,
                        config_file: None,
                    },
                    Vec::new(),
                ),
                RemoteRequest::RebuildContainer { folder, no_cache } => {
                    let label = format!(
                        "Rebuilding Dev Container{}",
                        if no_cache { " (no cache)" } else { "" }
                    );
                    crate::remote::set_remote_indicator(
                        window,
                        &rustcode_remote::RemoteConnectionState::Connecting {
                            label: label.clone(),
                        },
                    );
                    let settings = crate::remote::remote_settings(&window.config);
                    let (tx, rx) = std::sync::mpsc::channel();
                    let wake = Arc::clone(&self.wake_callback);
                    let opts = rustcode_remote::RebuildOptions {
                        no_cache,
                        remove_volumes: false,
                    };
                    self.runtime.handle().spawn(async move {
                        let result =
                            rustcode_remote::rebuild_dev_container(&folder, None, opts, &settings)
                                .await
                                .map_err(|e| format!("Could not rebuild dev container: {e}"));
                        let _ = tx.send(result);
                        if let Some(cb) = wake.lock().as_ref().cloned() {
                            cb();
                        }
                    });
                    self.pending_remote_connect = Some(PendingRemoteConnect {
                        label,
                        paths: Vec::new(),
                        rx,
                    });
                }
                RemoteRequest::OpenComposeContainer {
                    folder,
                    config_file,
                    service,
                } => {
                    window.view.notifications.push_builtin_info(
                        "builtin:remoteCompose",
                        &format!("Opening Dev Container Compose service '{service}'..."),
                        &[],
                    );
                    self.begin_remote_connect(
                        window,
                        rustcode_remote::RemoteAuthority::DevContainer {
                            local_folder: folder,
                            config_file: Some(config_file),
                        },
                        Vec::new(),
                    );
                }
                RemoteRequest::ConnectTlsTunnel {
                    host,
                    port,
                    pinned_sha256,
                } => {
                    let mut settings = crate::remote::remote_settings(&window.config);
                    if let Some(pin) = pinned_sha256 {
                        let mut tls = settings.tls.unwrap_or_default();
                        tls.pinned_sha256 = Some(pin);
                        settings.tls = Some(tls);
                    }
                    self.begin_remote_connect_with_settings(
                        window,
                        rustcode_remote::RemoteAuthority::Tls { host, port },
                        Vec::new(),
                        settings,
                    );
                }
                RemoteRequest::InstallRemoteExtension { vsix_path, force } => {
                    let Some(session) = &self.remote_session else {
                        push_warning_notification(
                            window,
                            "Connect to a remote before installing remote extensions.".to_string(),
                        );
                        continue;
                    };
                    match session.install_remote_extension(&vsix_path, force, None) {
                        Ok(info) => {
                            window.view.notifications.push_builtin_info(
                                "builtin:remoteExtInstall",
                                &format!(
                                    "Installed remote extension '{}' v{}.",
                                    info.id, info.version
                                ),
                                &[],
                            );
                            let manifests: Vec<_> = self
                                .ext_loader
                                .read()
                                .loaded_extensions()
                                .iter()
                                .map(|e| e.manifest.clone())
                                .collect();
                            session.sync_extension_badges(window, &manifests);
                        }
                        Err(err) => push_warning_notification(window, err),
                    }
                }
                RemoteRequest::UninstallRemoteExtension { extension_id } => {
                    let Some(session) = &self.remote_session else {
                        push_warning_notification(
                            window,
                            "Connect to a remote before uninstalling remote extensions."
                                .to_string(),
                        );
                        continue;
                    };
                    match session.uninstall_remote_extension(&extension_id) {
                        Ok(removed) => {
                            window.view.notifications.push_builtin_info(
                                "builtin:remoteExtUninstall",
                                &format!(
                                    "Uninstalled {} remote extension entry(s) for '{}'.",
                                    removed.len(),
                                    extension_id
                                ),
                                &[],
                            );
                        }
                        Err(err) => push_warning_notification(window, err),
                    }
                }
                other => match other
                    .authority()
                    .map(|a| rustcode_remote::RemoteAuthority::parse(&a))
                {
                    Some(Ok(authority)) => self.begin_remote_connect(window, authority, Vec::new()),
                    Some(Err(err)) => push_warning_notification(window, err.to_string()),
                    None => {}
                },
            }
        }

        let outcome = match &self.pending_remote_connect {
            Some(pending) => match pending.rx.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("remote connection task ended unexpectedly".to_string()))
                }
            },
            None => None,
        };
        let Some(outcome) = outcome else {
            return;
        };
        let Some(pending) = self.pending_remote_connect.take() else {
            return;
        };
        match outcome {
            Ok(connection) => {
                self.close_remote(window);
                let session = crate::remote::RemoteSession::from_connection(
                    self.runtime.handle().clone(),
                    connection,
                );
                self.attach_remote_session(window, session, &pending.paths);
            }
            Err(err) => {
                crate::remote::set_remote_indicator(
                    window,
                    &rustcode_remote::RemoteConnectionState::Disconnected {
                        label: pending.label,
                        reason: err.clone(),
                    },
                );
                push_warning_notification(window, err);
            }
        }
    }

    /// The active remote session, if this is a remote window.
    pub fn remote_session(&self) -> Option<&crate::remote::RemoteSession> {
        self.remote_session.as_ref()
    }

    fn process_remote(&mut self, window: &mut WorkbenchWindow) {
        let Some(session) = &self.remote_session else {
            return;
        };
        let connected = session.connection.client.is_connected();
        if connected != self.remote_was_connected {
            self.remote_was_connected = connected;
            session.refresh_indicator(window);
            if !connected {
                push_warning_notification(
                    window,
                    format!(
                        "Disconnected from {}. Remote files are unavailable until you reconnect.",
                        session.connection.label()
                    ),
                );
            }
        }
    }

    fn spawn_remote_ext_host(&mut self, window: &WorkbenchWindow) -> Option<bool> {
        let session = self.remote_session.as_ref()?;
        let location: String = window
            .config
            .get("remote.extensionHostLocation")
            .unwrap_or_else(|| "local".to_string());
        if location != "remote" {
            return None;
        }
        let bridge = Arc::clone(window.language_bridge.as_ref()?);
        let client = Arc::clone(&session.connection.client);
        let mut options = rustcode_remote::RemoteExtHostOptions {
            cwd: session.connection.default_folder.clone(),
            wire_format: self.config.ext_host_wire_format,
            ..Default::default()
        };
        // Surfaces as `vscode.env.remoteName` inside the remote extension host.
        options.env.insert(
            "RUSTCODE_REMOTE_NAME".to_string(),
            session.connection.authority.kind().to_string(),
        );
        let result = rustcode_remote::workspace::block_on_handle(
            self.runtime.handle(),
            Duration::from_secs(60),
            async move { client.spawn_node_ext_host(Arc::clone(&bridge), options).await.map(|r| (r, bridge)) },
        );
        match result {
            Ok(((proc, child), bridge)) => {
                let pid = proc.pid().unwrap_or(0);
                let state = self.window_state_mut(window);
                state.ext_host.manual_process = Some(proc);
                state.ext_host.bridge = Some(Arc::clone(&bridge));
                state.ext_host.running_flag.store(true, Ordering::Release);
                state.ext_host.pid_cache.store(pid, Ordering::Release);
                state.ext_host.last_healthy_at = Some(Instant::now());
                self.remote_ext_host_child = Some(child);
                bridge.push_initial_state();
                Some(true)
            }
            Err(err) => {
                eprintln!("Warning: could not start the remote extension host: {err}");
                self.window_state_mut(window)
                    .ext_host
                    .spawn_failed_permanently = true;
                Some(false)
            }
        }
    }

    pub fn watchdog_health(&self) -> WatchdogHealth {
        let now = Instant::now();
        for state in self.window_states.values() {
            let h = state.ext_host.watchdog.check_health(now);
            if !matches!(h, WatchdogHealth::Healthy { .. }) {
                return h;
            }
        }
        self.window_states
            .values()
            .next()
            .map(|s| s.ext_host.watchdog.check_health(now))
            .unwrap_or(WatchdogHealth::Healthy {
                last_latency_ms: None,
                restarts: 0,
            })
    }

    pub fn watchdog_health_for_window(&self, window: &WorkbenchWindow) -> WatchdogHealth {
        self.window_state(window)
            .map(|s| s.ext_host.watchdog.check_health(Instant::now()))
            .unwrap_or(WatchdogHealth::Healthy {
                last_latency_ms: None,
                restarts: 0,
            })
    }

    pub fn ext_host_recovery_history_for_window(
        &self,
        window: &WorkbenchWindow,
    ) -> Vec<WatchdogRecoveryOutcome> {
        self.window_state(window)
            .map(|s| s.ext_host.recovery_history.clone())
            .unwrap_or_default()
    }

    pub fn restart_ext_host(&mut self, window: &mut WorkbenchWindow) -> bool {
        let can_block = matches!(self.runtime, RuntimeHandle::Owned(_))
            || self.runtime.handle().runtime_flavor()
                == tokio::runtime::RuntimeFlavor::MultiThread;
        let handle = self.runtime.handle().clone();

        // If this window has an active ExtHostSupervisor, always run graceful reload +
        // supervisor force_restart_and_rehydrate_with_ids serialized under the supervisor lock
        // (blocking on Owned/MultiThread runtimes, or via a single serialized async task on
        // current-thread runtimes so teardown never races with the newly spawned host on the
        // shared RpcBridge).
        let existing_sup = self
            .window_state_mut(window)
            .ext_host
            .supervisor
            .clone();
        if let Some(sup) = existing_sup {
            if can_block {
                let outcome = tokio::task::block_in_place(|| {
                    handle.block_on(async move {
                        let mut guard = sup.lock().await;
                        // Snapshot active extensions BEFORE graceful reload deactivation clears
                        // every extension's `is_active` flag.
                        let previously_active = guard.bridge().active_extension_ids();
                        let _ = guard.bridge().deactivate_all_extensions("reload").await;
                        guard.watchdog_mut().reset_restart_budget(Instant::now());
                        guard
                            .force_restart_and_rehydrate_with_ids(&previously_active)
                            .await
                    })
                });
                let state = self.window_state_mut(window);
                state.ext_host.activating_extension_ids.lock().clear();
                state.ext_host.spawn_failed_permanently = false;
                state.ext_host.next_restart_at = None;
                state.ext_host.watchdog.reset_restart_budget(Instant::now());
                state.ext_host.watchdog_warning_shown = false;
                state.ext_host.recovery_history.push(outcome.clone());
                match outcome {
                    WatchdogRecoveryOutcome::Restarted {
                        new_pid,
                        ref rehydrated_extensions,
                        ..
                    } => {
                        state.ext_host.restart_count += 1;
                        state.ext_host.running_flag.store(true, Ordering::Release);
                        state
                            .ext_host
                            .pid_cache
                            .store(new_pid.unwrap_or(0), Ordering::Release);
                        state.ext_host.last_healthy_at = Some(Instant::now());
                        for ext_id in rehydrated_extensions {
                            state
                                .ext_host
                                .activated_extension_ids
                                .insert(ext_id.clone());
                        }
                        return true;
                    }
                    _ => {
                        state.ext_host.running_flag.store(false, Ordering::Release);
                        return false;
                    }
                }
            }

            // Current-thread runtime path: snapshot active extensions and mark them inactive
            // synchronously before returning so callers polling `is_activated` wait for real
            // re-hydration, then run deactivate + restart + rehydrate in one serialized task.
            let mut previously_active: Vec<String> = window
                .language_bridge
                .as_ref()
                .map(|b| b.active_extension_ids())
                .unwrap_or_default();
            let (outcome_slot, in_flight, running_flag, pid_cache) = {
                let state = self.window_state_mut(window);
                for ext_id in &state.ext_host.activated_extension_ids {
                    if !previously_active
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(ext_id))
                    {
                        previously_active.push(ext_id.clone());
                    }
                }
                state.ext_host.activating_extension_ids.lock().clear();
                state.ext_host.spawn_failed_permanently = false;
                state.ext_host.shutting_down = false;
                state.ext_host.next_restart_at = None;
                state.ext_host.watchdog.reset_restart_budget(Instant::now());
                state.ext_host.watchdog_warning_shown = false;
                state.ext_host.restart_count += 1;
                state.ext_host.manual_restart_pending_outcome = true;
                *state.ext_host.pending_recovery_outcome.lock() = None;
                state.ext_host.recovery_in_flight.store(true, Ordering::Release);
                state.ext_host.last_supervisor_poll = Some(Instant::now());
                (
                    Arc::clone(&state.ext_host.pending_recovery_outcome),
                    Arc::clone(&state.ext_host.recovery_in_flight),
                    Arc::clone(&state.ext_host.running_flag),
                    Arc::clone(&state.ext_host.pid_cache),
                )
            };
            if let Some(ref b) = window.language_bridge {
                b.mark_all_extensions_inactive();
            }
            let wake = Arc::clone(&self.wake_callback);
            handle.spawn(async move {
                let outcome = {
                    let mut guard = sup.lock().await;
                    let mut ids = guard.bridge().active_extension_ids();
                    for ext_id in previously_active {
                        if !ids.iter().any(|existing| existing.eq_ignore_ascii_case(&ext_id)) {
                            ids.push(ext_id);
                        }
                    }
                    let _ = guard.bridge().deactivate_all_extensions("reload").await;
                    guard.watchdog_mut().reset_restart_budget(Instant::now());
                    let res = guard.force_restart_and_rehydrate_with_ids(&ids).await;
                    let alive = guard.process().is_some_and(NodeExtHostProcess::is_running);
                    let pid = guard
                        .process()
                        .and_then(NodeExtHostProcess::pid)
                        .unwrap_or(0);
                    running_flag.store(alive, Ordering::Release);
                    pid_cache.store(pid, Ordering::Release);
                    res
                };
                *outcome_slot.lock() = Some(outcome);
                in_flight.store(false, Ordering::Release);
                if let Some(cb) = wake.lock().as_ref().cloned() {
                    cb();
                }
            });
            return true;
        }

        // Fallback path when no supervisor is running yet (manual/remote process or cold start):
        if let Some(state) = self.window_states.get_mut(&window_runtime_key(window)) {
            if state.ext_host.bridge.is_none() {
                state.ext_host.bridge = window.language_bridge.clone();
            }
            if let Some(ref b) = window.language_bridge {
                for ext_id in b.active_extension_ids() {
                    state.ext_host.activated_extension_ids.insert(ext_id);
                }
            }
            // Temporarily extract to avoid borrowing `self` while calling shutdown helper
            let manual = state.ext_host.manual_process.take();
            if can_block {
                let bridge = window.language_bridge.clone();
                let fut = async move {
                    if let Some(ref b) = bridge {
                        let _ = b.deactivate_all_extensions("reload").await;
                    }
                    if let Some(mut proc) = manual {
                        let _ = proc.shutdown_graceful(Duration::from_secs(2)).await;
                    }
                };
                tokio::task::block_in_place(|| handle.block_on(fut));
            } else {
                // Drop the old manual process synchronously BEFORE spawning the replacement so
                // an async teardown task cannot clobber the shared `RpcBridge` transport flags.
                drop(manual);
            }
        }
        if let Some(bridge) = &window.language_bridge {
            bridge.reset_for_host_restart();
        }
        {
            let state = self.window_state_mut(window);
            state.ext_host.activating_extension_ids.lock().clear();
            state.ext_host.spawn_failed_permanently = false;
            state.ext_host.shutting_down = false;
            state.ext_host.next_restart_at = None;
            state.ext_host.watchdog.reset_restart_budget(Instant::now());
            state.ext_host.watchdog_warning_shown = false;
        }
        if self.spawn_ext_host(window) {
            let to_reactivate: Vec<String> = {
                let state = self.window_state_mut(window);
                state.ext_host.restart_count += 1;
                state
                    .ext_host
                    .activated_extension_ids
                    .iter()
                    .cloned()
                    .collect()
            };
            for ext_id in to_reactivate {
                self.spawn_activate_extension(window, &ext_id, Some("onRestart"));
            }
            true
        } else {
            false
        }
    }

    pub fn tokio_handle(&self) -> &tokio::runtime::Handle {
        self.runtime.handle()
    }

    pub fn ext_loader(&self) -> &Arc<RwLock<ExtensionLoader>> {
        &self.ext_loader
    }

    pub fn is_ext_host_running(&self) -> bool {
        self.window_states
            .values()
            .any(|s| s.ext_host.is_running())
    }

    pub fn is_ext_host_running_for_window(&self, window: &WorkbenchWindow) -> bool {
        self.window_state(window)
            .is_some_and(|s| s.ext_host.is_running())
    }

    pub fn ext_host_pid_for_window(&self, window: &WorkbenchWindow) -> Option<u32> {
        self.window_state(window).and_then(|s| s.ext_host.pid())
    }

    pub fn ext_host_restart_count(&self) -> usize {
        self.window_states
            .values()
            .map(|s| s.ext_host.restart_count)
            .sum()
    }

    pub fn ext_host_restart_count_for_window(&self, window: &WorkbenchWindow) -> usize {
        self.window_state(window)
            .map_or(0, |s| s.ext_host.restart_count)
    }

    /// Manually attach a `NodeExtHostProcess` to the default slot (useful in tests or custom host wiring).
    pub fn attach_ext_host_process(&mut self, process: NodeExtHostProcess) {
        let key = if self.window_states.len() == 1 {
            *self.window_states.keys().next().unwrap()
        } else {
            DEFAULT_WINDOW_STATE_KEY
        };
        let wake = &self.wake_callback;
        let cfg = &self.config;
        let state = self
            .window_states
            .entry(key)
            .or_insert_with(|| PerWindowRuntimeState::new(wake, cfg, None));
        let pid = process.pid().unwrap_or(0);
        let running = process.is_running();
        state.ext_host.manual_process = Some(process);
        state.ext_host.running_flag.store(running, Ordering::Release);
        state.ext_host.pid_cache.store(pid, Ordering::Release);
        state.ext_host.last_healthy_at = Some(Instant::now());
        state.ext_host.shutting_down = false;
    }

    /// Manually attach a `NodeExtHostProcess` to `window`'s isolated extension host state.
    pub fn attach_ext_host_process_for_window(
        &mut self,
        window: &WorkbenchWindow,
        process: NodeExtHostProcess,
    ) {
        let pid = process.pid().unwrap_or(0);
        let running = process.is_running();
        let state = self.window_state_mut(window);
        state.ext_host.manual_process = Some(process);
        state.ext_host.bridge = window.language_bridge.clone();
        state.ext_host.running_flag.store(running, Ordering::Release);
        state.ext_host.pid_cache.store(pid, Ordering::Release);
        state.ext_host.last_healthy_at = Some(Instant::now());
        state.ext_host.shutting_down = false;
    }

    /// Watch a directory recursively via `FileSystemWatcher` (fallback default watcher).
    pub fn watch_directory(&mut self, dir: &Path) -> Result<(), String> {
        let wake = &self.wake_callback;
        let cfg = &self.config;
        let state = self
            .window_states
            .entry(DEFAULT_WINDOW_STATE_KEY)
            .or_insert_with(|| PerWindowRuntimeState::new(wake, cfg, None));
        state.watch_directory(dir)
    }

    /// Watch a directory recursively on `window`'s isolated `FileSystemWatcher`.
    pub fn watch_directory_for_window(
        &mut self,
        window: &WorkbenchWindow,
        dir: &Path,
    ) -> Result<(), String> {
        self.window_state_mut(window).watch_directory(dir)
    }

    /// Register non-blocking stub handlers for extension-contributed commands that trigger
    /// `onCommand:<cmd>` activation when executed before the extension activates.
    pub fn register_contributed_command_stubs(&mut self, window: &mut WorkbenchWindow) {
        if self.config.disable_extensions {
            return;
        }
        let mut contributed_cmds = Vec::new();
        {
            let loader = self.ext_loader.read();
            for ext in loader.loaded_extensions() {
                if let Some(contribs) = &ext.manifest.contributes {
                    if let Some(cmds) = &contribs.commands {
                        for c in cmds {
                            contributed_cmds.push(c.command.clone());
                        }
                    }
                }
                for ev in &ext.manifest.activation_events {
                    if let Some(cmd) = ev.strip_prefix("onCommand:") {
                        if !cmd.is_empty() {
                            contributed_cmds.push(cmd.to_string());
                        }
                    }
                }
            }
        }

        // Register this window's isolated per-window command activation queue in the routing table
        // so commands invoked from this window NEVER leak into another window's extension host.
        let win_queue = Arc::clone(&self.window_state_mut(window).ext_host.pending_command_activations);
        let win_sink_weak = Arc::downgrade(&window.command_sink);
        let win_sink_ptr = Arc::as_ptr(&window.command_sink);
        {
            let mut routes = self.command_activation_routes.lock();
            routes.retain(|(w, _)| w.strong_count() > 0);
            if !routes
                .iter()
                .any(|(w, _)| std::ptr::eq(w.as_ptr(), win_sink_ptr))
            {
                routes.push((win_sink_weak.clone(), Arc::clone(&win_queue)));
            }
        }
        {
            let mut active = self.active_command_window_sink.lock();
            if active.as_ref().and_then(Weak::upgrade).is_none() {
                *active = Some(win_sink_weak);
            }
        }

        for cmd_id in contributed_cmds {
            if window.commands.has_command(&cmd_id) {
                continue;
            }
            let routes = Arc::clone(&self.command_activation_routes);
            let active_sink = Arc::clone(&self.active_command_window_sink);
            let fallback_queue = Arc::clone(&win_queue);
            let wake = Arc::clone(&self.wake_callback);
            let cmd_clone = cmd_id.clone();
            let disp = window.commands.register(&cmd_id, move |args| {
                let target_queue = {
                    let mut guard = routes.lock();
                    guard.retain(|(w, _)| w.strong_count() > 0);
                    // 1. Exact invoking window (its `suppress_command` matches this command).
                    let invoking = guard.iter().find_map(|(w, q)| {
                        let sink = w.upgrade()?;
                        if sink
                            .suppress_command
                            .lock()
                            .as_deref()
                            .is_some_and(|s| s == cmd_clone)
                        {
                            Some(Arc::clone(q))
                        } else {
                            None
                        }
                    });
                    // 2. Active focused window for direct programmatic `commands.execute`.
                    invoking
                        .or_else(|| {
                            let active = active_sink.lock().as_ref().and_then(Weak::upgrade)?;
                            let active_ptr = Arc::as_ptr(&active);
                            guard.iter().find_map(|(w, q)| {
                                std::ptr::eq(w.as_ptr(), active_ptr).then(|| Arc::clone(q))
                            })
                        })
                        // 3. Most recently registered live window, falling back to registering window.
                        .or_else(|| guard.last().map(|(_, q)| Arc::clone(q)))
                        .unwrap_or_else(|| Arc::clone(&fallback_queue))
                };
                target_queue.lock().push((cmd_clone.clone(), args));
                if let Some(cb) = wake.lock().as_ref().cloned() {
                    cb();
                }
                Ok(serde_json::json!({ "activating": cmd_clone }))
            });
            window
                .extension_disposables
                .entry("__rustcode_activation_stubs__".to_string())
                .or_default()
                .add_boxed(disp);
        }
    }

    /// Queue or trigger an `onCommand:<cmd_id>` activation event.
    pub fn notify_command_invoked(&mut self, window: &mut WorkbenchWindow, cmd_id: &str) {
        if self.config.disable_extensions {
            return;
        }
        let event = format!("onCommand:{cmd_id}");
        self.trigger_activation_event(window, &event);
    }

    /// Notify `window`'s isolated `AutoSaveService` that the window lost OS focus (`onWindowChange`).
    fn sync_tab_dirty_flags_after_auto_save(window: &mut WorkbenchWindow) {
        for group in &mut window.view.editor_area.model.groups {
            for tab in &mut group.tabs {
                if let Some(ed) = window.view.editor_area.editors.get(&tab.uri) {
                    tab.is_dirty = ed.is_dirty();
                } else if let Some(ed) = window
                    .view
                    .editor_area
                    .split_editors
                    .get(&(group.id, tab.uri.clone()))
                {
                    tab.is_dirty = ed.is_dirty();
                }
            }
        }
    }

    pub fn on_window_blur(&mut self, window: &mut WorkbenchWindow) {
        let rt_handle = self.runtime.handle().clone();
        let _rt_guard = rt_handle.enter();
        self.sync_auto_save_config(window);
        self.unregister_closed_documents(window);
        self.register_open_documents(window);
        let results = self
            .window_state_mut(window)
            .auto_save
            .on_window_blur(&window.file_system);
        self.handle_auto_save_results(window, results);
        if window.on_window_blur_auto_save() > 0 {
            Self::sync_tab_dirty_flags_after_auto_save(window);
        }
    }

    /// Build `JsDebugSearchOptions` populated with this runtime's extension directories,
    /// configured Node binary, and active workspace root.
    pub fn js_debug_search_options(
        &self,
        window: &WorkbenchWindow,
    ) -> rustcode_protocols::dap::js_debug::JsDebugSearchOptions {
        let mut extension_dirs = Vec::new();
        if let Some(paths) = &self.app_paths {
            extension_dirs.push(paths.extensions_dir.clone());
        }
        let workspace_root = window
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.clone());
        if let Some(root) = &workspace_root {
            extension_dirs.push(AppPaths::workspace_paths(root).extensions_dir);
        }
        rustcode_protocols::dap::js_debug::JsDebugSearchOptions {
            explicit_server_path: None,
            workspace_root,
            extension_dirs,
            bundled_dirs: Vec::new(),
            node_binary: self.config.node_binary.clone(),
            prefer_builtin_bridge: false,
        }
    }

    /// Inspect whether `path` is currently filtered out by `files.watcherExclude` on `window`'s watcher.
    pub fn is_path_watcher_excluded(&self, window: &WorkbenchWindow, path: &Path) -> bool {
        self.window_state(window)
            .and_then(|s| s.watcher.as_ref())
            .is_some_and(|w| w.is_excluded(path))
    }

    /// Return the number of open documents currently tracked for auto-save on `window`.
    pub fn tracked_auto_save_document_count(&self, window: &WorkbenchWindow) -> usize {
        self.window_state(window)
            .map_or(0, |s| s.tracked_doc_versions.len())
    }

    fn sync_config_hot_reload_and_watcher_excludes(&mut self, window: &mut WorkbenchWindow) -> bool {
        let mut changed = false;

        // 1. Re-apply `files.watcherExclude` whenever ConfigurationService revision changes.
        let cfg_rev = window.config.revision();
        {
            let state = self.window_state_mut(window);
            if state.last_watcher_exclude_config_rev != cfg_rev {
                if let Some(watcher) = &state.watcher {
                    watcher.set_exclude_from_config(&window.config);
                }
                state.last_watcher_exclude_config_rev = cfg_rev;
                changed = true;
            }
        }

        // 2. Enable ConfigurationFileWatcher hot-reload for user settings, workspace/folder
        //    `.vscode/settings.json`, active `.code-workspace`, enterprise policy JSON, and
        //    user `keybindings.json`.
        let enable_now = !self.window_state_mut(window).config_hot_reload_enabled;
        if enable_now {
            window.enable_config_hot_reload();
            self.window_state_mut(window).config_hot_reload_enabled = true;
        }

        if let Some(kb_path) = self
            .app_paths
            .as_ref()
            .map(|p| p.keybindings_file.clone())
        {
            let wake = Arc::clone(&self.wake_callback);
            self.window_state_mut(window)
                .watch_keybindings_file(&kb_path, &wake);
            if self
                .window_state_mut(window)
                .keybindings_dirty
                .swap(false, Ordering::AcqRel)
            {
                let _ = window.keybindings.load_user_keybindings_from_disk(&kb_path);
                window.sync_title_bar_menus();
                changed = true;
            }
        }

        let active_ws_file = window
            .view
            .workspace
            .workspace_file()
            .map(|p| strip_windows_verbatim_prefix(p.to_path_buf()));
        let needs_ws_watch = self.window_state_mut(window).watched_workspace_file != active_ws_file;
        if needs_ws_watch {
            if let Some(ws_file) = &active_ws_file {
                window.watch_config_file(ws_file, WatchedConfigTarget::CodeWorkspace);
            }
            self.window_state_mut(window).watched_workspace_file = active_ws_file.clone();
        }

        let ws_folders: Vec<PathBuf> = window
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| strip_windows_verbatim_prefix(f.path.clone()))
            .collect();
        let single_folder_workspace = ws_folders.len() == 1 && active_ws_file.is_none();
        for folder in ws_folders {
            let already_watched = self
                .window_state_mut(window)
                .watched_config_folders
                .get(&folder)
                .copied()
                == Some(single_folder_workspace);
            if !already_watched {
                let vscode_dir = folder.join(".vscode");
                let settings_file = vscode_dir.join("settings.json");
                if settings_file.is_file() || vscode_dir.is_dir() {
                    let target = if single_folder_workspace {
                        WatchedConfigTarget::Workspace
                    } else {
                        WatchedConfigTarget::WorkspaceFolder(folder.clone())
                    };
                    window.watch_config_file(&settings_file, target);
                    self.window_state_mut(window)
                        .watched_config_folders
                        .insert(folder, single_folder_workspace);
                }
            }
        }

        let policy_path = default_policy_json_path();
        if policy_path.is_file() {
            let need_policy_watch = self
                .window_state_mut(window)
                .watched_policy_file
                .as_ref()
                .is_none_or(|p| !rustcode_platform::paths_equivalent(p, &policy_path));
            if need_policy_watch {
                window.watch_config_file(&policy_path, WatchedConfigTarget::Policy);
                self.window_state_mut(window).watched_policy_file = Some(policy_path);
            }
        }

        changed
    }

    /// Flush any pending `SettingsUiView` edits/resets to `ConfigurationService`
    /// and persist `settings.json` to disk via comment-preserving JSONC editing.
    pub fn flush_pending_settings_writes(&self, window: &mut WorkbenchWindow) -> bool {
        let mut pending: Vec<(String, Value)> = Vec::new();
        for settings_view in window.view.editor_area.settings_views.values_mut() {
            if !settings_view.state.pending_writes.is_empty() {
                for (key, value) in settings_view.state.pending_writes.drain() {
                    settings_view
                        .state
                        .pending_disk_writes
                        .entry(key.clone())
                        .or_insert_with(|| Some(value.clone()));
                    pending.push((key, value));
                }
            }
        }
        let mut any_updated = false;
        for (key, value) in &pending {
            if window
                .config
                .update(
                    key,
                    value.clone(),
                    rustcode_platform::configuration::ConfigurationTarget::User,
                )
                .is_ok()
            {
                any_updated = true;
            }
        }
        if any_updated {
            window.sync_configuration();
        }
        let flushed_to_disk = window.flush_pending_settings_writes().unwrap_or(0) > 0;
        any_updated || flushed_to_disk
    }

    /// Upgrade any non-exited terminals in an open terminal panel to real PTYs when a spawner is set.
    fn ensure_window_terminals_have_pty(&mut self, window: &mut WorkbenchWindow) -> bool {
        if !window.view.terminal_panel.manager.has_pty_spawner() {
            return false;
        }
        if !window.view.layout.panel_visible || window.view.layout.active_panel_tab != "terminal" {
            return false;
        }
        let state = self.window_state_mut(window);
        let missing: Vec<(String, u16, u16)> = window
            .view
            .terminal_panel
            .manager
            .terminals()
            .iter()
            .filter(|t| {
                !t.has_pty()
                    && !t.exited
                    && !window.view.terminal_panel.is_extension_pty_terminal(&t.id)
                    && !state.attempted_pty_upgrade_ids.contains(&t.id)
            })
            .map(|t| (t.id.clone(), t.rows.max(1), t.cols.max(1)))
            .collect();
        if missing.is_empty() {
            return false;
        }
        let mut upgraded = false;
        for (id, rows, cols) in missing {
            self.window_state_mut(window)
                .attempted_pty_upgrade_ids
                .insert(id.clone());
            match window
                .view
                .terminal_panel
                .manager
                .ensure_pty_for_terminal(&id, rows, cols)
            {
                Ok(true) => upgraded = true,
                Ok(false) => {}
                Err(err) => {
                    if let Some(term) = window.view.terminal_panel.manager.terminal_mut(&id) {
                        term.write_output(&format!("[PTY unavailable: {err}]"));
                    }
                    upgraded = true;
                }
            }
        }
        upgraded
    }

    /// Perform one non-blocking tick of all runtime subsystems.
    pub fn tick(&mut self, window: &mut WorkbenchWindow) {
        let _ = self.tick_reporting_change(window);
    }

    /// Perform one non-blocking tick of all runtime subsystems and return `true` only when
    /// visible workbench state may have changed (so idle ticks never force redraws).
    pub fn tick_reporting_change(&mut self, window: &mut WorkbenchWindow) -> bool {
        use rustcode_workbench::window::report_slow;
        // Ensure `tokio::runtime::Handle::try_current()` is active for every LSP/DAP/TreeView call.
        let rt_handle = self.runtime.handle().clone();
        let _rt_guard = rt_handle.enter();
        let mut changed = false;

        // 0. Sync ConfigurationFileWatcher hot-reload, keybindings hot-reload & `files.watcherExclude`
        if self.sync_config_hot_reload_and_watcher_excludes(window) {
            changed = true;
        }

        // 1. Ensure workspace folders are watched on this window's isolated watcher
        let started = Instant::now();
        let needs_watch = {
            let state = self.window_state_mut(window);
            window.view.workspace.folders().iter().any(|f| {
                let cleaned = strip_windows_verbatim_prefix(f.path.clone());
                cleaned.is_dir() && !state.watched_roots.contains(&cleaned)
            })
        };
        if needs_watch {
            let ws_folders: Vec<PathBuf> = window
                .view
                .workspace
                .folders()
                .iter()
                .map(|f| f.path.clone())
                .collect();
            for folder in ws_folders {
                let _ = self.watch_directory_for_window(window, &folder);
            }
        }
        report_slow("watching folders", started);

        // 2. Drain this window's isolated FileSystemWatcher events -> Explorer refresh + reload/conflict
        let started = Instant::now();
        if self.process_fs_events(window) {
            changed = true;
        }
        report_slow("file changes", started);

        // 3. Sync this window's isolated AutoSaveService config, edits, focus change, and timer ticks
        let started = Instant::now();
        if self.process_auto_save(window) {
            changed = true;
        }

        // 3b. Sync hotExit setting (only on config change), stage dirty buffers, flush debounced backups
        let cfg_rev = window.config.revision();
        let hot_exit_stale = self.window_state_mut(window).last_hot_exit_config_rev != cfg_rev;
        if hot_exit_stale {
            window.sync_hot_exit_config();
            self.window_state_mut(window).last_hot_exit_config_rev = cfg_rev;
        }
        window.sync_backups();
        window.backup_service.flush_due();
        self.save_session_for_recovery(window);
        report_slow("auto save and backups", started);

        // 3c. Flush any pending Settings UI edits to settings.json on disk
        if self.flush_pending_settings_writes(window) {
            changed = true;
        }

        // 3d. Ensure desktop terminal sessions have real PTYs attached when visible
        if self.ensure_window_terminals_have_pty(window) {
            changed = true;
        }

        // 4. Poll WorkbenchWindow runtime events (PTY, LSP, DAP, Webview IPC, commands)
        if window.poll_runtime_events_reporting_change() {
            changed = true;
        }
        self.start_notebook_runs(window);

        // 5. Drive NodeExtHostProcess auto-activation & bounded crash recovery
        let started = Instant::now();
        if self.process_ext_host(window) {
            changed = true;
        }
        report_slow("extension host", started);
        let started = Instant::now();

        // 6. Remote requests from the UI, background connects, and tunnel health
        let remote_before = self.remote_was_connected;
        let ports_before = self.port_forwards.len();
        self.process_remote_requests(window);
        self.process_remote(window);
        self.detect_remote_ports(window);
        if self.remote_was_connected != remote_before || self.port_forwards.len() != ports_before {
            changed = true;
        }

        // 7. Auto-updater: commands, timed checks, finished checks + ExtensionUpdateScheduler
        if self.process_updates(window) {
            changed = true;
        }
        if window.tick_extension_update_scheduler(false) {
            changed = true;
        }

        // 8. VS Code import requests and background extension installs
        if self.process_migration(window) {
            changed = true;
        }
        report_slow("remote, updates and import", started);

        // F5: start the debug session whenever we can safely block on the multi-thread runtime
        // (including when the UI thread holds `Handle::enter()`).
        if window.pending_debug_start {
            let can_block = matches!(self.runtime, RuntimeHandle::Owned(_))
                || self.runtime.handle().runtime_flavor()
                    == tokio::runtime::RuntimeFlavor::MultiThread;
            if can_block {
                window.pending_debug_start = false;
                changed = true;
                let handle = self.runtime.handle().clone();
                let res = tokio::task::block_in_place(|| {
                    handle.block_on(window.start_debug_session(None))
                });
                if let Err(err) = res {
                    window
                        .view
                        .notifications
                        .push_builtin_info("builtin:debugStart", &err, &[]);
                }
            }
        }
        changed
    }

    /// Compute the earliest instant at which the event loop must wake up to service pending
    /// runtime timers or active background producers, or `None` when completely idle
    /// (`ControlFlow::Wait` — zero idle CPU wakeups).
    pub fn next_wake_deadline(&self, window: &WorkbenchWindow, now: Instant) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut consider = |candidate: Instant| {
            earliest = Some(match earliest {
                Some(cur) => cur.min(candidate),
                None => candidate,
            });
        };

        let win_state = self.window_state(window);
        let has_fs_events = win_state.is_some_and(|s| !s.fs_events.lock().is_empty());
        let has_config_or_kb_reload = win_state.is_some_and(|s| {
            s.keybindings_dirty.load(Ordering::Acquire)
                || s.last_watcher_exclude_config_rev != window.config.revision()
        });
        let has_active_debug = window.dap_client.is_some()
            || window.pending_debug_start
            || window.view.debug_sidebar.session.is_active
            || !window.view.debug_sidebar.session.sessions.is_empty()
            || !window.view.debug_sidebar.ext_sessions.is_empty();
        let has_activating = win_state.is_some_and(|s| {
            !s.ext_host.activating_extension_ids.lock().is_empty()
                || !s.ext_host.pending_command_activations.lock().is_empty()
                || s.ext_host.pending_heartbeat_result.lock().is_some()
                || s.ext_host.pending_recovery_outcome.lock().is_some()
                || s.ext_host.recovery_in_flight.load(Ordering::Acquire)
        });

        let active_fast = has_fs_events
            || has_config_or_kb_reload
            || has_active_debug
            || has_activating
            || window.has_pending_ext_lifecycle_work()
            || self.pending_remote_connect.is_some()
            || self.port_detection.pending.is_some()
            || self.updater.is_checking()
            || self.migration_installs.is_some()
            || window.has_active_background_work();

        if active_fast {
            return Some(now + self.config.tick_interval);
        }

        if let Some(due) = window.next_wake_deadline() {
            consider(due);
        }
        if let Some(due) = win_state.and_then(|s| s.auto_save.next_deadline()) {
            consider(due);
        }
        if let Some(due) = window.backup_service.next_flush_deadline() {
            consider(due);
        }
        if let Some(restart_at) = win_state.and_then(|s| s.ext_host.next_restart_at) {
            consider(restart_at);
        }
        if window
            .view
            .editor_area
            .notebooks
            .values()
            .any(|nb| nb.document.is_dirty)
        {
            consider(now + Duration::from_secs(3));
        }
        if let Some(state) = win_state {
            if state.ext_host.is_running() {
                let hb = state
                    .ext_host
                    .watchdog
                    .heartbeat_interval()
                    .clamp(Duration::from_secs(1), Duration::from_secs(5));
                consider(now + hb);
            }
        }
        if self.remote_session.is_some() {
            let next_port_poll = self
                .port_detection
                .last_poll
                .map_or(now, |last| last + PORT_POLL);
            consider(next_port_poll);
        }
        if window.has_active_lsp_clients() {
            consider(now + Duration::from_millis(500));
        }

        let update_mode = self
            .last_update_settings
            .as_ref()
            .filter(|(rev, _, _, _)| *rev == window.config.revision())
            .map(|(_, mode, _, _)| *mode)
            .unwrap_or_else(|| Self::update_settings(window).0);
        if let Some(next_update) = self.updater.next_auto_check_at(update_mode, now) {
            consider(next_update);
        }

        earliest
    }

    /// Send queued cells to their extension notebook controllers.
    fn start_notebook_runs(&self, window: &mut WorkbenchWindow) {
        let Some(bridge) = window.language_bridge.clone() else {
            return;
        };
        for run in window.take_notebook_runs() {
            let bridge = Arc::clone(&bridge);
            self.runtime.handle().spawn(async move {
                if run.interrupt {
                    if let Err(err) = bridge
                        .request_notebook_interrupt(&run.controller_id, &run.uri)
                        .await
                    {
                        eprintln!("Warning: could not interrupt the notebook kernel: {err}");
                    }
                    return;
                }
                let result = bridge
                    .request_notebook_execute_cells(
                        &run.controller_id,
                        &run.uri,
                        &run.indices,
                        &run.cells,
                    )
                    .await;
                // The request times out while a long cell is still running.
                if let Err(err) = result {
                    if !err.starts_with("Timed out") {
                        eprintln!("Warning: notebook execution failed: {err}");
                    }
                }
            });
        }
    }

    /// Handle `workbench.action.importVSCodeSettings` and the steps chosen in its prompt.
    fn process_migration(&mut self, window: &mut WorkbenchWindow) -> bool {
        use crate::migration::{
            discover_installs, flatten_setting_keys, import_from, HostEnv, ImportOptions,
            ImportTarget,
        };
        let mut changed = false;

        if let Some(rx) = &self.migration_installs {
            match rx.try_recv() {
                Ok((installed, unavailable)) => {
                    self.migration_installs = None;
                    let mut message = format!(
                        "Installed {} extension(s) from Open VSX. Reload the window to activate them.",
                        installed.len()
                    );
                    if !unavailable.is_empty() {
                        let ids: Vec<&str> = unavailable.iter().map(|(id, _)| id.as_str()).collect();
                        message.push_str(&format!(" Not available on Open VSX: {}.", ids.join(", ")));
                    }
                    window
                        .view
                        .notifications
                        .push_builtin_info("builtin:importVSCodeExtensions", &message, &[]);
                    changed = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.migration_installs = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }

        let requests = std::mem::take(&mut window.pending_migration_requests);
        if requests.is_empty() {
            return changed;
        }
        changed = true;
        let Some(app_paths) = self.app_paths.clone() else {
            window.view.notifications.push_builtin_info(
                "builtin:importVSCode",
                "Importing from VS Code is not available in this session.",
                &[],
            );
            return changed;
        };
        let installs = discover_installs(&HostEnv::from_process());
        let Some(install) = installs.first().cloned() else {
            window.view.notifications.push_builtin_info(
                "builtin:importVSCode",
                "No VS Code, VS Code Insiders or VSCodium settings were found on this machine.",
                &[],
            );
            return changed;
        };
        for request in requests {
            let options = match request.as_str() {
                "prompt" => {
                    window.view.notifications.push_builtin_modal(
                        "builtin:importVSCodePrompt",
                        rustcode_ext_host::window::NotificationSeverity::Info,
                        &format!("Import your settings from {}?", install.name),
                        Some(&format!(
                            "Settings, keybindings, user snippets and tasks from {} are merged into RustCode (existing files are backed up). \"Import Everything\" also installs your extensions from Open VSX.",
                            install.user_dir.display()
                        )),
                        &["Import Everything", "Settings and Keybindings Only", "Preview"],
                    );
                    continue;
                }
                "importAll" => ImportOptions::default(),
                "importSettings" => ImportOptions {
                    snippets: false,
                    tasks: false,
                    extensions: false,
                    ..ImportOptions::default()
                },
                "dryRun" => ImportOptions {
                    dry_run: true,
                    ..ImportOptions::default()
                },
                _ => continue,
            };
            let target = ImportTarget::from_app_paths(&app_paths);
            let known = flatten_setting_keys(
                &rustcode_platform::configuration::ConfigurationService::new().get_all(),
            );
            let report = import_from(&install, &target, options, &known);
            if !options.dry_run {
                let _ = window.config.load_user_settings_from_disk(&target.settings_file);
                let _ = window
                    .keybindings
                    .load_user_keybindings_from_disk(&target.keybindings_file);
                window.sync_configuration();
            }
            window.view.notifications.push_builtin_info(
                "builtin:importVSCodeResult",
                &report.summary(),
                &[],
            );
            if options.extensions && !options.dry_run && !report.extensions.is_empty() && self.migration_installs.is_none() {
                let extensions = report.extensions.clone();
                let paths_clone = app_paths.clone();
                let config_clone = window.config.clone();
                let (tx, rx) = std::sync::mpsc::channel();
                let wake = Arc::clone(&self.wake_callback);
                std::thread::spawn(move || {
                    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                        return;
                    };
                    let installer = build_configured_extension_installer(&paths_clone, &config_clone);
                    let result = runtime.block_on(crate::migration::install_extensions(&installer, &extensions));
                    let _ = tx.send(result);
                    if let Some(cb) = wake.lock().as_ref().cloned() {
                        cb();
                    }
                });
                self.migration_installs = Some(rx);
            }
        }
        changed
    }

    fn update_settings(
        window: &WorkbenchWindow,
    ) -> (crate::updater::UpdateMode, crate::updater::UpdateChannel, String) {
        let mode = window
            .config
            .get::<String>("update.mode")
            .map(|m| crate::updater::UpdateMode::parse(&m))
            .unwrap_or_default();
        let channel = window
            .config
            .get::<String>("update.channel")
            .map(|c| crate::updater::UpdateChannel::parse(&c))
            .unwrap_or_default();
        let feed = window
            .config
            .get::<String>("update.feedUrl")
            .unwrap_or_default();
        (mode, channel, feed)
    }

    fn start_update_check(&mut self, window: &WorkbenchWindow, manual: bool) {
        let (mode, channel, feed) = Self::update_settings(window);
        let Some(cfg) = self.updater.config_for(mode, channel, &feed) else {
            if manual {
                window.view.notifications.push_builtin_info(
                    "builtin:update",
                    "Updates are not available in this session (no user data directory).",
                    &[],
                );
            }
            return;
        };
        self.updater.start_check(
            cfg,
            manual,
            Arc::new(crate::updater::CurlTransport),
            Arc::new(crate::updater::TarExtractor),
        );
    }

    /// Handle `update.*` commands, run timed checks per `update.mode`, and surface results.
    fn process_updates(&mut self, window: &mut WorkbenchWindow) -> bool {
        use crate::updater::{UpdateMode, UpdateOutcome};
        let mut changed = false;

        let cfg_rev = window.config.revision();
        let (mode, _, _) = match &self.last_update_settings {
            Some((rev, m, c, f)) if *rev == cfg_rev => (*m, *c, f.clone()),
            _ => {
                let (m, c, f) = Self::update_settings(window);
                self.last_update_settings = Some((cfg_rev, m, c, f.clone()));
                (m, c, f)
            }
        };

        let requests = std::mem::take(&mut window.pending_update_requests);
        if !requests.is_empty() {
            changed = true;
        }
        for request in requests {
            match request.as_str() {
                "update.checkForUpdate" => {
                    if mode == UpdateMode::None {
                        window.view.notifications.push_builtin_info(
                            "builtin:update",
                            "Updates are disabled (update.mode is \"none\").",
                            &[],
                        );
                    } else if self.updater.is_checking() {
                        window.view.notifications.push_builtin_info(
                            "builtin:update",
                            "Checking for updates...",
                            &[],
                        );
                    } else {
                        self.start_update_check(window, true);
                    }
                }
                "update.restartToUpdate" => self.restart_to_update(window),
                "update.showReleaseNotes" => {
                    if let Some((version, notes)) = self.updater.latest_notes().cloned() {
                        let body = if notes.trim().is_empty() {
                            format!(
                                "# RustCode {version}\n\nNo release notes were published for this version.\n"
                            )
                        } else {
                            format!("# RustCode {version}\n\n{notes}\n")
                        };
                        window.open_file(
                            "rustcode://release-notes",
                            &format!("Release Notes: {version}"),
                            &body,
                            false,
                        );
                    } else {
                        window.view.notifications.push_builtin_info(
                            "builtin:update",
                            "No release notes yet. Run \"Check for Updates\" first.",
                            &[],
                        );
                    }
                }
                _ => {}
            }
        }

        if self.updater.wants_auto_check(mode, Instant::now()) {
            self.start_update_check(window, false);
        }

        let Some(result) = self.updater.poll() else {
            return changed;
        };
        match result.outcome {
            Ok(UpdateOutcome::Ready(staged)) => {
                changed = true;
                window.view.notifications.push_builtin_info(
                    "builtin:updateReady",
                    &format!(
                        "RustCode {} is ready to install. Restart to update.",
                        staged.version
                    ),
                    &["Restart to Update", "Release Notes"],
                );
                window
                    .view
                    .status_bar
                    .model
                    .set_item(rustcode_workbench::statusbar::StatusBarItem {
                        id: "workbench.status.update".to_string(),
                        text: "$(sync) Restart to Update".to_string(),
                        tooltip: Some(format!("RustCode {} has been downloaded", staged.version)),
                        command: Some("update.restartToUpdate".to_string()),
                        alignment: rustcode_workbench::statusbar::StatusBarAlignment::Right,
                        priority: 10,
                    });
            }
            Ok(UpdateOutcome::AvailableNotifyOnly { version, reason, .. }) => {
                changed = true;
                window.view.notifications.push_builtin_info(
                    "builtin:updateAvailable",
                    &format!(
                        "RustCode {version} is available. It cannot be installed automatically: {reason}."
                    ),
                    &["Release Notes"],
                );
            }
            Ok(UpdateOutcome::UpToDate { latest }) => {
                if result.manual {
                    changed = true;
                    window.view.notifications.push_builtin_info(
                        "builtin:update",
                        &format!("RustCode is up to date (latest release: {latest})."),
                        &[],
                    );
                }
            }
            Err(err) => {
                if result.manual {
                    changed = true;
                    window.view.notifications.push_builtin_info(
                        "builtin:update",
                        &format!("Checking for updates failed: {err}"),
                        &[],
                    );
                }
            }
        }
        changed
    }

    /// Hand the staged update to its own binary (which swaps the install after we exit), flush
    /// hot-exit backups and state, then exit.
    fn restart_to_update(&mut self, window: &mut WorkbenchWindow) {
        let Some(staged) = self.updater.staged().cloned() else {
            window.view.notifications.push_builtin_info(
                "builtin:update",
                "No update has been downloaded yet.",
                &[],
            );
            return;
        };
        let install_root = std::env::current_exe()
            .ok()
            .and_then(|exe| crate::updater::install_root_for_exe(&exe));
        let Some(install_root) = install_root else {
            window.view.notifications.push_builtin_info(
                "builtin:update",
                "Cannot locate the RustCode installation to update.",
                &[],
            );
            return;
        };
        if let Err(err) = crate::updater::spawn_apply_helper(&staged, &install_root) {
            window.view.notifications.push_builtin_info(
                "builtin:update",
                &format!("Could not start the update: {err}"),
                &[],
            );
            return;
        }
        self.shutdown(window);
        std::process::exit(0);
    }

    fn process_fs_events(&mut self, window: &mut WorkbenchWindow) -> bool {
        let raw_events = {
            let state = self.window_state_mut(window);
            let mut guard = state.fs_events.lock();
            if guard.is_empty() {
                return false;
            }
            std::mem::take(&mut *guard)
        };

        let mut latest_by_path: HashMap<PathBuf, FileChangeType> = HashMap::new();
        for ev in raw_events {
            let cleaned = strip_windows_verbatim_prefix(ev.path);
            latest_by_path.insert(cleaned, ev.change_type);
        }

        let changes_source_control = {
            let state = self.window_state_mut(window);
            latest_by_path.keys().any(|path| {
                if let Some(relative) = state
                    .watched_roots
                    .iter()
                    .find_map(|root| rustcode_platform::path_strip_prefix(path, root))
                {
                    affects_source_control(&relative)
                } else {
                    affects_source_control(path)
                }
            })
        };
        if changes_source_control {
            window.request_scm_refresh();
        }
        window.view.explorer.model.sync_paths(latest_by_path.keys());

        // M2.3: Dispatch live FileSystemWatcher events to all registered extension watchers
        // (`vscode.workspace.createFileSystemWatcher`), regardless of whether the file is open.
        if let Some(bridge) = &window.language_bridge {
            for (path, change_type) in &latest_by_path {
                let kind = match change_type {
                    FileChangeType::Created => "create",
                    FileChangeType::Changed => "change",
                    FileChangeType::Deleted => "delete",
                };
                let uri = path_to_file_uri(path);
                bridge
                    .file_watcher_manager
                    .dispatch_fs_change(&bridge.rpc_bridge, kind, &uri);
            }
        }

        for (path, change_type) in latest_by_path {
            let Some(uri) = window.view.editor_area.find_open_tab_uri_for_path(&path) else {
                continue;
            };
            let is_dirty = window
                .view
                .editor_area
                .any_editor_for_uri(&uri)
                .is_some_and(|ed| ed.is_dirty());

            if is_dirty {
                if self
                    .window_state_mut(window)
                    .conflict_notified_paths
                    .insert(path.clone())
                {
                    push_warning_notification(
                        window,
                        format!(
                            "File '{}' changed on disk while buffer has unsaved changes.",
                            path.display()
                        ),
                    );
                }
                continue;
            }

            match change_type {
                FileChangeType::Created | FileChangeType::Changed => {
                    if window.refresh_open_file_from_disk(&path) {
                        let state = self.window_state_mut(window);
                        state.conflict_notified_paths.remove(&path);
                        if let Some(doc_lock) = window
                            .view
                            .editor_area
                            .any_editor_for_uri(&uri)
                            .and_then(|ed| ed.document.clone())
                        {
                            state
                                .tracked_doc_versions
                                .insert(path.clone(), doc_lock.read().version_id);
                        }
                    }
                }
                FileChangeType::Deleted => {
                    if self
                        .window_state_mut(window)
                        .conflict_notified_paths
                        .insert(path.clone())
                    {
                        push_warning_notification(
                            window,
                            format!("File '{}' was deleted on disk.", path.display()),
                        );
                    }
                }
            }
        }
        true
    }

    fn sync_auto_save_config(&mut self, window: &WorkbenchWindow) {
        let cfg_rev = window.config.revision();
        let mode_str = window
            .config
            .get::<String>("files.autoSave")
            .or_else(|| window.config.get::<String>("editor.autoSave"))
            .unwrap_or_else(|| "off".to_string());
        let delay_ms = window
            .config
            .get::<u64>("files.autoSaveDelay")
            .unwrap_or(1000)
            .max(10);

        let state = self.window_state_mut(window);
        if cfg_rev == state.last_auto_save_config_rev {
            return;
        }
        state.last_auto_save_config_rev = cfg_rev;

        if state
            .last_auto_save_setting
            .as_ref()
            .is_some_and(|(m, d)| m == &mode_str && *d == delay_ms)
        {
            return;
        }

        let mode = match mode_str.as_str() {
            "afterDelay" => AutoSaveMode::AfterDelay,
            "onFocusChange" => AutoSaveMode::OnFocusChange,
            "onWindowChange" => AutoSaveMode::OnWindowChange,
            _ => AutoSaveMode::Off,
        };

        state.auto_save.set_config(AutoSaveConfig {
            mode,
            delay: Duration::from_millis(delay_ms),
        });
        state.last_auto_save_setting = Some((mode_str, delay_ms));
    }

    fn unregister_closed_documents(&mut self, window: &mut WorkbenchWindow) {
        let closed_paths = window.take_closed_document_paths();
        let mut open_paths: HashSet<PathBuf> = HashSet::new();
        for editor in window
            .view
            .editor_area
            .editors
            .values()
            .chain(window.view.editor_area.split_editors.values())
        {
            if let Some(doc_lock) = &editor.document {
                if let Some(path) = doc_lock.read().path.as_ref() {
                    open_paths.insert(strip_windows_verbatim_prefix(path.clone()));
                }
            }
        }

        let state = self.window_state_mut(window);
        let mut to_remove: Vec<PathBuf> = closed_paths
            .into_iter()
            .map(strip_windows_verbatim_prefix)
            .filter(|p| !open_paths.contains(p))
            .collect();
        for tracked in state.tracked_doc_versions.keys() {
            if !open_paths.contains(tracked) && !to_remove.contains(tracked) {
                to_remove.push(tracked.clone());
            }
        }

        for path in to_remove {
            state.auto_save.close_document(&path);
            state.tracked_doc_versions.remove(&path);
            state.conflict_notified_paths.remove(&path);
            if state
                .last_focused_doc_path
                .as_ref()
                .is_some_and(|p| rustcode_platform::paths_equivalent(p, &path))
            {
                state.last_focused_doc_path = None;
            }
        }
    }

    fn register_open_documents(&mut self, window: &WorkbenchWindow) {
        let state = self.window_state_mut(window);
        for editor in window
            .view
            .editor_area
            .editors
            .values()
            .chain(window.view.editor_area.split_editors.values())
        {
            let Some(doc_lock) = &editor.document else {
                continue;
            };
            let (path_opt, version_id, is_dirty) = {
                let d = doc_lock.read();
                (d.path.clone(), d.version_id, d.is_dirty)
            };
            let Some(path) = path_opt else {
                continue;
            };
            let cleaned = strip_windows_verbatim_prefix(path);
            if !state.tracked_doc_versions.contains_key(&cleaned) {
                state.auto_save.register(Arc::clone(doc_lock));
                state.tracked_doc_versions.insert(cleaned.clone(), version_id);
                if is_dirty {
                    state.auto_save.on_document_content_changed(&cleaned);
                }
            } else if state.tracked_doc_versions.get(&cleaned).copied() != Some(version_id) {
                state.tracked_doc_versions.insert(cleaned.clone(), version_id);
                if is_dirty {
                    state.auto_save.on_document_content_changed(&cleaned);
                } else {
                    state.conflict_notified_paths.remove(&cleaned);
                }
            } else if !is_dirty {
                state.conflict_notified_paths.remove(&cleaned);
            }
        }
    }

    fn handle_auto_save_results(
        &mut self,
        window: &mut WorkbenchWindow,
        results: Vec<Result<rustcode_platform::fs::FileMetadata, rustcode_platform::fs::FileSystemError>>,
    ) -> bool {
        let mut any_saved = false;
        let mut saved_paths = Vec::new();
        for meta in results.into_iter().flatten() {
            any_saved = true;
            saved_paths.push(meta.path);
        }
        if any_saved {
            for p in &saved_paths {
                if let Some(uri) = window.view.editor_area.find_open_tab_uri_for_path(p) {
                    window
                        .view
                        .editor_area
                        .for_each_editor_for_uri_mut(&uri, |ed| {
                            ed.undo_stack.mark_saved();
                        });
                }
            }
            window.view.editor_area.sync_dirty_states();
            Self::sync_tab_dirty_flags_after_auto_save(window);
            window.sync_document_lifecycle();
            let state = self.window_state_mut(window);
            for p in saved_paths {
                state.conflict_notified_paths.remove(&p);
                if let Some(bridge) = &window.language_bridge {
                    let uri = window
                        .view
                        .editor_area
                        .find_open_tab_uri_for_path(&p)
                        .unwrap_or_else(|| path_to_file_uri(&p));
                    bridge.did_save_document_sync(&uri);
                }
            }
        }
        any_saved
    }

    fn process_auto_save(&mut self, window: &mut WorkbenchWindow) -> bool {
        let mut changed = false;
        self.sync_auto_save_config(window);
        self.unregister_closed_documents(window);
        self.register_open_documents(window);

        let current_active_path = window
            .view
            .editor_area
            .active_editor()
            .and_then(|ed| ed.document.as_ref())
            .and_then(|d| d.read().path.clone())
            .map(strip_windows_verbatim_prefix);
        let current_focus = window.view.focused_region;

        let lost_prev_path = {
            let state = self.window_state_mut(window);
            let lost = state.last_focused_doc_path.as_ref().is_some_and(|prev| {
                current_active_path.as_ref() != Some(prev)
                    || (state.last_focused_region == FocusedRegion::Editor
                        && current_focus != FocusedRegion::Editor)
            });
            let prev = if lost {
                state.last_focused_doc_path.clone()
            } else {
                None
            };
            state.last_focused_doc_path = current_active_path;
            state.last_focused_region = current_focus;
            prev
        };

        if let Some(prev) = lost_prev_path {
            if let Some(res) = self
                .window_state_mut(window)
                .auto_save
                .on_focus_lost(&prev, &window.file_system)
            {
                changed |= self.handle_auto_save_results(window, vec![res]);
            }
        }

        let tick_results = self
            .window_state_mut(window)
            .auto_save
            .tick(&window.file_system);
        if !tick_results.is_empty() {
            changed |= self.handle_auto_save_results(window, tick_results);
        }
        if window.tick_auto_save() > 0 {
            Self::sync_tab_dirty_flags_after_auto_save(window);
            changed = true;
        }
        changed
    }

    fn process_ext_host(&mut self, window: &mut WorkbenchWindow) -> bool {
        let mut changed = false;

        // Drive any pending `vscode.debug.startDebugging` sessions on the Tokio runtime.
        let pending_debug_starts = window.take_pending_ext_debug_starts();
        if !pending_debug_starts.is_empty() {
            let can_block = matches!(self.runtime, RuntimeHandle::Owned(_))
                || self.runtime.handle().runtime_flavor()
                    == tokio::runtime::RuntimeFlavor::MultiThread;
            if can_block {
                let handle = self.runtime.handle().clone();
                for session in pending_debug_starts {
                    let res = tokio::task::block_in_place(|| {
                        handle.block_on(window.process_ext_debug_session_start(session))
                    });
                    if let Err(err) = res {
                        push_warning_notification(
                            window,
                            format!("Extension debug session start failed: {err}"),
                        );
                    }
                    changed = true;
                }
            }
        }

        let is_trusted = window.is_workspace_trusted();
        let (became_trusted, deferred) = {
            let state = self.window_state_mut(window);
            let became = state.last_known_trusted == Some(false) && is_trusted;
            state.last_known_trusted = Some(is_trusted);
            let def = if became {
                state.ext_host.workspace_contains_checked = false;
                std::mem::take(&mut state.deferred_trust_events)
            } else {
                Vec::new()
            };
            (became, def)
        };
        if became_trusted {
            changed = true;
            let loader = self.ext_loader.read();
            window.sync_extension_trust_state(&loader);
            drop(loader);
            for ev in deferred {
                if ev != "workspaceContains" {
                    self.trigger_activation_event(window, &ev);
                }
            }
            self.trigger_activation_event(window, "*");
            self.trigger_activation_event(window, "onStartupFinished");
        }

        if window.pending_ext_host_restart_request {
            window.pending_ext_host_restart_request = false;
            let _ = self.restart_ext_host(window);
            return true;
        }
        if self.config.disable_extensions {
            return changed;
        }

        // Handle extension disable/uninstall deactivation requests cleanly via `deactivate_extension`.
        let pending_deactivations = window.take_pending_deactivations();
        if !pending_deactivations.is_empty() {
            changed = true;
            let bridge_opt = window.language_bridge.clone();
            let wake = Arc::clone(&self.wake_callback);
            for ext_id in pending_deactivations {
                {
                    let state = self.window_state_mut(window);
                    state.ext_host.activated_extension_ids.remove(&ext_id);
                    state.ext_host.activating_extension_ids.lock().remove(&ext_id);
                }
                self.ext_loader.write().deactivate(&ext_id);
                if let Some(bridge) = bridge_opt.clone() {
                    let wake_cb = Arc::clone(&wake);
                    let id_clone = ext_id.clone();
                    self.runtime.handle().spawn(async move {
                        let _ = bridge.deactivate_extension(&id_clone, "disable").await;
                        if let Some(cb) = wake_cb.lock().as_ref().cloned() {
                            cb();
                        }
                    });
                }
            }
        }

        // Load newly installed extensions into the live extension loader, apply ALL manifest
        // contributions (without overwriting active theme!), and trigger activation.
        let newly_installed = window.take_pending_installed_extensions();
        if !newly_installed.is_empty() {
            changed = true;
            let locale = window.localizer.locale();
            let mut newly_loaded_exts = Vec::new();
            {
                let mut loader = self.ext_loader.write();
                for ext in &newly_installed {
                    if let Ok(loaded) = loader.load_from_dir_for_locale(&ext.root_dir, &locale) {
                        newly_loaded_exts.push(loaded.clone());
                    }
                }
                if let Some(bridge) = &window.language_bridge {
                    bridge.env_manager.hydrate_from_loader(&loader);
                }
                window.sync_extension_trust_state(&loader);
            }
            for loaded in &newly_loaded_exts {
                window.apply_loaded_extension_contributions(loaded);
            }
            self.window_state_mut(window)
                .ext_host
                .workspace_contains_checked = false;
            self.register_contributed_command_stubs(window);
            let mut events_to_fire: Vec<String> =
                vec!["*".to_string(), "onStartupFinished".to_string()];
            for ed in window.view.editor_area.editors.values() {
                if let Some(doc) = &ed.document {
                    let lang = doc.read().language_id.clone();
                    let ev = format!("onLanguage:{lang}");
                    if !events_to_fire.contains(&ev) {
                        events_to_fire.push(ev);
                    }
                }
            }
            for ev in events_to_fire {
                self.trigger_activation_event(window, &ev);
            }
        }

        // Drain completed `ExtHostSupervisor::poll_and_recover()` outcomes for this window.
        let recovery_outcome = self
            .window_state_mut(window)
            .ext_host
            .pending_recovery_outcome
            .lock()
            .take();
        if let Some(outcome) = recovery_outcome {
            let healthy_reset = self.config.ext_host_healthy_reset_after;
            let warn_msg = {
                let state = self.window_state_mut(window);
                let from_manual_restart =
                    std::mem::take(&mut state.ext_host.manual_restart_pending_outcome);
                state.ext_host.recovery_history.push(outcome.clone());
                match &outcome {
                    WatchdogRecoveryOutcome::Healthy { latency_ms } => {
                        state.ext_host.watchdog.record_ack(Instant::now(), *latency_ms);
                        state.ext_host.watchdog_warning_shown = false;
                        if let Some(since) = state.ext_host.last_healthy_at {
                            if since.elapsed() >= healthy_reset {
                                state.ext_host.restart_count = 0;
                                state.ext_host.last_healthy_at = Some(Instant::now());
                            }
                        }
                        None
                    }
                    WatchdogRecoveryOutcome::Restarted {
                        new_pid,
                        rehydrated_extensions,
                        ..
                    } => {
                        if !from_manual_restart {
                            state.ext_host.restart_count += 1;
                            state.ext_host.watchdog.record_restart(Instant::now());
                        }
                        state.ext_host.running_flag.store(true, Ordering::Release);
                        state
                            .ext_host
                            .pid_cache
                            .store(new_pid.unwrap_or(0), Ordering::Release);
                        for ext_id in rehydrated_extensions {
                            state
                                .ext_host
                                .activated_extension_ids
                                .insert(ext_id.clone());
                        }
                        state.ext_host.watchdog_warning_shown = false;
                        state.ext_host.last_healthy_at = Some(Instant::now());
                        changed = true;
                        None
                    }
                    WatchdogRecoveryOutcome::UnresponsiveAutoRestartDisabled { .. } => {
                        state.ext_host.watchdog.record_miss();
                        if !state.ext_host.watchdog_warning_shown {
                            state.ext_host.watchdog_warning_shown = true;
                            changed = true;
                            Some(
                                "Extension Host unresponsive (auto-restart disabled) — use 'Developer: Restart Extension Host' to restart."
                                    .to_string(),
                            )
                        } else {
                            None
                        }
                    }
                    WatchdogRecoveryOutcome::RestartLimitReached { .. } => {
                        state.ext_host.spawn_failed_permanently = true;
                        state.ext_host.running_flag.store(false, Ordering::Release);
                        if !state.ext_host.watchdog_warning_shown {
                            state.ext_host.watchdog_warning_shown = true;
                            changed = true;
                            Some(
                                "Extension Host unresponsive or terminated unexpectedly and reached automatic restart limit."
                                    .to_string(),
                            )
                        } else {
                            None
                        }
                    }
                    WatchdogRecoveryOutcome::RestartFailed { error, .. } => {
                        if from_manual_restart {
                            state.ext_host.restart_count =
                                state.ext_host.restart_count.saturating_sub(1);
                        }
                        state.ext_host.running_flag.store(false, Ordering::Release);
                        if !state.ext_host.watchdog_warning_shown {
                            state.ext_host.watchdog_warning_shown = true;
                            changed = true;
                            Some(format!("Extension Host automatic restart failed: {error}"))
                        } else {
                            None
                        }
                    }
                }
            };
            if let Some(msg) = warn_msg {
                push_warning_notification(window, msg);
            }
        }

        // Poll this window's `ExtHostSupervisor` non-blockingly when dead or heartbeat due.
        let auto_restart_setting = window
            .config
            .get::<bool>("extensions.autoRestartOnHang")
            .unwrap_or(true);
        let maybe_spawn_supervisor_poll = {
            let state = self.window_state_mut(window);
            if let Some(sup) = state.ext_host.supervisor.clone() {
                if !state.ext_host.shutting_down
                    && !state.ext_host.spawn_failed_permanently
                    && !state.ext_host.recovery_in_flight.load(Ordering::Acquire)
                {
                    if let Ok(mut guard) = sup.try_lock() {
                        guard.set_auto_restart_enabled(auto_restart_setting);
                        let alive = guard.process().is_some_and(NodeExtHostProcess::is_running);
                        state.ext_host.running_flag.store(alive, Ordering::Release);
                        state.ext_host.pid_cache.store(
                            guard
                                .process()
                                .and_then(NodeExtHostProcess::pid)
                                .unwrap_or(0),
                            Ordering::Release,
                        );
                        let interval = guard.watchdog().heartbeat_interval();
                        let poll_due = !alive
                            || state
                                .ext_host
                                .last_supervisor_poll
                                .is_none_or(|t| t.elapsed() >= interval);
                        if poll_due {
                            state.ext_host.recovery_in_flight.store(true, Ordering::Release);
                            state.ext_host.last_supervisor_poll = Some(Instant::now());
                            Some((
                                Arc::clone(&sup),
                                Arc::clone(&state.ext_host.pending_recovery_outcome),
                                Arc::clone(&state.ext_host.recovery_in_flight),
                                Arc::clone(&state.ext_host.running_flag),
                                Arc::clone(&state.ext_host.pid_cache),
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((sup, outcome_slot, in_flight, running_flag, pid_cache)) =
            maybe_spawn_supervisor_poll
        {
            let wake = Arc::clone(&self.wake_callback);
            self.runtime.handle().spawn(async move {
                let outcome = {
                    let mut guard = sup.lock().await;
                    let res = guard.poll_and_recover().await;
                    let alive = guard.process().is_some_and(NodeExtHostProcess::is_running);
                    let pid = guard
                        .process()
                        .and_then(NodeExtHostProcess::pid)
                        .unwrap_or(0);
                    running_flag.store(alive, Ordering::Release);
                    pid_cache.store(pid, Ordering::Release);
                    res
                };
                *outcome_slot.lock() = Some(outcome);
                in_flight.store(false, Ordering::Release);
                if let Some(cb) = wake.lock().as_ref().cloned() {
                    cb();
                }
            });
        }

        // Legacy/manual-process path (used for remote ext hosts or manually attached test hosts).
        let hb_res = self
            .window_state_mut(window)
            .ext_host
            .pending_heartbeat_result
            .lock()
            .take();
        if let Some((ack_at, res)) = hb_res {
            let state = self.window_state_mut(window);
            match res {
                Ok(lat) => {
                    state.ext_host.watchdog.record_ack(ack_at, lat);
                    state.ext_host.watchdog_warning_shown = false;
                }
                Err(_) => {
                    state.ext_host.watchdog.record_miss();
                }
            }
        }

        let mut manual_warn: Option<&'static str> = None;
        let mut spawn_manual_ping: Option<(
            Arc<rustcode_ext_host::LanguageFeatureBridge>,
            PendingHeartbeatSlot,
        )> = None;
        {
            let max_restarts = self.config.max_ext_host_restarts;
            let backoff = self.config.ext_host_restart_backoff;
            let healthy_reset = self.config.ext_host_healthy_reset_after;
            let bridge_opt = window.language_bridge.clone();
            let state = self.window_state_mut(window);
            if let Some(proc) = &state.ext_host.manual_process {
                if !proc.is_running() && !state.ext_host.shutting_down {
                    changed = true;
                    state.ext_host.manual_process = None;
                    state.ext_host.running_flag.store(false, Ordering::Release);
                    state.ext_host.pid_cache.store(0, Ordering::Release);
                    state.ext_host.last_healthy_at = None;
                    if let Some(bridge) = &bridge_opt {
                        bridge.reset_for_host_restart();
                    }
                    state.ext_host.activating_extension_ids.lock().clear();

                    if state.ext_host.restart_count < max_restarts {
                        state.ext_host.next_restart_at = Some(Instant::now() + backoff);
                    } else if !state.ext_host.spawn_failed_permanently {
                        state.ext_host.spawn_failed_permanently = true;
                        manual_warn = Some(
                            "Extension host terminated unexpectedly and exceeded automatic restart limit.",
                        );
                    }
                } else if proc.is_running() {
                    let now = Instant::now();
                    if state.ext_host.watchdog.should_send_heartbeat(now) {
                        if let Some(bridge) = bridge_opt {
                            state.ext_host.watchdog.mark_ping_sent(now);
                            spawn_manual_ping =
                                Some((bridge, Arc::clone(&state.ext_host.pending_heartbeat_result)));
                        }
                    }
                    match state.ext_host.watchdog.check_health(now) {
                        WatchdogHealth::Healthy { .. } => {}
                        WatchdogHealth::Unresponsive { .. } => {
                            if !state.ext_host.watchdog_warning_shown {
                                state.ext_host.watchdog_warning_shown = true;
                                changed = true;
                                manual_warn = Some(
                                    "Extension Host unresponsive — use 'Developer: Restart Extension Host' to restart.",
                                );
                            }
                        }
                        WatchdogHealth::RestartLimitReached { .. } => {
                            if !state.ext_host.watchdog_warning_shown {
                                state.ext_host.watchdog_warning_shown = true;
                                changed = true;
                                manual_warn = Some(
                                    "Extension Host unresponsive and reached auto-restart limit.",
                                );
                            }
                        }
                    }
                    if let Some(since) = state.ext_host.last_healthy_at {
                        if since.elapsed() >= healthy_reset {
                            state.ext_host.restart_count = 0;
                            state.ext_host.last_healthy_at = Some(now);
                        }
                    }
                }
            }
        }
        if let Some((bridge, slot)) = spawn_manual_ping {
            let wake = Arc::clone(&self.wake_callback);
            self.runtime.handle().spawn(async move {
                let res = bridge.ping_ext_host().await;
                *slot.lock() = Some((Instant::now(), res));
                if let Some(cb) = wake.lock().as_ref().cloned() {
                    cb();
                }
            });
        }
        if let Some(msg) = manual_warn {
            push_warning_notification(window, msg);
        }

        // Handle scheduled restart (for manual/remote host crash recovery).
        let scheduled_restart = self.window_state_mut(window).ext_host.next_restart_at;
        if let Some(deadline) = scheduled_restart {
            if Instant::now() >= deadline {
                changed = true;
                {
                    let state = self.window_state_mut(window);
                    state.ext_host.next_restart_at = None;
                    state.ext_host.restart_count += 1;
                }
                if self.spawn_ext_host(window) {
                    let to_reactivate: Vec<String> = self
                        .window_state_mut(window)
                        .ext_host
                        .activated_extension_ids
                        .iter()
                        .cloned()
                        .collect();
                    for ext_id in to_reactivate {
                        self.spawn_activate_extension(window, &ext_id, Some("onRestart"));
                    }
                }
            }
            return changed;
        }

        if self.config.spawn_ext_host_on_startup
            && !self.window_state_mut(window).ext_host.has_host()
        {
            let _ = self.spawn_ext_host(window);
        }

        // Workspace open / folder change -> update isolated workspace storage root and trigger
        // `workspaceContains:<glob>` activation via `activate_for_workspace`.
        let current_roots: Vec<PathBuf> = window
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        let workspace_changed = {
            let state = self.window_state_mut(window);
            !state.ext_host.workspace_contains_checked
                || state.ext_host.last_workspace_roots != current_roots
        };
        if workspace_changed {
            {
                let state = self.window_state_mut(window);
                state.ext_host.last_workspace_roots = current_roots.clone();
                state.ext_host.workspace_contains_checked = true;
            }
            if let Some(bridge) = window.language_bridge.clone() {
                let ws_key = current_roots
                    .first()
                    .map(|p| workspace_storage_key(Some(p.as_path())));
                bridge.storage_manager.set_workspace_key(ws_key);
                bridge
                    .env_manager
                    .set_storage_roots(&bridge.storage_roots());
            }
            if !current_roots.is_empty() {
                self.trigger_workspace_contains_activation(window, &current_roots);
            }
        }

        // Startup "*" and "onStartupFinished" activations (per-window).
        let need_star = self
            .window_state_mut(window)
            .ext_host
            .dispatched_activation_events
            .insert("*".to_string());
        if need_star {
            self.trigger_activation_event(window, "*");
        }
        let need_startup_finished = self
            .window_state_mut(window)
            .ext_host
            .dispatched_activation_events
            .insert("onStartupFinished".to_string());
        if need_startup_finished {
            self.trigger_activation_event(window, "onStartupFinished");
        }

        // "onLanguage:<lang>" for open editors (per-window).
        let unseen_langs: Vec<String> = {
            let state = self.window_state_mut(window);
            let mut langs = Vec::new();
            for ed in window.view.editor_area.editors.values() {
                if let Some(d) = &ed.document {
                    let lang = d.read().language_id.clone();
                    let key = format!("onLanguage:{lang}");
                    if !state.ext_host.dispatched_activation_events.contains(&key)
                        && !langs.contains(&lang)
                    {
                        langs.push(lang);
                    }
                }
            }
            langs
        };
        for lang in unseen_langs {
            let event = format!("onLanguage:{lang}");
            if self
                .window_state_mut(window)
                .ext_host
                .dispatched_activation_events
                .insert(event.clone())
            {
                self.trigger_activation_event(window, &event);
            }
        }

        // All VS Code 1.74+ explicit & implicit activation events queued by WorkbenchWindow:
        // `onView:<id>`, `onUri`, `onWebviewPanel:<type>`, `onFileSystem:<scheme>`,
        // `onCustomEditor:<type>`, `onDebug*`, `onTaskType:<type>`, `onAuthenticationRequest:<id>`,
        // `onNotebook*`, `onTerminalProfile:<id>`.
        let pending_events = window.take_pending_activation_events();
        for ev in pending_events {
            self.window_state_mut(window)
                .ext_host
                .dispatched_activation_events
                .insert(ev.clone());
            self.trigger_activation_event(window, &ev);
            changed = true;
        }

        // "onCommand:<cmd>" from THIS window's isolated queued stub invocations — awaits activation
        // and automatically re-executes the JS command with its original arguments!
        let pending_cmds: Vec<(String, Option<Value>)> = {
            let state = self.window_state_mut(window);
            let mut q = state.ext_host.pending_command_activations.lock();
            if q.is_empty() {
                Vec::new()
            } else {
                std::mem::take(&mut *q)
            }
        };
        for (cmd, args) in pending_cmds {
            let event = format!("onCommand:{cmd}");
            self.window_state_mut(window)
                .ext_host
                .dispatched_activation_events
                .insert(event);
            self.trigger_command_activation_and_execute(window, &cmd, args);
            changed = true;
        }
        changed
    }

    fn spawn_ext_host(&mut self, window: &WorkbenchWindow) -> bool {
        if self.config.disable_extensions {
            return false;
        }
        {
            let state = self.window_state_mut(window);
            if state.ext_host.shutting_down || state.ext_host.spawn_failed_permanently {
                return false;
            }
        }
        if let Some(spawned) = self.spawn_remote_ext_host(window) {
            return spawned;
        }
        let Some(bridge) = window.language_bridge.as_ref().map(Arc::clone) else {
            return false;
        };

        let locale = window.localizer.locale();
        let l10n_bundle_path = resolve_l10n_bundle_path(&self.ext_loader.read(), &locale);
        let roots = bridge.storage_roots();
        let auto_restart_on_hang = window
            .config
            .get::<bool>("extensions.autoRestartOnHang")
            .unwrap_or(true);

        let mut ext_env: Vec<(String, String)> = Vec::new();
        if let Some(port) = self.config.inspect_brk_extensions {
            let mut node_opts = std::env::var("NODE_OPTIONS").unwrap_or_default();
            if !node_opts.is_empty() {
                node_opts.push(' ');
            }
            node_opts.push_str(&format!("--inspect-brk=127.0.0.1:{port}"));
            ext_env.push(("NODE_OPTIONS".to_string(), node_opts));
        } else if let Some(port) = self.config.inspect_extensions {
            let mut node_opts = std::env::var("NODE_OPTIONS").unwrap_or_default();
            if !node_opts.is_empty() {
                node_opts.push(' ');
            }
            node_opts.push_str(&format!("--inspect=127.0.0.1:{port}"));
            ext_env.push(("NODE_OPTIONS".to_string(), node_opts));
        }
        ext_env.push((
            "RUSTCODE_LOG_LEVEL".to_string(),
            format!("{:?}", self.config.log_level).to_ascii_lowercase(),
        ));
        if self.config.verbose {
            ext_env.push(("RUSTCODE_VERBOSE".to_string(), "1".to_string()));
        }
        if !self.config.log_specs.is_empty() {
            let serialized = self
                .config
                .log_specs
                .iter()
                .map(|s| match &s.target {
                    Some(t) => format!("{t}:{:?}", s.level).to_ascii_lowercase(),
                    None => format!("{:?}", s.level).to_ascii_lowercase(),
                })
                .collect::<Vec<_>>()
                .join(",");
            ext_env.push(("RUSTCODE_LOG_SPECS".to_string(), serialized));
        }

        let node_cfg = NodeExtHostConfig {
            node_binary: self.config.node_binary.clone(),
            entry_script: self.config.ext_host_entry.clone(),
            env: ext_env,
            wire_format: self.config.ext_host_wire_format,
            cwd: window
                .view
                .workspace
                .folders()
                .first()
                .map(|f| f.path.clone()),
            l10n_bundle_path,
            global_storage_root: roots.global_storage_root,
            workspace_storage_root: roots.workspace_storage_root,
            logs_root: roots.logs_root,
            auto_restart_on_hang,
            ..Default::default()
        };

        let base_wd = ExtHostWatchdog::default();
        let watchdog = ExtHostWatchdog::new(
            base_wd.heartbeat_interval(),
            base_wd.unresponsive_threshold(),
            self.config.max_ext_host_restarts as u32,
        )
        .with_auto_restart_enabled(auto_restart_on_hang)
        .with_backoff(
            self.config.ext_host_restart_backoff,
            self.config
                .ext_host_restart_backoff
                .saturating_mul(16)
                .max(Duration::from_secs(30)),
        );

        let mut supervisor = ExtHostSupervisor::new(Arc::clone(&bridge), node_cfg, watchdog);
        let _guard = self.runtime.handle().enter();
        match supervisor.start() {
            Ok(()) => {
                let pid = supervisor
                    .process()
                    .and_then(NodeExtHostProcess::pid)
                    .unwrap_or(0);
                let state = self.window_state_mut(window);
                state.ext_host.running_flag.store(true, Ordering::Release);
                state.ext_host.pid_cache.store(pid, Ordering::Release);
                state.ext_host.supervisor = Some(Arc::new(tokio::sync::Mutex::new(supervisor)));
                state.ext_host.bridge = Some(bridge);
                state.ext_host.last_healthy_at = Some(Instant::now());
                state.ext_host.last_supervisor_poll = Some(Instant::now());
                true
            }
            Err(err) => {
                eprintln!("Warning: could not start Node.js extension host: {err}");
                self.window_state_mut(window)
                    .ext_host
                    .spawn_failed_permanently = true;
                false
            }
        }
    }

    fn trigger_workspace_contains_activation(
        &mut self,
        window: &WorkbenchWindow,
        workspace_roots: &[PathBuf],
    ) {
        if self.config.disable_extensions || workspace_roots.is_empty() {
            return;
        }
        let Some(bridge) = window.language_bridge.as_ref().map(Arc::clone) else {
            return;
        };
        let is_trusted = window.is_workspace_trusted();
        let (matching_ids, any_withheld_by_trust): (Vec<(String, bool)>, bool) = {
            let loader = self.ext_loader.read();
            let all_matches = loader.extensions_for_workspace(workspace_roots);
            let mut withheld = false;
            let mut eligible = Vec::new();
            for ext in all_matches {
                let ext_id = ext.id();
                if bridge
                    .env_manager
                    .get_extension(&ext_id)
                    .is_some_and(|s| s.is_active)
                {
                    continue;
                }
                if !is_trusted && !ext.is_supported_in_untrusted_workspace() {
                    withheld = true;
                    continue;
                }
                eligible.push((ext_id, ext.manifest.main.is_some()));
            }
            (eligible, withheld)
        };

        if any_withheld_by_trust {
            let state = self.window_state_mut(window);
            if !state
                .deferred_trust_events
                .iter()
                .any(|e| e == "workspaceContains")
            {
                state.deferred_trust_events.push("workspaceContains".to_string());
            }
        }

        if matching_ids.is_empty() {
            return;
        }

        let needs_node = matching_ids.iter().any(|(_, has_main)| *has_main);
        let should_spawn = {
            let state = self.window_state_mut(window);
            needs_node && !state.ext_host.has_host() && state.ext_host.next_restart_at.is_none()
        };
        if should_spawn {
            let _ = self.spawn_ext_host(window);
        }

        let mut to_track = Vec::new();
        {
            let state = self.window_state_mut(window);
            for (ext_id, _) in &matching_ids {
                state.ext_host.activated_extension_ids.insert(ext_id.clone());
                if state
                    .ext_host
                    .activating_extension_ids
                    .lock()
                    .insert(ext_id.clone())
                {
                    to_track.push(ext_id.clone());
                }
            }
        }
        if to_track.is_empty() {
            return;
        }

        // Defense-in-depth: keep bridge trust state synced with window trust, and activate ONLY
        // the trust-filtered `to_track` IDs so untrusted extensions withheld in Restricted Mode
        // can never be activated alongside an untrusted-safe workspaceContains extension.
        bridge.set_workspace_trusted(is_trusted);
        let activating = Arc::clone(&self.window_state_mut(window).ext_host.activating_extension_ids);
        let wake = Arc::clone(&self.wake_callback);
        self.runtime.handle().spawn(async move {
            for id in &to_track {
                let _ = bridge
                    .activate_extension_for_event(id, Some("workspaceContains"))
                    .await;
            }
            {
                let mut guard = activating.lock();
                for id in &to_track {
                    guard.remove(id);
                }
            }
            if let Some(cb) = wake.lock().as_ref().cloned() {
                cb();
            }
        });
    }

    /// Trigger activation for all loaded extensions matching `event` (e.g. `"*"`,
    /// `"onStartupFinished"`, `"onLanguage:rust"`, `"onCommand:ext.hello"`, `"onView:..."`),
    /// without blocking the UI thread. Unsupported extensions in Restricted Mode are withheld
    /// until trust is granted.
    pub fn trigger_activation_event(&mut self, window: &WorkbenchWindow, event: &str) {
        if self.config.disable_extensions {
            return;
        }
        let is_trusted = window.is_workspace_trusted();
        let bridge_opt = window.language_bridge.clone();
        let (matching_ids, any_withheld_by_trust): (Vec<(String, bool)>, bool) = {
            let loader = self.ext_loader.read();
            let all_matches = loader.extensions_for_event(event);
            let mut withheld = false;
            let mut eligible = Vec::new();
            for ext in all_matches {
                let ext_id = ext.id();
                let ext_id_lower = ext_id.to_ascii_lowercase();
                if self.config.disabled_extensions.contains(&ext_id_lower) {
                    continue;
                }
                if let Some((ref local_ui, ref remote_ws)) = self.remote_extension_partition {
                    let is_remote_host = self.remote_ext_host_child.is_some();
                    if is_remote_host && local_ui.contains(&ext_id_lower) && !remote_ws.contains(&ext_id_lower) {
                        continue;
                    }
                    if !is_remote_host && remote_ws.contains(&ext_id_lower) && !local_ui.contains(&ext_id_lower) {
                        continue;
                    }
                }
                let already_active_in_window = bridge_opt
                    .as_ref()
                    .and_then(|b| b.env_manager.get_extension(&ext_id))
                    .is_some_and(|s| s.is_active);
                if already_active_in_window {
                    continue;
                }
                if !is_trusted && !ext.is_supported_in_untrusted_workspace() {
                    withheld = true;
                    continue;
                }
                eligible.push((ext_id, ext.manifest.main.is_some()));
            }
            (eligible, withheld)
        };

        if any_withheld_by_trust {
            let state = self.window_state_mut(window);
            if !state.deferred_trust_events.iter().any(|e| e == event) {
                state.deferred_trust_events.push(event.to_string());
            }
        }

        if matching_ids.is_empty() {
            return;
        }

        let needs_node = matching_ids.iter().any(|(_, has_main)| *has_main);
        let should_spawn = {
            let state = self.window_state_mut(window);
            needs_node && !state.ext_host.has_host() && state.ext_host.next_restart_at.is_none()
        };
        if should_spawn {
            let _ = self.spawn_ext_host(window);
        }

        for (ext_id, _) in matching_ids {
            self.window_state_mut(window)
                .ext_host
                .activated_extension_ids
                .insert(ext_id.clone());
            self.spawn_activate_extension(window, &ext_id, Some(event));
        }
    }

    fn trigger_command_activation_and_execute(
        &mut self,
        window: &WorkbenchWindow,
        cmd_id: &str,
        args: Option<Value>,
    ) {
        if self.config.disable_extensions {
            return;
        }
        let Some(bridge) = window.language_bridge.as_ref().map(Arc::clone) else {
            return;
        };
        let event = format!("onCommand:{cmd_id}");
        let is_trusted = window.is_workspace_trusted();
        let (matching_ids, any_withheld_by_trust): (Vec<(String, bool)>, bool) = {
            let loader = self.ext_loader.read();
            let all_matches = loader.extensions_for_event(&event);
            let mut withheld = false;
            let mut eligible = Vec::new();
            for ext in all_matches {
                let ext_id = ext.id();
                if bridge
                    .env_manager
                    .get_extension(&ext_id)
                    .is_some_and(|s| s.is_active)
                {
                    continue;
                }
                if !is_trusted && !ext.is_supported_in_untrusted_workspace() {
                    withheld = true;
                    continue;
                }
                eligible.push((ext_id, ext.manifest.main.is_some()));
            }
            (eligible, withheld)
        };

        if any_withheld_by_trust {
            let state = self.window_state_mut(window);
            if !state.deferred_trust_events.iter().any(|e| e == &event) {
                state.deferred_trust_events.push(event.clone());
            }
        }

        let needs_node = matching_ids.iter().any(|(_, has_main)| *has_main);
        let should_spawn = {
            let state = self.window_state_mut(window);
            needs_node && !state.ext_host.has_host() && state.ext_host.next_restart_at.is_none()
        };
        if should_spawn {
            let _ = self.spawn_ext_host(window);
        }

        let ids: Vec<String> = matching_ids.into_iter().map(|(id, _)| id).collect();
        {
            let state = self.window_state_mut(window);
            for ext_id in &ids {
                state.ext_host.activated_extension_ids.insert(ext_id.clone());
                state.ext_host.activating_extension_ids.lock().insert(ext_id.clone());
            }
        }

        let arg_vec: Vec<Value> = match args {
            Some(Value::Array(arr)) => arr,
            Some(Value::Null) | None => Vec::new(),
            Some(other) => vec![other],
        };
        let cmd_owned = cmd_id.to_string();
        let activating = Arc::clone(&self.window_state_mut(window).ext_host.activating_extension_ids);
        let wake = Arc::clone(&self.wake_callback);
        self.runtime.handle().spawn(async move {
            for ext_id in &ids {
                let _ = bridge
                    .activate_extension_for_event(ext_id, Some(&event))
                    .await;
                activating.lock().remove(ext_id);
            }
            if bridge.rpc_bridge.has_active_transport() {
                bridge.rpc_bridge.sync_incoming_notifications().await;
            }
            if bridge.is_js_command(&cmd_owned) {
                let _ = bridge.request_execute_command(&cmd_owned, arg_vec).await;
            }
            if let Some(cb) = wake.lock().as_ref().cloned() {
                cb();
            }
        });
    }

    fn spawn_activate_extension(
        &mut self,
        window: &WorkbenchWindow,
        ext_id: &str,
        activation_event: Option<&str>,
    ) {
        let Some(bridge) = window.language_bridge.as_ref().map(Arc::clone) else {
            return;
        };
        let activating = Arc::clone(&self.window_state_mut(window).ext_host.activating_extension_ids);
        if !activating.lock().insert(ext_id.to_string()) {
            return;
        }

        let id = ext_id.to_string();
        let ev_owned = activation_event.map(ToString::to_string);
        let wake = Arc::clone(&self.wake_callback);
        self.runtime.handle().spawn(async move {
            let _ = bridge
                .activate_extension_for_event(&id, ev_owned.as_deref())
                .await;
            activating.lock().remove(&id);
            if let Some(cb) = wake.lock().as_ref().cloned() {
                cb();
            }
        });
    }

    /// Keep the saved tab list current while the window runs, so a crash restores it too.
    /// Writes at most once a second, and only when something changed.
    fn save_session_for_recovery(&mut self, window: &WorkbenchWindow) {
        const MIN_INTERVAL: Duration = Duration::from_secs(1);
        let state = self.window_state_mut(window);
        if state
            .last_session_save_at
            .is_some_and(|at| at.elapsed() < MIN_INTERVAL)
        {
            return;
        }
        let last = state.last_saved_session.take();
        let saved = save_workbench_session_if_changed(window, last.as_ref());
        let state = self.window_state_mut(window);
        state.last_saved_session = saved.or(last);
        state.last_session_save_at = Some(Instant::now());
    }

    /// Gracefully shut down watchers, deactivate extensions, and stop all per-window child
    /// processes synchronously.
    pub fn shutdown(&mut self, window: &mut WorkbenchWindow) {
        let _ = self.flush_pending_settings_writes(window);
        finalize_window_hot_exit(window, true);
        let _ = save_workbench_state(window);
        crate::crash_recovery::clear_panic_hook_target();
        let drained: Vec<PerWindowRuntimeState> =
            self.window_states.drain().map(|(_, s)| s).collect();
        for mut state in drained {
            self.shutdown_ext_host_state_sync(&mut state, "shutdown");
            state.dispose();
        }
        self.close_remote(window);
    }

    /// Gracefully shut down watchers, deactivate extensions, and stop all per-window child
    /// processes from an async context.
    pub async fn shutdown_async(&mut self, window: &mut WorkbenchWindow) {
        let _ = self.flush_pending_settings_writes(window);
        let _ = save_workbench_state(window);
        let drained: Vec<PerWindowRuntimeState> =
            self.window_states.drain().map(|(_, s)| s).collect();
        for mut state in drained {
            Self::shutdown_ext_host_state_async(&mut state, "shutdown").await;
            state.dispose();
        }
        self.close_remote(window);
    }
}

fn noop_waker() -> Waker {
    const VTABLE: RawWakerVTable = RawWakerVTable::new(
        |ptr| RawWaker::new(ptr, &VTABLE),
        |_| {},
        |_| {},
        |_| {},
    );
    // SAFETY: No-op vtable with null data pointer never dereferences `ptr`.
    unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) }
}

fn push_warning_notification(window: &mut WorkbenchWindow, message: impl Into<String>) {
    let msg = message.into();
    if let Some(bridge) = window.language_bridge.clone() {
        let payload = serde_json::json!({ "message": msg });
        let mut fut = Box::pin(
            bridge
                .window_manager
                .handle_rpc_call("window.showWarningMessage", &payload),
        );
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);
        let _ = Pin::as_mut(&mut fut).poll(&mut cx);
        window.sync_window_manager();
    } else {
        let state = rustcode_ext_host::window::ExtNotificationState {
            id: format!("runtime_warn_{}", uuid_like_counter()),
            severity: NotificationSeverity::Warning,
            message: msg,
            detail: None,
            modal: false,
            items: Vec::new(),
            selected_action: None,
            dismissed: false,
            resolved: false,
        };
        let mut current = window.view.notifications.notifications();
        current.push(state);
        window.view.notifications.sync_notifications(&current);
    }
}

fn uuid_like_counter() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::parse_cli_args;
    use crate::cli::CliAction;
    use rustcode_platform::configuration::ConfigurationTarget;
    use serde_json::json;

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let unique = format!(
                "{}_{}_{}",
                prefix,
                std::process::id(),
                uuid_like_counter()
            );
            let path = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn test_disk_config_keybindings_themes_and_extension_discovery() {
        let tmp = TempDirGuard::new("rustcode_runtime_disk");
        let user_data = tmp.path.join("user-data");
        let custom_exts = tmp.path.join("custom-exts");
        let workspace = tmp.path.join("workspace");
        let ws_vscode = workspace.join(".vscode");
        let ws_exts = ws_vscode.join("extensions");
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(custom_exts.join("theme-ext")).unwrap();
        std::fs::create_dir_all(ws_exts.join("ws-ext")).unwrap();

        // User settings.json (JSONC with comment & trailing comma)
        std::fs::write(
            user_data.join("settings.json"),
            r#"{
                // User preference
                "editor.fontSize": 18,
                "workbench.colorTheme": "Default Light+",
            }"#,
        )
        .unwrap();

        // Workspace .vscode/settings.json overrides user
        std::fs::write(
            ws_vscode.join("settings.json"),
            r#"{ "editor.tabSize": 2 }"#,
        )
        .unwrap();

        // User keybindings.json
        std::fs::write(
            user_data.join("keybindings.json"),
            r#"[{ "key": "ctrl+alt+u", "command": "demo.userCmd" }]"#,
        )
        .unwrap();

        // User extension with custom theme
        std::fs::write(
            custom_exts.join("theme-ext").join("package.json"),
            r#"{
                "name": "theme-ext",
                "publisher": "TestPub",
                "version": "1.0.0",
                "contributes": {
                    "themes": [
                        { "label": "Custom Dusk", "uiTheme": "vs-dark", "path": "./dusk.json" }
                    ]
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            custom_exts.join("theme-ext").join("dusk.json"),
            r##"{ "name": "Custom Dusk", "type": "dark", "colors": { "editor.background": "#121314" } }"##,
        )
        .unwrap();

        // Workspace extension
        std::fs::write(
            ws_exts.join("ws-ext").join("package.json"),
            r#"{ "name": "ws-ext", "publisher": "WsPub", "version": "0.1.0" }"#,
        )
        .unwrap();

        let opts = match parse_cli_args([
            "--user-data-dir",
            user_data.to_str().unwrap(),
            "--extensions-dir",
            custom_exts.to_str().unwrap(),
            workspace.to_str().unwrap(),
        ])
        .unwrap()
        {
            CliAction::Run(o) => o,
            other => panic!("unexpected cli action: {other:?}"),
        };

        let app = bootstrap_app(&opts, false).unwrap();
        assert_eq!(app.app_paths.user_data_dir, strip_windows_verbatim_prefix(user_data.clone()));
        assert_eq!(app.app_paths.extensions_dir, strip_windows_verbatim_prefix(custom_exts.clone()));
        assert_eq!(app.context.config.get::<u32>("editor.fontSize"), Some(18));
        assert_eq!(app.context.config.get::<usize>("editor.tabSize"), Some(2));
        assert_eq!(app.window.theme.current().kind, rustcode_platform::ThemeKind::Light);
        assert!(app.window.theme.get_theme("Custom Dusk").is_some());
        assert_eq!(
            app.context
                .keybindings
                .lookup_keybinding("demo.userCmd")
                .as_deref(),
            Some("Ctrl+Alt+U")
        );
        assert_eq!(app.context.ext_loader.loaded_extensions().len(), 2);

        // --disable-extensions skips scanning both user and workspace extension dirs
        let disabled_opts = match parse_cli_args([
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
            other => panic!("unexpected cli action: {other:?}"),
        };
        let disabled_app = bootstrap_app(&disabled_opts, false).unwrap();
        assert!(disabled_app.context.ext_loader.loaded_extensions().is_empty());
    }

    #[test]
    fn test_cli_open_paths_and_goto_cursor_positioning() {
        let tmp = TempDirGuard::new("rustcode_runtime_goto");
        let file_path = tmp.path.join("sample.rs");
        std::fs::write(&file_path, "line one\nline two here\nline three\n").unwrap();

        let goto_spec = format!("{}:2:6", file_path.display());
        let opts = match parse_cli_args(["--headless", "--goto", &goto_spec]).unwrap() {
            CliAction::Run(o) => o,
            other => panic!("unexpected cli action: {other:?}"),
        };

        let mut app = bootstrap_app(&opts, false).unwrap();
        let active_editor = app
            .window
            .view
            .editor_area
            .active_editor()
            .expect("goto should open file tab");
        assert_eq!(active_editor.primary_position(), Position::new(1, 5));

        // Non-existent file opens gracefully as empty buffer without panicking
        let missing = tmp.path.join("does_not_exist.rs");
        let missing_opts = match parse_cli_args(["--headless", missing.to_str().unwrap()]).unwrap()
        {
            CliAction::Run(o) => o,
            other => panic!("unexpected cli action: {other:?}"),
        };
        let app_missing = bootstrap_app(&missing_opts, false).unwrap();
        assert_eq!(
            app_missing
                .window
                .view
                .editor_area
                .model
                .current_group_ref()
                .tabs
                .len(),
            1
        );
        app.runtime_loop.shutdown(&mut app.window);
    }

    #[test]
    fn test_restore_keeps_configured_theme_over_saved_session_theme() {
        let tmp = TempDirGuard::new("rustcode_runtime_restore_theme");
        let ws = tmp.path.join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        let ctx = RustCodeContext::new();
        {
            // An older build saved Dark+ as the session theme with no theme in settings.
            let mut win = ctx.create_window().with_storage_backend(Arc::clone(&storage));
            win.open_workspace(&ws);
            let _ = win.theme.set_theme_by_name("Default Dark+");
            save_workbench_state(&win).unwrap();
        }
        let mut restored = ctx.create_window().with_storage_backend(Arc::clone(&storage));
        restored.open_workspace(&ws);
        assert!(restore_workbench_state(&mut restored, Some(&ws)).unwrap());
        assert_eq!(restored.theme.current().name, "Dark 2026");
        assert_eq!(
            restored.theme_styles().statusbar_bg,
            rustcode_platform::render::Rgba::from_hex("#191A1B").unwrap()
        );
    }

    #[test]
    fn test_workspace_state_persistence_and_restore_roundtrip() {
        let tmp = TempDirGuard::new("rustcode_runtime_persist");
        let ws = tmp.path.join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let f1 = ws.join("a.rs");
        let f2 = ws.join("b.rs");
        std::fs::write(&f1, "fn a() {\n    let x = 1;\n}\n").unwrap();
        std::fs::write(&f2, "fn b() {\n    let y = 2;\n}\n").unwrap();

        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        let mut ctx = RustCodeContext::new();
        let _ = ctx.theme.register_builtin_themes(None);

        {
            let mut win = ctx.create_window().with_storage_backend(Arc::clone(&storage));
            win.open_workspace(&ws);
            win.open_path(&f1, false);
            win.open_path(&f2, false);
            if let Some(ed) = win.view.editor_area.active_editor_mut() {
                ed.set_primary_position(Position::new(1, 4));
                ed.scroll_top = 24.0;
            }
            win.view.layout.mutate(|l| {
                l.sidebar_visible = false;
                l.panel_visible = true;
                l.secondary_sidebar_visible = true;
                l.secondary_sidebar_width = 275.0;
                l.set_panel_position(rustcode_workbench::layout::PanelPosition::Right);
                l.panel_width = 340.0;
                l.title_bar_visible = true;
                l.zoom_in();
            });
            // The theme picker writes `workbench.colorTheme`, which the restored window follows.
            win.config
                .update(
                    "workbench.colorTheme",
                    serde_json::json!("Default Light+"),
                    rustcode_platform::configuration::ConfigurationTarget::User,
                )
                .unwrap();
            win.sync_configuration();
            assert_eq!(win.theme.current().kind, rustcode_platform::ThemeKind::Light);
            save_workbench_state(&win).unwrap();
        }

        // Restore into a fresh window backed by the same storage
        let mut restored_win = ctx.create_window().with_storage_backend(Arc::clone(&storage));
        restored_win.open_workspace(&ws);
        assert!(restore_workbench_state(&mut restored_win, Some(&ws)).unwrap());
        assert!(!restored_win.view.layout.sidebar_visible);
        assert!(restored_win.view.layout.panel_visible);
        assert!(restored_win.view.layout.secondary_sidebar_visible);
        assert_eq!(restored_win.view.layout.secondary_sidebar_width, 275.0);
        assert_eq!(
            restored_win.view.layout.panel_position,
            rustcode_workbench::layout::PanelPosition::Right
        );
        assert_eq!(restored_win.view.layout.panel_width, 340.0);
        assert!(restored_win.view.layout.title_bar_visible);
        assert_eq!(restored_win.view.layout.zoom_level, 1.0);
        assert_eq!(
            restored_win.theme.current().kind,
            rustcode_platform::ThemeKind::Light
        );
        assert_eq!(
            restored_win
                .view
                .editor_area
                .model
                .current_group_ref()
                .tabs
                .len(),
            2
        );
        let active = restored_win.view.editor_area.active_editor().unwrap();
        assert_eq!(active.primary_position(), Position::new(1, 4));
        assert_eq!(active.scroll_top, 24.0);
        assert_eq!(storage.recent_workspaces().unwrap().len(), 1);
    }

    #[test]
    fn test_unsaved_untitled_returns_to_its_group_and_active_tab_is_restored_last() {
        use rustcode_workbench::editor_area::SplitDirection;
        let tmp = TempDirGuard::new("rustcode_runtime_session_untitled");
        let ws = tmp.path.join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let order = ws.join("order.json");
        let main = ws.join("main.rs");
        std::fs::write(&order, "{}\n").unwrap();
        std::fs::write(&main, "fn main() {}\n").unwrap();
        let backups_root = tmp.path.join("Backups");

        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        let ctx = RustCodeContext::new();
        let untitled_uri;
        {
            let service = Arc::new(BackupService::new(backups_root.clone(), Some(&ws)));
            let mut win = ctx
                .create_window()
                .with_storage_backend(Arc::clone(&storage))
                .with_backup_service(service);
            win.open_workspace(&ws);
            win.open_path(&order, false);
            untitled_uri = win.new_untitled_file();
            if let Some(ed) = win.view.editor_area.active_editor_mut() {
                ed.insert_text("draft");
            }
            win.view.editor_area.sync_dirty_states();
            win.sync_document_lifecycle();
            let left = win.view.editor_area.model.active_group_id();
            win.view
                .editor_area
                .model
                .split_active_group(SplitDirection::Horizontal);
            win.view.editor_area.model.current_group().tabs.clear();
            win.view.editor_area.model.current_group().active_tab_index = None;
            win.open_path(&main, false);
            // Back to the left group, on order.json.
            win.view.editor_area.model.focus_group(left);
            win.view.editor_area.model.current_group().select_single_tab(0);
            win.view.editor_area.sync_editor_focus();
            assert!(win.flush_backups() >= 1);
            save_workbench_state(&win).unwrap();
        }

        let service = Arc::new(BackupService::new(backups_root, Some(&ws)));
        let mut win = ctx
            .create_window()
            .with_storage_backend(Arc::clone(&storage))
            .with_backup_service(service);
        win.open_workspace(&ws);
        assert!(restore_workbench_state(&mut win, Some(&ws)).unwrap());
        assert_eq!(win.restore_workspace_backups(), 1);

        let area = &win.view.editor_area.model;
        assert_eq!(area.groups.len(), 2);
        let order_uri = rustcode_platform::path_to_file_uri(&order);
        let main_uri = rustcode_platform::path_to_file_uri(&main);
        let active = area.current_group_ref();
        let uris: Vec<&str> = active.tabs.iter().map(|t| t.uri.as_str()).collect();
        assert_eq!(uris, vec![order_uri.as_str(), untitled_uri.as_str()]);
        assert_eq!(active.active_tab().map(|t| t.uri.as_str()), Some(order_uri.as_str()));
        let other = area
            .groups
            .iter()
            .find(|g| g.id != area.active_group_id())
            .unwrap();
        let other_uris: Vec<&str> = other.tabs.iter().map(|t| t.uri.as_str()).collect();
        assert_eq!(other_uris, vec![main_uri.as_str()]);
        assert!(win
            .view
            .editor_area
            .any_editor_for_uri(&untitled_uri)
            .is_some_and(|ed| ed.text() == "draft"));
    }

    #[test]
    fn test_plain_start_reopens_last_folder_with_saved_tabs_after_crash() {
        let tmp = TempDirGuard::new("rustcode_runtime_session_reopen");
        let ws = tmp.path.join("proj");
        let src = ws.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let f1 = src.join("a.rs");
        let f2 = ws.join("b.rs");
        std::fs::write(&f1, "fn a() {\n    let x = 1;\n}\n").unwrap();
        std::fs::write(&f2, "fn b() {}\n").unwrap();

        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        let ctx = RustCodeContext::new();
        {
            let mut win = ctx.create_window().with_storage_backend(Arc::clone(&storage));
            win.open_workspace(&ws);
            win.view.explorer.model.toggle_expanded(&src);
            win.open_path(&f1, false);
            win.open_path(&f2, false);
            win.open_path(&f1, false);
            if let Some(ed) = win.view.editor_area.active_editor_mut() {
                ed.set_primary_position(Position::new(1, 4));
            }
            // Written while running; the window is never closed, as in a crash.
            let saved = save_workbench_session_if_changed(&win, None);
            assert!(saved.is_some());
            assert!(save_workbench_session_if_changed(&win, saved.as_ref()).is_none());
        }

        let mut win = ctx.create_window().with_storage_backend(Arc::clone(&storage));
        apply_paths_and_goto(&mut win, &[], &[], true, true);
        let folders = win.view.workspace.folders();
        assert_eq!(folders.len(), 1);
        assert!(rustcode_platform::paths_equivalent(&folders[0].path, &ws));
        let group = win.view.editor_area.model.current_group_ref();
        let titles: Vec<&str> = group.tabs.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, vec!["a.rs", "b.rs"]);
        let active = group.active_tab_index.and_then(|i| group.tabs.get(i)).unwrap();
        assert_eq!(active.title, "a.rs");
        assert!(win.view.explorer.model.expanded_paths.contains(&src));
        let editor = win.view.editor_area.active_editor().unwrap();
        assert_eq!(editor.primary_position(), Position::new(1, 4));
    }

    #[tokio::test]
    async fn test_runtime_loop_fs_watcher_and_auto_save() {
        let tmp = TempDirGuard::new("rustcode_runtime_loop");
        let ws = tmp.path.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let clean_file = ws.join("clean.rs");
        let dirty_file = ws.join("dirty.rs");
        std::fs::write(&clean_file, "v1\n").unwrap();
        std::fs::write(&dirty_file, "initial dirty\n").unwrap();

        let ctx = RustCodeContext::new();
        ctx.config
            .update("files.autoSave", json!("afterDelay"), ConfigurationTarget::Workspace)
            .unwrap();
        ctx.config
            .update("files.autoSaveDelay", json!(30), ConfigurationTarget::Workspace)
            .unwrap();

        let mut win = ctx.create_window();
        win.open_workspace(&ws);
        win.open_path(&clean_file, false);
        win.open_path(&dirty_file, false);

        let mut rt_loop = RuntimeLoop::new(RuntimeLoopConfig {
            disable_extensions: true,
            ..Default::default()
        })
        .unwrap();
        rt_loop.tick(&mut win);

        // Modify clean file on disk and wait briefly for OS watcher event
        std::fs::write(&clean_file, "v2 from disk\n").unwrap();
        // Also edit dirty_file in editor
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.insert_text("// unsaved\n");
        }

        let reload_deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < reload_deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
            rt_loop.tick(&mut win);
            let clean_uri = win
                .view
                .editor_area
                .find_open_tab_uri_for_path(&clean_file)
                .unwrap();
            let clean_text = win
                .view
                .editor_area
                .any_editor_for_uri(&clean_uri)
                .unwrap()
                .text();
            let dirty_flushed = std::fs::read_to_string(&dirty_file)
                .is_ok_and(|s| s.contains("// unsaved"));
            if clean_text == "v2 from disk\n" && dirty_flushed {
                break;
            }
        }

        let clean_uri = win
            .view
            .editor_area
            .find_open_tab_uri_for_path(&clean_file)
            .unwrap();
        assert_eq!(
            win.view
                .editor_area
                .any_editor_for_uri(&clean_uri)
                .unwrap()
                .text(),
            "v2 from disk\n"
        );

        // Auto-save should have flushed dirty_file to disk after 30ms delay
        let disk_dirty = std::fs::read_to_string(&dirty_file).unwrap();
        assert!(
            disk_dirty.contains("// unsaved"),
            "expected auto-save to flush dirty edits to disk, got: {disk_dirty:?}"
        );

        // Now mark dirty_file dirty again without waiting for auto-save, modify externally -> conflict notification
        win.config
            .update("files.autoSave", json!("off"), ConfigurationTarget::Workspace)
            .unwrap();
        rt_loop.tick(&mut win);
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.insert_text("// local unsaved");
        }
        std::fs::write(&dirty_file, "external conflict\n").unwrap();
        let conflict_deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < conflict_deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
            rt_loop.tick(&mut win);
            if !win.view.notifications.is_empty() {
                break;
            }
        }
        assert!(
            !win.view.notifications.is_empty(),
            "expected dirty file disk modification to surface conflict notification"
        );
        let dirty_uri = win
            .view
            .editor_area
            .find_open_tab_uri_for_path(&dirty_file)
            .unwrap();
        assert!(
            win.view
                .editor_area
                .any_editor_for_uri(&dirty_uri)
                .unwrap()
                .text()
                .contains("// local unsaved"),
            "dirty buffer must be preserved on conflict"
        );

        rt_loop.shutdown_async(&mut win).await;
    }

    #[tokio::test]
    async fn test_runtime_loop_ext_host_auto_activation_and_crash_recovery() {
        let tmp = TempDirGuard::new("rustcode_runtime_ext_host");
        let ext_dir = tmp.path.join("lang-ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            r#"{
                "name": "lang-ext",
                "publisher": "TestPub",
                "version": "1.0.0",
                "main": "./ext.js",
                "activationEvents": ["onLanguage:rust", "onCommand:langExt.ping"]
            }"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("ext.js"),
            r#"
const vscode = require('vscode');
exports.activate = (context) => {
    context.subscriptions.push(
        vscode.commands.registerCommand('langExt.ping', () => ({ pong: true }))
    );
    return { ready: true };
};
"#,
        )
        .unwrap();

        let mut ctx = RustCodeContext::new();
        ctx.ext_loader.load_from_dir(&ext_dir).unwrap();
        let shared_loader = Arc::new(RwLock::new(ctx.ext_loader.clone()));
        ctx.language_bridge
            .set_extension_loader(Arc::clone(&shared_loader));

        let mut win = ctx.create_window();
        let rs_file = tmp.path.join("demo.rs");
        std::fs::write(&rs_file, "fn main() {}\n").unwrap();

        let mut rt_loop = RuntimeLoop::new_with_shared_loader(
            RuntimeLoopConfig {
                disable_extensions: false,
                ext_host_restart_backoff: Duration::from_millis(50),
                ..Default::default()
            },
            Arc::clone(&shared_loader),
        )
        .unwrap();

        // Opening a .rs file triggers onLanguage:rust activation
        win.open_path(&rs_file, false);
        rt_loop.tick(&mut win);

        // Wait up to 3s for Node ext host spawn & activation (if node is available)
        if rt_loop.is_ext_host_running() {
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                rt_loop.tick(&mut win);
                if shared_loader.read().is_activated("TestPub.lang-ext") {
                    break;
                }
            }
            assert!(shared_loader.read().is_activated("TestPub.lang-ext"));

            // Simulate unexpected crash of the supervised Node.js extension host process;
            // `ExtHostSupervisor::poll_and_recover` detects `!proc.is_running()`, waits backoff,
            // respawns, and re-hydrates previously active extensions.
            if let Some(sup) = rt_loop
                .window_state(&win)
                .and_then(|s| s.ext_host.supervisor.clone())
            {
                let mut guard = sup.lock().await;
                if let Some(proc) = guard.process_mut() {
                    let _ = proc.force_kill().await;
                }
            }
            for _ in 0..80 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                rt_loop.tick(&mut win);
                if rt_loop.ext_host_restart_count_for_window(&win) >= 1
                    && rt_loop.is_ext_host_running_for_window(&win)
                    && shared_loader.read().is_activated("TestPub.lang-ext")
                {
                    break;
                }
            }
            assert!(rt_loop.ext_host_restart_count_for_window(&win) >= 1);
            assert!(shared_loader.read().is_activated("TestPub.lang-ext"));
        }

        rt_loop.shutdown_async(&mut win).await;
    }

    #[test]
    fn test_load_extension_themes_rejects_path_traversal() {
        let tmp = TempDirGuard::new("rustcode_theme_traversal");
        let ext_dir = tmp.path.join("ext");
        let themes_dir = ext_dir.join("themes");
        std::fs::create_dir_all(&themes_dir).unwrap();
        std::fs::write(
            tmp.path.join("outside-theme.json"),
            r#"{ "name": "Escaped Theme", "type": "dark", "colors": {} }"#,
        )
        .unwrap();
        std::fs::write(
            themes_dir.join("inside-theme.json"),
            r#"{ "name": "Contained Theme", "type": "dark", "colors": {} }"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            r#"{
                "name": "theme-traversal",
                "publisher": "TestPub",
                "version": "1.0.0",
                "contributes": {
                    "themes": [
                        { "label": "Escaped Label", "uiTheme": "vs-dark", "path": "../outside-theme.json" },
                        { "label": "Contained Label", "uiTheme": "vs-dark", "path": "./themes/inside-theme.json" }
                    ]
                }
            }"#,
        )
        .unwrap();

        let mut loader = ExtensionLoader::new();
        loader.load_from_dir(&ext_dir).unwrap();
        let mut themes = ThemeService::new();
        load_extension_themes(&mut themes, &loader);

        assert!(themes.get_theme("Escaped Theme").is_none());
        assert!(themes.get_theme("Escaped Label").is_none());
        assert!(themes.get_theme("Contained Theme").is_some());
        assert!(themes.get_theme("Contained Label").is_some());
        assert!(resolve_contained_extension_path(&ext_dir, "..\\outside-theme.json").is_none());
        assert!(resolve_contained_extension_path(&ext_dir, "themes\\..\\..\\outside-theme.json").is_none());
        assert!(resolve_contained_extension_path(&ext_dir, "C:\\outside-theme.json").is_none());
        assert!(resolve_contained_extension_path(&ext_dir, "/etc/passwd").is_none());
    }

    #[test]
    fn test_load_extension_snippets_and_language_configs_with_traversal_guard() {
        let tmp = TempDirGuard::new("rustcode_m2_ext_contribs");
        let ext_dir = tmp.path.join("ext");
        std::fs::create_dir_all(ext_dir.join("snippets")).unwrap();
        std::fs::write(
            tmp.path.join("escaped.json"),
            r#"{ "Bad": { "prefix": "bad", "body": "bad" } }"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("snippets/rust.json"),
            r#"{ "Print": { "prefix": "pr", "body": "println!(\"$1\");$0" } }"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("language-configuration.json"),
            r###"{ "comments": { "lineComment": "##" }, "surroundingPairs": [["(", ")"]] }"###,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            r#"{
                "name": "m2-lang-ext",
                "publisher": "TestPub",
                "version": "1.0.0",
                "contributes": {
                    "languages": [{ "id": "customlang", "configuration": "./language-configuration.json" }],
                    "snippets": [
                        { "language": "customlang", "path": "./snippets/rust.json" },
                        { "language": "customlang", "path": "../escaped.json" }
                    ]
                }
            }"#,
        )
        .unwrap();

        let mut loader = ExtensionLoader::new();
        loader.load_from_dir(&ext_dir).unwrap();

        let mut snip_reg = rustcode_editor::SnippetRegistry::new();
        load_extension_snippets(&mut snip_reg, &loader);
        assert_eq!(snip_reg.snippets_for_language("customlang").len(), 1);
        assert_eq!(snip_reg.snippets_for_language("customlang")[0].prefixes, vec!["pr"]);

        let mut lc_reg = rustcode_editor::LanguageConfigurationRegistry::new();
        load_extension_language_configs(&mut lc_reg, &loader);
        let loaded_lc = lc_reg.get("customlang").unwrap();
        assert_eq!(loaded_lc.comments.line_comment.as_deref(), Some("##"));
    }

    #[test]
    fn test_bootstrap_locale_precedence_and_german_language_pack_discovery() {
        let dir = std::env::temp_dir().join(format!("rustcode_boot_i18n_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let user_data = dir.join("userdata");
        let ext_dir = dir.join("extensions");
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();

        // argv.json specifies "de"
        std::fs::write(user_data.join("argv.json"), r#"{ "locale": "de" }"#).unwrap();

        let opts = CliOptions {
            user_data_dir: Some(user_data.clone()),
            extensions_dir: Some(ext_dir.clone()),
            disable_extensions: true,
            ..CliOptions::default()
        };
        let app = bootstrap_app(&opts, false).unwrap();
        assert_eq!(app.context.localizer.locale(), "de");
        assert!(app
            .context
            .localizer
            .available_language_packs()
            .iter()
            .any(|p| p.language_id == "de"));
        assert_eq!(app.window.localizer.t("menuBar.file", "File"), "Datei");
        assert_eq!(app.window.localizer.t("explorer.title", "EXPLORER"), "DATEI-EXPLORER");

        // CLI --locale overrides argv.json ("en")
        let cli_override = CliOptions {
            locale: Some("en".to_string()),
            ..opts
        };
        let app_en = bootstrap_app(&cli_override, false).unwrap();
        assert_eq!(app_en.context.localizer.locale(), "en");
        assert_eq!(app_en.window.localizer.t("menuBar.file", "File"), "File");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_untrusted_extension_blocked_in_restricted_mode_and_activates_on_grant_without_reload() {
        let tmp = TempDirGuard::new("rustcode_rt_trust_reactivate");
        let ws_dir = tmp.path.join("untrusted_ws");
        let ext_dir = tmp.path.join("restricted-ext");
        std::fs::create_dir_all(&ws_dir).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            r#"{
                "name": "untrusted-blocked",
                "publisher": "TestPub",
                "version": "1.0.0",
                "main": "./ext.js",
                "activationEvents": ["*"],
                "capabilities": { "untrustedWorkspaces": { "supported": false } }
            }"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("ext.js"),
            "exports.activate = () => ({ trustedOk: true });\n",
        )
        .unwrap();

        let mut ctx = RustCodeContext::new();
        ctx.ext_loader.load_from_dir(&ext_dir).unwrap();
        let shared_loader = Arc::new(RwLock::new(ctx.ext_loader.clone()));
        ctx.language_bridge
            .set_extension_loader(Arc::clone(&shared_loader));

        let mut win = ctx
            .create_window()
            .with_trust_service(rustcode_platform::trust::WorkspaceTrustService::in_memory());
        win.open_workspace(&ws_dir);
        win.sync_extension_trust_state(&shared_loader.read());
        assert!(!win.is_workspace_trusted());
        assert!(win
            .view
            .extensions_view
            .is_extension_disabled_by_trust("TestPub.untrusted-blocked"));

        let mut rt_loop = RuntimeLoop::new_with_shared_loader(
            RuntimeLoopConfig {
                disable_extensions: false,
                ..Default::default()
            },
            Arc::clone(&shared_loader),
        )
        .unwrap();

        // First tick in Restricted Mode must NOT activate the unsupported extension
        rt_loop.tick(&mut win);
        assert!(!shared_loader.read().is_activated("TestPub.untrusted-blocked"));

        // Grant trust -> next tick activates immediately without window reload!
        win.grant_workspace_trust().unwrap();
        assert!(!win
            .view
            .extensions_view
            .is_extension_disabled_by_trust("TestPub.untrusted-blocked"));
        rt_loop.tick(&mut win);
        if rt_loop.is_ext_host_running() {
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                rt_loop.tick(&mut win);
                if shared_loader.read().is_activated("TestPub.untrusted-blocked") {
                    break;
                }
            }
            assert!(shared_loader.read().is_activated("TestPub.untrusted-blocked"));
        }
    }

    #[test]
    fn test_bootstrap_hot_exit_modes_and_crash_recovery_restart() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_rt_crash_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let user_data = tmp.join("user-data");
        let ext_dir = tmp.join("extensions");
        let ws = tmp.join("workspace");
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let file_a = ws.join("a.rs");
        std::fs::write(&file_a, "fn a() {}\n").unwrap();

        let opts = CliOptions {
            paths: vec![ws.clone()],
            user_data_dir: Some(user_data.clone()),
            extensions_dir: Some(ext_dir.clone()),
            disable_extensions: true,
            ..CliOptions::default()
        };

        // 1. Hot exit onExit preserves dirty edits across shutdown -> restart
        {
            let mut app = bootstrap_app(&opts, false).unwrap();
            assert!(app.window.open_path(&file_a, false));
            if let Some(ed) = app.window.view.editor_area.active_editor_mut() {
                ed.insert_text("// unsaved\n");
            }
            app.window.view.editor_area.sync_dirty_states();
            app.window.sync_document_lifecycle();
            app.runtime_loop.shutdown(&mut app.window);
        }

        {
            let mut app2 = bootstrap_app(&opts, false).unwrap();
            let uri_a = path_to_file_uri(&file_a);
            let ed = app2.window.view.editor_area.any_editor_for_uri(&uri_a).unwrap();
            assert!(ed.is_dirty());
            assert_eq!(ed.text(), "// unsaved\nfn a() {}\n");

            // 2. Setting files.hotExit = "off" clears backups on clean shutdown
            app2.window
                .config
                .update("files.hotExit", json!("off"), ConfigurationTarget::User)
                .unwrap();
            app2.runtime_loop.shutdown(&mut app2.window);
        }

        {
            let mut app3 = bootstrap_app(&opts, false).unwrap();
            let uri_a = path_to_file_uri(&file_a);
            if let Some(ed) = app3.window.view.editor_area.any_editor_for_uri(&uri_a) {
                assert!(!ed.is_dirty());
                assert_eq!(ed.text(), "fn a() {}\n");
            }

            // 3. Simulated panic with untitled dirty buffer -> next startup shows crash toast & restores buffer
            let untitled_uri = app3.window.new_untitled_file();
            if let Some(ed) = app3.window.view.editor_area.active_editor_mut() {
                ed.insert_text("lost-before-crash");
            }
            app3.window.view.editor_area.sync_dirty_states();
            app3.window.sync_document_lifecycle();

            let _crash_guard = crate::crash_recovery::ScopedCrashTargetGuard::enter(
                user_data.join("crashes"),
                Arc::clone(&app3.window.backup_service),
            );
            let res = std::panic::catch_unwind(|| {
                panic!("boom inside workspace");
            });
            assert!(res.is_err());
            drop(_crash_guard);
            crate::crash_recovery::clear_panic_hook_target();

            let mut recovered_app = bootstrap_app(&opts, false).unwrap();
            assert!(recovered_app
                .window
                .view
                .notifications
                .notifications()
                .iter()
                .any(|n| n.id == "builtin:crashRecovery"));
            let restored = recovered_app
                .window
                .view
                .editor_area
                .any_editor_for_uri(&untitled_uri)
                .unwrap();
            assert!(restored.is_dirty());
            assert_eq!(restored.text(), "lost-before-crash");
            recovered_app.runtime_loop.shutdown(&mut recovered_app.window);
        }

        // Subsequent clean startup should NOT show already-acknowledged crash notification
        let mut clean_next = bootstrap_app(&opts, false).unwrap();
        assert!(!clean_next
            .window
            .view
            .notifications
            .notifications()
            .iter()
            .any(|n| n.id == "builtin:crashRecovery"));
        clean_next.runtime_loop.shutdown(&mut clean_next.window);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_runtime_loop_idle_wake_deadline_and_change_reporting() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_rt_idle_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let user_data = tmp.join("user-data");
        let ext_dir = tmp.join("extensions");
        let ws = tmp.join("workspace");
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let file_a = ws.join("idle.txt");
        std::fs::write(&file_a, "hello idle world\n").unwrap();

        let opts = CliOptions {
            paths: vec![ws.clone()],
            user_data_dir: Some(user_data.clone()),
            extensions_dir: Some(ext_dir.clone()),
            disable_extensions: true,
            ..CliOptions::default()
        };

        let mut app = bootstrap_app(&opts, false).unwrap();
        assert!(app.window.open_path(&file_a, false));

        // First tick settles startup watches and initial sync
        let _ = app.runtime_loop.tick_reporting_change(&mut app.window);
        // Subsequent idle tick reports no change (so desktop skips redraw & native sync)
        assert!(!app.runtime_loop.tick_reporting_change(&mut app.window));
        assert!(
            !app.window.has_active_background_work(),
            "idle window should not report active background work"
        );
        assert!(
            !app.window.has_active_lsp_clients(),
            "plaintext window should not have active LSP clients"
        );
        let win_state = app.runtime_loop.window_state(&app.window).unwrap();
        assert_eq!(win_state.auto_save.next_deadline(), None);
        assert_eq!(app.window.backup_service.next_flush_deadline(), None);
        assert!(win_state.fs_events.lock().is_empty());
        assert!(!app.runtime_loop.updater.is_checking());
        // Completely idle with clean buffer and auto-updates off -> None (ControlFlow::Wait)
        assert_eq!(
            app.runtime_loop
                .next_wake_deadline(&app.window, Instant::now()),
            None
        );

        // Editing the buffer schedules a bounded hot-exit backup deadline
        if let Some(ed) = app.window.view.editor_area.active_editor_mut() {
            ed.insert_text("// dirty\n");
        }
        app.window.view.editor_area.sync_dirty_states();
        let _ = app.runtime_loop.tick_reporting_change(&mut app.window);
        assert!(
            app.runtime_loop
                .next_wake_deadline(&app.window, Instant::now())
                .is_some(),
            "dirty buffer with pending backup flush must schedule a wake deadline"
        );

        app.runtime_loop.shutdown(&mut app.window);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_runtime_loop_event_driven_search_extensions_and_scm_idle_integration() {
        use rustcode_ext_host::marketplace::{
            ExtensionInstaller, MarketplaceClient, MockHttpTransport,
        };
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{InputEvent, KeyCode, KeyEvent, Rect};
        use rustcode_workbench::workbench_view::FocusedRegion;
        use serde_json::json;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tmp = std::env::temp_dir().join(format!(
            "rustcode_rt_cross_branch_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let user_data = tmp.join("user-data");
        let ext_dir = tmp.join("extensions");
        let ws = tmp.join("workspace");
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let file_a = ws.join("sample.rs");
        std::fs::write(&file_a, "fn needle() -> usize { 42 }\n").unwrap();

        let opts = CliOptions {
            paths: vec![ws.clone()],
            user_data_dir: Some(user_data.clone()),
            extensions_dir: Some(ext_dir.clone()),
            disable_extensions: true,
            ..CliOptions::default()
        };

        let mut app = bootstrap_app(&opts, false).unwrap();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        // Attach a wake callback counter to verify background Search/SCM/Marketplace jobs wake the loop.
        let wake_hits = Arc::new(AtomicUsize::new(0));
        let wake_counter = Arc::clone(&wake_hits);
        let wake_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            wake_counter.fetch_add(1, Ordering::SeqCst);
        });
        app.window.set_wake_callback(Arc::clone(&wake_cb));
        app.runtime_loop.set_wake_callback(wake_cb);

        // 1. Completely idle in a non-git folder -> None (ControlFlow::Wait)
        let _ = app.runtime_loop.tick_reporting_change(&mut app.window);
        assert!(!app.runtime_loop.tick_reporting_change(&mut app.window));
        assert!(!app.window.has_active_background_work());
        assert_eq!(
            app.runtime_loop
                .next_wake_deadline(&app.window, Instant::now()),
            None,
            "idle non-git folder must sleep indefinitely (ControlFlow::Wait)"
        );

        // 2. Debounced Search (#2 + #5): typing produces a finite debounce deadline,
        //    background SearchJob wakes the loop, reports change, and returns to None when idle.
        app.window.background_search = Some(true);
        app.window
            .view
            .search_view
            .set_debounce_duration(Duration::from_millis(250));
        app.window.view.layout.set_sidebar_view("search");
        app.window.view.layout.mutate(|l| l.sidebar_visible = true);
        app.window.view.focused_region = FocusedRegion::Sidebar;
        app.window.view.search_view.focused_input =
            rustcode_workbench::search::SearchInputFocus::Query;
        assert!(app.window.is_editable_focused());
        assert!(app.window.view.has_blinking_caret());
        assert!(app.window.ime_cursor_area(bounds).is_some());

        let before_type = Instant::now();
        for ch in "needle".chars() {
            let mut key = KeyEvent::new(KeyCode::Char(ch), Modifiers::none());
            key.text = Some(ch.to_string());
            app.window.dispatch_event(&InputEvent::KeyDown(key), bounds);
        }
        let search_due = app
            .runtime_loop
            .next_wake_deadline(&app.window, Instant::now())
            .expect("debounced search typing must produce a finite wake deadline");
        assert!(search_due >= before_type);
        assert!(search_due <= before_type + Duration::from_secs(1));
        assert!(
            !app.window.has_active_background_work(),
            "future search debounce should use WaitUntil(deadline), not 50ms fast polling"
        );

        // Trigger due search and wait for background worker wake callback + collection
        let hits_before = wake_hits.load(Ordering::SeqCst);
        app.window
            .view
            .search_view
            .schedule_debounced_search_at(Instant::now() - Duration::from_secs(1));
        assert!(
            app.runtime_loop.tick_reporting_change(&mut app.window),
            "firing due search debounce must report change"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut collected = false;
        while Instant::now() < deadline {
            if app.runtime_loop.tick_reporting_change(&mut app.window)
                && app.window.view.search_view.results.total_matches == 1
            {
                collected = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(collected, "background search results should be collected");
        assert!(
            wake_hits.load(Ordering::SeqCst) > hits_before,
            "background SearchJob must invoke wake callback on completion"
        );
        assert!(!app.window.has_active_background_work());
        assert_eq!(
            app.runtime_loop
                .next_wake_deadline(&app.window, Instant::now()),
            None,
            "completed search must return to completely idle (None)"
        );

        // 3. Debounced Extensions Marketplace Search (#4 + #5): typing produces a finite
        //    debounce deadline, background MarketplaceJob wakes loop, reports change, and returns to None.
        let transport = Arc::new(MockHttpTransport::new());
        transport.set_response(
            "https://mock.open-vsx.org/api/-/search?query=rust&size=25&offset=0",
            serde_json::to_vec(&json!({
                "offset": 0,
                "totalSize": 1,
                "extensions": [{
                    "namespace": "rust-lang",
                    "name": "rust-analyzer",
                    "version": "0.3.2000",
                    "displayName": "rust-analyzer",
                    "description": "Rust language support",
                    "downloadCount": 123456
                }]
            }))
            .unwrap(),
        );
        let client = Arc::new(MarketplaceClient::new(
            "https://mock.open-vsx.org/api",
            transport,
        ));
        let installer = Arc::new(ExtensionInstaller::new(Arc::clone(&client), &ext_dir));
        app.window.view.extensions_view.set_installer(installer);
        app.window.view.extensions_view.has_loaded_live_marketplace = true;
        app.window.set_background_marketplace(true);
        app.window.view.extensions_view.debounce_duration = Duration::from_millis(250);
        app.window.view.layout.set_sidebar_view("extensions");
        app.window.view.focused_region = FocusedRegion::Sidebar;
        app.window.view.extensions_view.focus_search(false);
        assert!(app.window.is_editable_focused());
        assert!(app.window.view.has_blinking_caret());
        assert!(app.window.ime_cursor_area(bounds).is_some());
        app.window.view.set_caret_blink_visible(false);
        assert!(!app.window.view.extensions_view.search_input.cursor_blink_visible);
        app.window.view.set_caret_blink_visible(true);

        let before_ext_type = Instant::now();
        for ch in "rust".chars() {
            let mut key = KeyEvent::new(KeyCode::Char(ch), Modifiers::none());
            key.text = Some(ch.to_string());
            app.window.dispatch_event(&InputEvent::KeyDown(key), bounds);
        }
        let ext_due = app
            .runtime_loop
            .next_wake_deadline(&app.window, Instant::now())
            .expect("debounced Extensions search must produce a finite wake deadline");
        assert!(ext_due >= before_ext_type);
        assert!(ext_due <= before_ext_type + Duration::from_secs(1));
        assert!(
            !app.window.has_active_background_work(),
            "future marketplace debounce should use WaitUntil(deadline), not 50ms fast polling"
        );

        // Fire marketplace debounce and wait for worker completion + wake callback
        let hits_before = wake_hits.load(Ordering::SeqCst);
        app.window.view.extensions_view.debounce_duration = Duration::ZERO;
        app.window.view.extensions_view.schedule_debounced_search();
        assert!(
            app.runtime_loop.tick_reporting_change(&mut app.window),
            "firing due marketplace debounce must report change"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ext_collected = false;
        while Instant::now() < deadline {
            let changed = app.runtime_loop.tick_reporting_change(&mut app.window);
            if changed
                && app
                    .window
                    .view
                    .extensions_view
                    .marketplace_results
                    .iter()
                    .any(|e| e.id.eq_ignore_ascii_case("rust-lang.rust-analyzer"))
            {
                ext_collected = true;
            }
            // Wait for any follow-up sidebar icon prefetch spawned when results land to drain
            // (failed icon fetches clear `icon_fetches` with `changed == false`).
            if ext_collected && !app.window.has_active_background_work() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(ext_collected, "background marketplace results should be collected");
        assert!(
            wake_hits.load(Ordering::SeqCst) > hits_before,
            "background MarketplaceJob must invoke wake callback on completion"
        );
        assert!(!app.window.has_active_background_work());
        assert_eq!(
            app.runtime_loop
                .next_wake_deadline(&app.window, Instant::now()),
            None,
            "completed marketplace search must return to completely idle (None)"
        );

        // 4. Active Git repo + SCM background refresh + caret/IME wiring (#3 + #5)
        let _ = app.window.view.scm_view.initialize_repository();
        app.window.view.sync_scm_status_bar();
        app.window.view.layout.set_sidebar_view("scm");
        app.window.view.focused_region = FocusedRegion::Sidebar;
        if app.window.view.scm_view.is_repo_active() {
            app.window.view.scm_view.commit_input_focused = true;
            assert!(app.window.is_editable_focused());
            assert!(app.window.view.has_blinking_caret());
            assert!(app.window.ime_cursor_area(bounds).is_some());
            app.window.view.set_caret_blink_visible(false);
            assert!(!app.window.view.scm_view.cursor_blink_visible);
            app.window.view.set_caret_blink_visible(true);
        }

        app.window.background_git = true;
        let hits_before = wake_hits.load(Ordering::SeqCst);
        app.window.request_scm_refresh();
        assert!(app.window.has_active_background_work());
        assert!(
            app.runtime_loop
                .next_wake_deadline(&app.window, Instant::now())
                .is_some(),
            "active background GitJob must keep a finite wake deadline"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && app.window.has_active_background_work() {
            let _ = app.runtime_loop.tick_reporting_change(&mut app.window);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.window.has_active_background_work());
        assert!(
            wake_hits.load(Ordering::SeqCst) > hits_before,
            "background GitJob must invoke wake callback on completion"
        );
        // Settle any fs events from git init, then verify idle returns None in a Git folder too
        let _ = app.runtime_loop.tick_reporting_change(&mut app.window);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && app.window.has_active_background_work() {
            let _ = app.runtime_loop.tick_reporting_change(&mut app.window);
            std::thread::sleep(Duration::from_millis(5));
        }
        // Drain any remaining delayed watcher events from `git init`
        std::thread::sleep(Duration::from_millis(50));
        let _ = app.runtime_loop.tick_reporting_change(&mut app.window);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && app.window.has_active_background_work() {
            let _ = app.runtime_loop.tick_reporting_change(&mut app.window);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            app.runtime_loop
                .next_wake_deadline(&app.window, Instant::now()),
            None,
            "idle git folder with all 4 features integrated must return None (ControlFlow::Wait)"
        );

        app.runtime_loop.shutdown(&mut app.window);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_m1_1_tokio_runtime_guard_active_during_tick_and_debug_start() {
        let tmp = TempDirGuard::new("rustcode_m1_1_tokio_guard");
        let opts = CliOptions {
            user_data_dir: Some(tmp.path.join("user-data")),
            extensions_dir: Some(tmp.path.join("exts")),
            disable_extensions: true,
            ..CliOptions::default()
        };
        let mut app = bootstrap_app(&opts, false).unwrap();

        // Enter the RuntimeLoop's Tokio handle just like the desktop UI thread does.
        let handle = app.runtime_loop.tokio_handle().clone();
        let _guard = handle.enter();
        assert!(tokio::runtime::Handle::try_current().is_ok());

        // `block_in_place` + `handle.block_on` works cleanly under `Handle::enter()`.
        let h2 = handle.clone();
        let val = tokio::task::block_in_place(|| h2.block_on(async { 42usize }));
        assert_eq!(val, 42);

        // F5 `pending_debug_start` MUST run even while `Handle::enter()` is active on the UI thread!
        app.window.pending_debug_start = true;
        let changed = app.runtime_loop.tick_reporting_change(&mut app.window);
        assert!(changed);
        assert!(
            !app.window.pending_debug_start,
            "pending_debug_start must be processed even when Tokio Handle::enter() is active"
        );

        app.runtime_loop.shutdown(&mut app.window);
    }

    #[test]
    fn test_m1_2_use_os_backends_without_gui_flag_enables_trust_prompt_and_local_pty() {
        let tmp = TempDirGuard::new("rustcode_m1_2_no_gui_flag");
        let user_data = tmp.path.join("user-data");
        let exts = tmp.path.join("exts");
        let ws = tmp.path.join("untrusted_proj");
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(&exts).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        // Pre-create settings.json so host VS Code migration probe doesn't interfere
        std::fs::write(user_data.join("settings.json"), "{}\n").unwrap();

        // Normal launch `rustcode <workspace>` WITHOUT `--gui` flag!
        let opts = CliOptions {
            paths: vec![ws.clone()],
            user_data_dir: Some(user_data),
            extensions_dir: Some(exts),
            disable_extensions: true,
            gui: false,
            ..CliOptions::default()
        };
        let mut app = bootstrap_app(&opts, true).unwrap();
        assert!(
            app.window.view.terminal_panel.manager.has_default_pty_spawner(),
            "desktop bootstrap (use_os_backends=true) must install LocalPtySpawner"
        );
        assert!(
            app.window.view.notifications.has_modal(),
            "normal desktop launch without --gui must trigger Workspace Trust startup prompt"
        );
        app.runtime_loop.shutdown(&mut app.window);
    }

    #[test]
    fn test_m1_2_runtime_loop_isolates_per_window_autosave_watcher_and_trust() {
        let tmp = TempDirGuard::new("rustcode_m1_2_win_iso");
        let ws_a = tmp.path.join("ws_a");
        let ws_b = tmp.path.join("ws_b");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();
        let file_a = ws_a.join("a.rs");
        let file_b = ws_b.join("b.rs");
        std::fs::write(&file_a, "initial_a\n").unwrap();
        std::fs::write(&file_b, "initial_b\n").unwrap();

        let ctx = RustCodeContext::new();
        ctx.config
            .update("files.autoSave", json!("onWindowChange"), ConfigurationTarget::User)
            .unwrap();

        let trust_a = WorkspaceTrustService::in_memory();
        trust_a.trust_folder(&ws_a.to_string_lossy()).unwrap();
        let trust_b = trust_a.for_new_window();

        let mut win_a = ctx.create_window().with_trust_service(trust_a);
        win_a.open_workspace(&ws_a);
        win_a.open_path(&file_a, false);
        assert!(win_a.is_workspace_trusted());

        let mut win_b = ctx.create_window().with_trust_service(trust_b);
        win_b.open_workspace(&ws_b);
        win_b.open_path(&file_b, false);
        assert!(!win_b.is_workspace_trusted());

        let mut rt_loop = RuntimeLoop::new(RuntimeLoopConfig {
            disable_extensions: true,
            ..Default::default()
        })
        .unwrap();

        // Settle initial ticks for both windows
        let _ = rt_loop.tick_reporting_change(&mut win_a);
        let _ = rt_loop.tick_reporting_change(&mut win_b);
        // Second idle tick on trusted win_a after untrusted win_b must NOT thrash trust state!
        assert!(
            !rt_loop.tick_reporting_change(&mut win_a),
            "trusted window A must not thrash trust/redraw state after untrusted window B ticks"
        );
        assert!(
            !rt_loop.tick_reporting_change(&mut win_b),
            "untrusted window B must remain idle after trusted window A ticks"
        );

        // Edit both windows' files; blurring ONLY win_a must auto-save ONLY file_a, NOT file_b!
        if let Some(ed) = win_a.view.editor_area.active_editor_mut() {
            ed.insert_text("// edited_a\n");
        }
        if let Some(ed) = win_b.view.editor_area.active_editor_mut() {
            ed.insert_text("// edited_b\n");
        }
        win_a.view.editor_area.sync_dirty_states();
        win_b.view.editor_area.sync_dirty_states();

        rt_loop.on_window_blur(&mut win_a);
        assert!(
            std::fs::read_to_string(&file_a)
                .unwrap()
                .contains("// edited_a"),
            "blurring win_a must auto-save file_a"
        );
        assert!(
            !std::fs::read_to_string(&file_b)
                .unwrap()
                .contains("// edited_b"),
            "blurring win_a must NOT auto-save win_b's dirty file_b"
        );

        rt_loop.cleanup_window(&win_b);
        rt_loop.shutdown(&mut win_a);
    }

    #[test]
    fn test_m1_3_runtime_loop_flushes_settings_ui_pending_writes_to_disk() {
        let tmp = TempDirGuard::new("rustcode_m1_3_settings_flush");
        let user_data = tmp.path.join("user-data");
        let exts = tmp.path.join("exts");
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(&exts).unwrap();
        let settings_path = user_data.join("settings.json");
        std::fs::write(
            &settings_path,
            "{\n  // Preserved user settings comment\n  \"editor.tabSize\": 2\n}\n",
        )
        .unwrap();

        let opts = CliOptions {
            user_data_dir: Some(user_data.clone()),
            extensions_dir: Some(exts),
            disable_extensions: true,
            ..CliOptions::default()
        };
        let mut app = bootstrap_app(&opts, false).unwrap();
        app.window.open_settings();

        // Simulate a pending write in SettingsUiView
        if let Some(sv) = app
            .window
            .view
            .editor_area
            .settings_views
            .values_mut()
            .next()
        {
            sv.state.update_value("editor.fontSize", json!(19));
            assert!(sv.state.pending_writes.contains_key("editor.fontSize"));
        } else {
            panic!("expected open SettingsUiView");
        }

        assert!(app.runtime_loop.tick_reporting_change(&mut app.window));
        assert_eq!(app.window.config.get::<u32>("editor.fontSize"), Some(19));

        let saved_raw = std::fs::read_to_string(&settings_path)
            .expect("settings.json should be written to disk");
        assert!(
            saved_raw.contains("// Preserved user settings comment"),
            "expected JSONC comments to be preserved, got:\n{saved_raw}"
        );
        let reloaded = rustcode_platform::configuration::ConfigurationService::new();
        assert!(reloaded
            .load_user_settings_from_disk(&settings_path)
            .unwrap());
        assert_eq!(reloaded.get::<u32>("editor.fontSize"), Some(19));
        assert_eq!(reloaded.get::<u32>("editor.tabSize"), Some(2));

        app.runtime_loop.shutdown(&mut app.window);
    }

    #[test]
    fn test_restart_ext_host_blocking_rehydrates_active_extensions() {
        let tmp = TempDirGuard::new("rustcode_rt_blocking_restart");
        let ext_dir = tmp.path.join("ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            json!({
                "name": "blocking-restart-probe",
                "publisher": "TestPub",
                "version": "1.0.0",
                "main": "./extension.js",
                "activationEvents": ["*"]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("extension.js"),
            r#"
const vscode = require('vscode');
exports.activate = (context) => {
    context.subscriptions.push(
        vscode.commands.registerCommand('blockingRestartProbe.ping', () => 'pong')
    );
};
exports.deactivate = () => {};
"#,
        )
        .unwrap();

        let mut ctx = crate::RustCodeContext::new();
        ctx.ext_loader.load_from_dir(&ext_dir).unwrap();
        let shared_loader = Arc::new(RwLock::new(ctx.ext_loader.clone()));
        ctx.language_bridge
            .set_extension_loader(Arc::clone(&shared_loader));

        let mut win = ctx.create_window();
        let mut rt_loop = RuntimeLoop::new_with_shared_loader(
            RuntimeLoopConfig {
                disable_extensions: false,
                ext_host_restart_backoff: Duration::from_millis(50),
                ..Default::default()
            },
            Arc::clone(&shared_loader),
        )
        .unwrap();

        rt_loop.tick(&mut win);
        if rt_loop.is_ext_host_running() {
            for _ in 0..60 {
                std::thread::sleep(Duration::from_millis(40));
                rt_loop.tick(&mut win);
                if shared_loader
                    .read()
                    .is_activated("TestPub.blocking-restart-probe")
                {
                    break;
                }
            }
            assert!(
                shared_loader
                    .read()
                    .is_activated("TestPub.blocking-restart-probe"),
                "extension should activate before restart"
            );

            // Blocking supervisor restart path (Owned Tokio runtime):
            // must snapshot active extensions BEFORE deactivate_all_extensions("reload")
            // and rehydrate them immediately on the fresh host.
            assert!(rt_loop.restart_ext_host(&mut win));
            assert_eq!(rt_loop.ext_host_restart_count_for_window(&win), 1);
            assert!(
                shared_loader
                    .read()
                    .is_activated("TestPub.blocking-restart-probe"),
                "extension must be rehydrated immediately after blocking restart_ext_host"
            );
            let history = rt_loop.ext_host_recovery_history_for_window(&win);
            assert!(
                history.iter().any(|h| matches!(
                    h,
                    WatchdogRecoveryOutcome::Restarted {
                        rehydrated_extensions,
                        ..
                    } if rehydrated_extensions
                        .iter()
                        .any(|id| id == "TestPub.blocking-restart-probe")
                )),
                "recovery history should record rehydrated extension, got: {history:?}"
            );
        }

        rt_loop.shutdown(&mut win);
    }
}
