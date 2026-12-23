//! Extensions Marketplace Sidebar View (`workbench.view.extensions`).
//!
//! Renders header actions (`Refresh`, `Clear Search`, `More Actions`), a full-featured
//! search bar (selection, clipboard, IME, `@installed`/`@popular`/`@recommended`/`@category:`
//! filter presets, debounced live search), collapsible `INSTALLED`, `RECOMMENDED`, and
//! `MARKETPLACE` sections, and interactive Install / Enable / Disable / Update / Uninstall
//! controls wired to `rustcode_ext_host::marketplace`.

pub mod detail;
pub mod detail_view;
pub mod search_input;

pub use detail::{
    parse_extension_detail_extended_message, parse_extension_detail_message,
    render_extension_detail_html, render_extension_detail_html_with_extras,
    ExtensionDetailContext, ExtensionDetailExtendedMessage, ExtensionDetailMessage,
    ExtensionDetailRenderExtras,
};
pub use detail_view::{
    extension_badge_style, format_byte_size, format_compact_downloads, format_count_with_commas,
    ExtensionDetailAction, ExtensionDetailExtendedAction, ExtensionDetailTab,
    ExtensionDetailView,
};
pub use search_input::{ClipboardReadFn, ClipboardWriteFn, SearchTextInput, TextInputOutcome};

use parking_lot::RwLock;
use rustcode_ext_host::manifest::{ExtensionLoader, ExtensionSnapshot, LoadedExtension};
use rustcode_ext_host::marketplace::{
    compute_recommendations, curated_catalog, detect_and_validate_icon, filter_and_sort_metadata,
    map_file_extension_to_recommendations, parse_marketplace_query, search_curated_catalog,
    BisectResponse, ExtensionBisectSession, ExtensionEnablementState, ExtensionInstaller,
    ExtensionMetadata, ExtensionRecommendation, ExtensionUpdateAvailable, IconFormat,
    MarketplaceClient, MarketplaceError, MarketplaceQuery, RecommendationSource, SearchResponse,
};
use rustcode_ext_host::profiler::{CpuProfileStatus, ExtHostProfiler};
use rustcode_platform::render::{
    decode_png_bytes, push_label_glyph_runs, rasterize_svg, CursorShape, Edges, EventResult,
    FontMetrics, GlyphRun, ImageData, ImageQuad, InputEvent, MouseButton, Point, Quad, Rect, Rgba,
    Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default debounce delay for auto-searching the marketplace while typing.
pub const DEFAULT_SEARCH_DEBOUNCE_MS: u64 = 250;
/// Default page size for marketplace pagination / infinite scroll.
pub const DEFAULT_MARKETPLACE_PAGE_SIZE: usize = 20;
/// Threshold in logical pixels from the bottom of the scroll viewport to trigger infinite scroll.
const INFINITE_SCROLL_TRIGGER_PX: f32 = 120.0;

/// Return the curated offline Open VSX catalog.
pub fn curated_marketplace_extensions() -> Vec<ExtensionMetadata> {
    curated_catalog()
}

/// Filter presets shown in the Extensions filter dropdown menu (`$(filter)`).
const FILTER_PRESETS: [(&str, &str); 12] = [
    ("Installed", "@installed"),
    ("Outdated", "@outdated"),
    ("Enabled", "@enabled"),
    ("Disabled", "@disabled"),
    ("Built-in", "@builtin"),
    ("Recommended", "@recommended"),
    ("Workspace Unsupported", "@workspaceUnsupported"),
    ("Popular", "@popular"),
    ("Recently Published", "@recentlyPublished"),
    ("Featured", "@featured"),
    ("Themes", "@category:\"Themes\""),
    ("Languages", "@category:\"Programming Languages\""),
];

/// More-actions menu entries shown when clicking `$(ellipsis)` in the Extensions header.
const MORE_MENU_ACTIONS: [(&str, &str); 8] = [
    ("Check for Extension Updates", "checkUpdates"),
    ("Update All Extensions", "applyUpdates"),
    ("Install from VSIX...", "installVsix"),
    ("Show Installed Extensions", "showInstalled"),
    ("Show Popular Extensions", "showPopular"),
    ("Show Running Extensions", "showRunning"),
    ("Start Extension Bisect", "startBisect"),
    ("Start CPU Profile", "toggleCpuProfile"),
];

/// Parsed semantics of an Extensions search box query backed by the verified lifted
/// `marketplace_query` parser (handling `@installed`, `@outdated`/`@updates`, `@enabled`,
/// `@disabled`, `@builtin`, `@recommended`, `@workspaceUnsupported`, `@popular`,
/// `@recentlyPublished`, `@featured`, `@category:"..."`, `@sort:installs|rating|name|publishedDate|updatedDate`,
/// `@tag:...`, `@id:...`, `@ext:...`, and quoted/bare free-text tokens).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedExtensionQuery {
    pub raw: String,
    pub keywords: String,
    pub only_installed: bool,
    pub only_enabled: bool,
    pub only_disabled: bool,
    pub only_updates: bool,
    pub only_builtin: bool,
    pub only_recommended: bool,
    pub only_workspace_unsupported: bool,
    pub popular: bool,
    pub recently_published: bool,
    pub featured: bool,
    pub category: Option<String>,
    pub categories: Vec<String>,
    pub tags: Vec<String>,
    pub ids: Vec<String>,
    pub file_extensions: Vec<String>,
    pub terms: Vec<String>,
    /// Canonical VS Code sort key (`installs`, `rating`, `name`, `publishedDate`, `updatedDate`).
    pub sort_key: Option<String>,
    /// Open VSX REST `sortBy` query parameter (`downloadCount`, `averageRating`, `timestamp`, `relevance`).
    pub sort_by: Option<String>,
    pub sort_order: Option<String>,
}

impl ParsedExtensionQuery {
    pub fn parse(raw: &str) -> Self {
        let mut parsed = Self {
            raw: raw.to_string(),
            ..Default::default()
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return parsed;
        }

        let lifted = parse_marketplace_query(trimmed);
        for flag in &lifted.flags {
            match flag.as_str() {
                "installed" => parsed.only_installed = true,
                "enabled" => {
                    parsed.only_installed = true;
                    parsed.only_enabled = true;
                }
                "disabled" => {
                    parsed.only_installed = true;
                    parsed.only_disabled = true;
                }
                "outdated" => {
                    parsed.only_installed = true;
                    parsed.only_updates = true;
                }
                "builtin" => {
                    parsed.only_installed = true;
                    parsed.only_builtin = true;
                }
                "recommended" => parsed.only_recommended = true,
                "workspaceUnsupported" => {
                    parsed.only_installed = true;
                    parsed.only_workspace_unsupported = true;
                }
                "popular" => parsed.popular = true,
                "recentlyPublished" => parsed.recently_published = true,
                "featured" => parsed.featured = true,
                _ => {}
            }
        }

        // Preserve `@updates` alias compatibility while delegating core parsing to `marketplace_query`.
        let mut remaining_terms = Vec::with_capacity(lifted.terms.len());
        for term in lifted.terms {
            if term.eq_ignore_ascii_case("@updates") {
                parsed.only_installed = true;
                parsed.only_updates = true;
            } else {
                remaining_terms.push(term);
            }
        }
        parsed.keywords = remaining_terms.join(" ");
        parsed.terms = remaining_terms;
        parsed.categories = lifted.categories;
        parsed.category = parsed.categories.first().cloned();
        parsed.tags = lifted.tags;
        parsed.ids = lifted.ids;
        parsed.file_extensions = lifted.extensions;

        // Canonical sort key from lifted parser, plus legacy `@sort:downloads|popular|updated` aliases.
        let mut sort_key = lifted.sort_by;
        if sort_key.is_none() {
            for tok in trimmed.split_whitespace() {
                let low = tok.to_ascii_lowercase();
                if let Some(rest) = low.strip_prefix("@sort:") {
                    match rest {
                        "downloads" | "popular" => sort_key = Some("installs".to_string()),
                        "updated" => sort_key = Some("updatedDate".to_string()),
                        _ => {}
                    }
                }
            }
        }
        parsed.sort_key = sort_key.clone();
        match sort_key.as_deref() {
            Some("installs") => {
                parsed.sort_by = Some("downloadCount".to_string());
                parsed.sort_order = Some("desc".to_string());
            }
            Some("rating") => {
                parsed.sort_by = Some("averageRating".to_string());
                parsed.sort_order = Some("desc".to_string());
            }
            Some("publishedDate" | "updatedDate") => {
                parsed.sort_by = Some("timestamp".to_string());
                parsed.sort_order = Some("desc".to_string());
            }
            Some("name") => {
                parsed.sort_by = Some("relevance".to_string());
                parsed.sort_order = Some("asc".to_string());
            }
            _ => {
                if parsed.popular {
                    parsed.sort_by = Some("downloadCount".to_string());
                    parsed.sort_order = Some("desc".to_string());
                } else if parsed.recently_published {
                    parsed.sort_by = Some("timestamp".to_string());
                    parsed.sort_order = Some("desc".to_string());
                }
            }
        }

        parsed
    }

    pub fn to_marketplace_query(&self) -> MarketplaceQuery {
        let mut flags = Vec::new();
        if self.only_installed {
            flags.push("installed".to_string());
        }
        if self.only_updates {
            flags.push("outdated".to_string());
        }
        if self.only_enabled {
            flags.push("enabled".to_string());
        }
        if self.only_disabled {
            flags.push("disabled".to_string());
        }
        if self.only_builtin {
            flags.push("builtin".to_string());
        }
        if self.only_recommended {
            flags.push("recommended".to_string());
        }
        if self.only_workspace_unsupported {
            flags.push("workspaceUnsupported".to_string());
        }
        if self.popular {
            flags.push("popular".to_string());
        }
        if self.recently_published {
            flags.push("recentlyPublished".to_string());
        }
        if self.featured {
            flags.push("featured".to_string());
        }
        MarketplaceQuery {
            flags,
            categories: self.categories.clone(),
            tags: self.tags.clone(),
            ids: self.ids.clone(),
            extensions: self.file_extensions.clone(),
            sort_by: self.sort_key.clone(),
            terms: self.terms.clone(),
            text: self.keywords.clone(),
        }
    }

    pub fn should_query_remote_marketplace(&self) -> bool {
        !self.only_installed && !self.only_recommended
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledExtensionItem {
    pub id: String,
    pub publisher: String,
    pub name: String,
    pub version: String,
    pub display_name: String,
    pub description: String,
    pub enabled: bool,
    pub root_dir: PathBuf,
}

impl InstalledExtensionItem {
    pub fn from_loaded(ext: &LoadedExtension, enabled: bool) -> Self {
        let id = ExtensionInstaller::extension_id(&ext.manifest.publisher, &ext.manifest.name);
        let display_name = ext
            .manifest
            .display_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| ext.manifest.name.clone());
        let description = ext.manifest.description.clone().unwrap_or_default();
        Self {
            id,
            publisher: ext.manifest.publisher.clone(),
            name: ext.manifest.name.clone(),
            version: ext.manifest.version.clone(),
            display_name,
            description,
            enabled,
            root_dir: ext.root_dir.clone(),
        }
    }
}

impl From<(&LoadedExtension, bool)> for InstalledExtensionItem {
    fn from((ext, enabled): (&LoadedExtension, bool)) -> Self {
        Self::from_loaded(ext, enabled)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MarketplaceExtensionItem {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
    pub display_name: String,
    pub description: String,
    pub download_url: Option<String>,
    pub is_installed: bool,
    pub publisher_display: String,
    pub verified: bool,
    pub download_count: Option<u64>,
    pub average_rating: Option<f64>,
    pub categories: Vec<String>,
}

impl MarketplaceExtensionItem {
    pub fn from_metadata(meta: &ExtensionMetadata, installed_ids: &HashSet<String>) -> Self {
        let id = ExtensionInstaller::extension_id(&meta.namespace, &meta.name);
        let is_installed = installed_ids
            .iter()
            .any(|inst| inst.eq_ignore_ascii_case(&id));
        let display_name = meta
            .display_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| meta.name.clone());
        let description = meta.description.clone().unwrap_or_default();
        Self {
            id,
            namespace: meta.namespace.clone(),
            name: meta.name.clone(),
            version: meta.version.clone(),
            display_name,
            description,
            download_url: meta.resolved_download_url(),
            is_installed,
            publisher_display: meta.publisher_display_name().to_string(),
            verified: meta.verified,
            download_count: meta.download_count,
            average_rating: meta.average_rating,
            categories: meta.categories.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionsViewAction {
    Search(String),
    ExecuteSearch(String),
    Refresh,
    CheckForUpdates,
    Install {
        namespace: String,
        name: String,
        version: Option<String>,
    },
    Uninstall {
        id: String,
    },
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    SelectExtension(String),
    OpenDetail(String),
    InstallVsix,
    TogglePreRelease(String),
    UpdateExtension(String),
    InstallRecommended(String),
}

/// Extended M8.1 sidebar actions retrieved via [`ExtensionsSidebarView::take_extended_action`],
/// keeping [`ExtensionsViewAction`] backwards-compatible with existing exhaustive `match` arms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionsExtendedAction {
    LoadNextPage {
        query: String,
        offset: usize,
        page_size: usize,
    },
    InstallWithPack {
        namespace: String,
        name: String,
        pre_release: bool,
    },
    InstallSpecificVersion {
        id: String,
        version: String,
        pin: bool,
    },
    RollbackVersion {
        id: String,
    },
    EnableForWorkspace {
        id: String,
        workspace_id: String,
    },
    DisableForWorkspace {
        id: String,
        workspace_id: String,
    },
    BisectStart,
    BisectRespond(BisectResponse),
    BisectStop,
    StartCpuProfile,
    StopCpuProfile,
    ExportCpuProfile,
    ToggleRunningExtensions(bool),
    ApplyScheduledUpdates,
    RequestIcon {
        id: String,
        url: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionsClickTarget {
    SearchInput,
    ClearSearch,
    RefreshBtn,
    FilterBtn,
    MoreActionsBtn,
    FilterOption(String),
    MoreMenuAction(String),
    ToggleInstalledSection,
    ToggleMarketplaceSection,
    ToggleRecommendedSection,
    SelectRow(String),
    EnableBtn(String),
    DisableBtn(String),
    ToggleWorkspaceEnableBtn(String),
    UninstallBtn(String),
    UpdateBtn(String),
    InstallBtn {
        namespace: String,
        name: String,
        version: String,
    },
    InstallPackBtn {
        namespace: String,
        name: String,
    },
    InstallRecommendedBtn(String),
    LoadMoreBtn,
    BisectGoodBtn,
    BisectBadBtn,
    BisectCantReproBtn,
    BisectStopBtn,
    CpuProfileStartBtn,
    CpuProfileStopBtn,
    CpuProfileExportBtn,
    CloseRunningExtensionsBtn,
}

pub struct ExtensionsSidebarView {
    pub search_query: String,
    pub search_focused: bool,
    pub search_input: SearchTextInput,
    pub installed_collapsed: bool,
    pub marketplace_collapsed: bool,
    pub recommended_collapsed: bool,
    pub installed: Vec<InstalledExtensionItem>,
    pub marketplace_results: Vec<MarketplaceExtensionItem>,
    pub catalog: Vec<ExtensionMetadata>,
    pub metadata_cache: HashMap<String, ExtensionMetadata>,
    pub recommended_extensions: Vec<String>,
    /// Detailed recommendation provenance (`lowercase id -> RecommendationSource`).
    pub recommendation_sources: HashMap<String, RecommendationSource>,
    pub available_updates: HashMap<String, String>,
    pub pre_release_ids: HashSet<String>,
    pub builtin_ids: HashSet<String>,
    pub workspace_unsupported_ids: HashSet<String>,
    pub pinned_versions: HashMap<String, String>,
    /// Active workspace identifier used for workspace-scoped enable/disable resolution.
    pub active_workspace_id: Option<String>,
    pub workspace_enablement: HashMap<String, ExtensionEnablementState>,
    /// Decoded PNG/SVG extension icons (`lowercase id -> ImageData`).
    pub icon_images: HashMap<String, ImageData>,
    pub trust_disabled_ids: HashSet<String>,
    pub installing_ids: HashSet<String>,
    /// Pagination cursor state for live marketplace infinite scroll.
    pub page_size: usize,
    pub current_offset: usize,
    pub total_marketplace_results: usize,
    pub has_more_results: bool,
    pub is_loading_more: bool,
    /// Optional active/finished Extension Bisect binary-search session.
    pub bisect_session: Option<ExtensionBisectSession>,
    /// Live Extension Host CPU profiler integration ("Running Extensions" view).
    pub profiler: Option<Arc<ExtHostProfiler>>,
    pub show_running_extensions: bool,
    pub selected_id: Option<String>,
    pub status_message: Option<String>,
    pub is_loading: bool,
    pub is_offline_fallback: bool,
    pub has_loaded_live_marketplace: bool,
    /// When `true`, Enter / debounced search / Install emit actions for the window's
    /// asynchronous background jobs instead of blocking the UI thread.
    pub async_mode: bool,
    pub filter_menu_open: bool,
    pub more_menu_open: bool,
    pub scroll_top: f32,
    pub debounce_duration: Duration,
    pending_search_deadline: Option<Instant>,
    pub installer: Option<Arc<ExtensionInstaller>>,
    pub client: Option<Arc<MarketplaceClient>>,
    pub last_action: Option<ExtensionsViewAction>,
    pending_extended_actions: Vec<ExtensionsExtendedAction>,
    pub localizer: Localizer,
    pub click_targets: RwLock<Vec<(Rect, ExtensionsClickTarget)>>,
    live_search_query: Option<String>,
    last_font: RwLock<FontMetrics>,
    last_search_text_rect: RwLock<Option<Rect>>,
}

impl Default for ExtensionsSidebarView {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtensionsSidebarView {
    /// Create a non-mutating `ExtensionsSidebarView` backed by the pure-Rust curated catalog
    /// without touching `$HOME/.rustcode` or spawning `curl`.
    pub fn new() -> Self {
        let catalog = curated_marketplace_extensions();
        let empty_ids = HashSet::new();
        let mut metadata_cache = HashMap::new();
        for meta in &catalog {
            metadata_cache.insert(meta.id().to_ascii_lowercase(), meta.clone());
        }
        let marketplace_results: Vec<MarketplaceExtensionItem> = catalog
            .iter()
            .map(|meta| MarketplaceExtensionItem::from_metadata(meta, &empty_ids))
            .collect();

        let total_catalog = marketplace_results.len();
        Self {
            search_query: String::new(),
            search_focused: false,
            search_input: SearchTextInput::new(),
            installed_collapsed: false,
            marketplace_collapsed: false,
            recommended_collapsed: false,
            installed: Vec::new(),
            marketplace_results,
            catalog,
            metadata_cache,
            recommended_extensions: Vec::new(),
            recommendation_sources: HashMap::new(),
            available_updates: HashMap::new(),
            pre_release_ids: HashSet::new(),
            builtin_ids: HashSet::new(),
            workspace_unsupported_ids: HashSet::new(),
            pinned_versions: HashMap::new(),
            active_workspace_id: None,
            workspace_enablement: HashMap::new(),
            icon_images: HashMap::new(),
            trust_disabled_ids: HashSet::new(),
            installing_ids: HashSet::new(),
            page_size: DEFAULT_MARKETPLACE_PAGE_SIZE,
            current_offset: total_catalog,
            total_marketplace_results: total_catalog,
            has_more_results: false,
            is_loading_more: false,
            bisect_session: None,
            profiler: None,
            show_running_extensions: false,
            selected_id: None,
            status_message: None,
            is_loading: false,
            is_offline_fallback: false,
            has_loaded_live_marketplace: false,
            async_mode: false,
            filter_menu_open: false,
            more_menu_open: false,
            scroll_top: 0.0,
            debounce_duration: Duration::from_millis(DEFAULT_SEARCH_DEBOUNCE_MS),
            pending_search_deadline: None,
            installer: None,
            client: None,
            last_action: None,
            pending_extended_actions: Vec::new(),
            localizer: Localizer::default(),
            click_targets: RwLock::new(Vec::new()),
            live_search_query: None,
            last_font: RwLock::new(FontMetrics::default_monospace()),
            last_search_text_rect: RwLock::new(None),
        }
    }

    pub fn set_clipboard_callbacks(&mut self, read: ClipboardReadFn, write: ClipboardWriteFn) {
        self.search_input.set_clipboard_callbacks(read, write);
    }

    pub fn is_search_dragging(&self) -> bool {
        self.search_input.dragging
    }

    /// Returns the IME caret rectangle in window coordinates when the search input is focused.
    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !self.search_focused || !bounds.is_finite_positive() || !font.is_finite() {
            return None;
        }
        let layout = self.compute_layout(bounds);
        let clip = self.search_text_clip_rect(layout.search_rect);
        if !clip.is_finite_positive() {
            return None;
        }
        let text_size = (font.font_size * 0.9).max(1.0);
        let clamped = self
            .search_input
            .caret
            .min(SearchTextInput::char_len(&self.search_query));
        let caret_byte = SearchTextInput::char_to_byte(&self.search_query, clamped);
        let draw_x = clip.min_x() - self.search_input.scroll_x;
        let caret_x = (draw_x + font.text_width_sized(&self.search_query[..caret_byte], text_size))
            .clamp(clip.min_x(), (clip.max_x() - 1.5).max(clip.min_x()));
        Some(Rect::from_xywh(
            caret_x,
            layout.search_rect.min_y() + 4.0,
            2.0,
            (layout.search_rect.height() - 8.0).max(12.0),
        ))
    }

    pub fn with_installer(mut self, installer: Arc<ExtensionInstaller>) -> Self {
        self.set_installer(installer);
        self
    }

    pub fn set_installer(&mut self, installer: Arc<ExtensionInstaller>) {
        if self.client.is_none() {
            self.client = Some(Arc::clone(installer.client()));
        }
        self.installer = Some(installer);
        self.refresh_installed();
    }

    pub fn with_client(mut self, client: Arc<MarketplaceClient>) -> Self {
        self.set_client(client);
        self
    }

    pub fn set_client(&mut self, client: Arc<MarketplaceClient>) {
        self.client = Some(client);
    }

    pub fn set_recommended_extensions(&mut self, ids: Vec<String>) {
        self.recommended_extensions = ids;
    }

    /// Populate the `RECOMMENDED` section from `.vscode/extensions.json`, workspace file
    /// extensions, and optional popular Open VSX fallback, excluding already-installed and
    /// unwanted/dismissed extensions.
    pub fn load_workspace_recommendations(
        &mut self,
        workspace_root: Option<&Path>,
        dismissed_ids: &HashSet<String>,
        include_popular_fallback: bool,
        max_popular: usize,
    ) -> Vec<ExtensionRecommendation> {
        let installed_ids: Vec<String> = self.installed.iter().map(|e| e.id.clone()).collect();
        let recs = compute_recommendations(
            workspace_root,
            &installed_ids,
            dismissed_ids,
            include_popular_fallback,
            max_popular,
        );
        self.recommended_extensions = recs.iter().map(|r| r.id.clone()).collect();
        self.recommendation_sources.clear();
        for rec in &recs {
            self.recommendation_sources
                .insert(rec.id.to_ascii_lowercase(), rec.source.clone());
        }
        recs
    }

    pub fn set_active_workspace(&mut self, workspace_id: Option<String>) {
        self.active_workspace_id = workspace_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.refresh_installed();
    }

    pub fn set_profiler(&mut self, profiler: Arc<ExtHostProfiler>) {
        self.profiler = Some(profiler);
    }

    pub fn toggle_running_extensions(&mut self, show: bool) {
        self.show_running_extensions = show;
        self.pending_extended_actions
            .push(ExtensionsExtendedAction::ToggleRunningExtensions(show));
    }

    pub fn mark_builtin(&mut self, id: &str, is_builtin: bool) {
        let key = id.trim().to_ascii_lowercase();
        if is_builtin {
            self.builtin_ids.insert(key);
        } else {
            self.builtin_ids.remove(&key);
        }
    }

    pub fn mark_workspace_unsupported(&mut self, id: &str, unsupported: bool) {
        let key = id.trim().to_ascii_lowercase();
        if unsupported {
            self.workspace_unsupported_ids.insert(key);
        } else {
            self.workspace_unsupported_ids.remove(&key);
        }
    }

    /// Validate and decode a PNG or SVG icon payload for `id`, caching the `ImageData` for rendering.
    pub fn set_extension_icon_bytes(
        &mut self,
        id: &str,
        bytes: &[u8],
        content_type: Option<&str>,
    ) -> Result<(), String> {
        let fmt = detect_and_validate_icon(bytes, content_type).map_err(|e| e.to_string())?;
        let img = match fmt {
            IconFormat::Png => decode_png_bytes(bytes)?,
            IconFormat::Svg => rasterize_svg(bytes, 36.0, 36.0, 2.0, None)?,
        };
        self.icon_images.insert(id.trim().to_ascii_lowercase(), img);
        Ok(())
    }

    pub fn take_extended_action(&mut self) -> Option<ExtensionsExtendedAction> {
        if self.pending_extended_actions.is_empty() {
            None
        } else {
            Some(self.pending_extended_actions.remove(0))
        }
    }

    pub fn drain_extended_actions(&mut self) -> Vec<ExtensionsExtendedAction> {
        std::mem::take(&mut self.pending_extended_actions)
    }

    pub fn extension_enablement_state(&self, id: &str) -> ExtensionEnablementState {
        let key = id.trim().to_ascii_lowercase();
        if let Some(&state) = self.workspace_enablement.get(&key) {
            return state;
        }
        if let Some(item) = self
            .installed
            .iter()
            .find(|i| i.id.eq_ignore_ascii_case(id))
        {
            if item.enabled {
                ExtensionEnablementState::EnabledGlobally
            } else {
                ExtensionEnablementState::DisabledGlobally
            }
        } else {
            ExtensionEnablementState::EnabledGlobally
        }
    }

    pub fn enable_extension_for_workspace(&mut self, id: &str) -> Result<bool, MarketplaceError> {
        let Some(ws_id) = self.active_workspace_id.clone() else {
            return self.set_extension_enabled(id, true);
        };
        if let Some(installer) = &self.installer {
            installer.enable_for_workspace(id, &ws_id)?;
        }
        let key = id.trim().to_ascii_lowercase();
        self.workspace_enablement
            .insert(key, ExtensionEnablementState::EnabledWorkspace);
        let mut updated = false;
        for item in &mut self.installed {
            if item.id.eq_ignore_ascii_case(id) {
                item.enabled = true;
                updated = true;
            }
        }
        self.status_message = Some(format!("Enabled {} (Workspace)", id));
        self.pending_extended_actions
            .push(ExtensionsExtendedAction::EnableForWorkspace {
                id: id.to_string(),
                workspace_id: ws_id,
            });
        Ok(updated)
    }

    pub fn disable_extension_for_workspace(&mut self, id: &str) -> Result<bool, MarketplaceError> {
        let Some(ws_id) = self.active_workspace_id.clone() else {
            return self.set_extension_enabled(id, false);
        };
        if let Some(installer) = &self.installer {
            installer.disable_for_workspace(id, &ws_id)?;
        }
        let key = id.trim().to_ascii_lowercase();
        self.workspace_enablement
            .insert(key, ExtensionEnablementState::DisabledWorkspace);
        let mut updated = false;
        for item in &mut self.installed {
            if item.id.eq_ignore_ascii_case(id) {
                item.enabled = false;
                updated = true;
            }
        }
        self.status_message = Some(format!("Disabled {} (Workspace)", id));
        self.pending_extended_actions
            .push(ExtensionsExtendedAction::DisableForWorkspace {
                id: id.to_string(),
                workspace_id: ws_id,
            });
        Ok(updated)
    }

    pub fn start_extension_bisect(&mut self) -> Result<ExtensionBisectSession, MarketplaceError> {
        let session = if let Some(installer) = &self.installer {
            let s = installer.start_bisect_session()?;
            self.refresh_installed();
            s
        } else {
            let enabled: Vec<String> = self
                .installed
                .iter()
                .filter(|e| e.enabled)
                .map(|e| e.id.clone())
                .collect();
            let disabled: Vec<String> = self
                .installed
                .iter()
                .filter(|e| !e.enabled)
                .map(|e| e.id.clone())
                .collect();
            ExtensionBisectSession::start(enabled, disabled)
        };
        self.status_message = Some(session.summary_message());
        self.bisect_session = Some(session.clone());
        self.pending_extended_actions
            .push(ExtensionsExtendedAction::BisectStart);
        Ok(session)
    }

    pub fn respond_extension_bisect(
        &mut self,
        response: BisectResponse,
    ) -> Result<ExtensionBisectSession, MarketplaceError> {
        let session = if let Some(installer) = &self.installer {
            let s = installer.respond_bisect_session(response)?;
            self.refresh_installed();
            s
        } else if let Some(mut s) = self.bisect_session.clone() {
            s.respond(response);
            s
        } else {
            return Err(MarketplaceError::NotFound(
                "No active Extension Bisect session".to_string(),
            ));
        };
        self.status_message = Some(session.summary_message());
        self.bisect_session = Some(session.clone());
        self.pending_extended_actions
            .push(ExtensionsExtendedAction::BisectRespond(response));
        Ok(session)
    }

    pub fn stop_extension_bisect(&mut self) -> Result<(), MarketplaceError> {
        if let Some(installer) = &self.installer {
            let _ = installer.stop_bisect_session()?;
            self.refresh_installed();
        }
        if let Some(mut s) = self.bisect_session.take() {
            s.stop();
            self.status_message = Some(s.summary_message());
        } else {
            self.status_message = Some("Extension Bisect stopped".to_string());
        }
        self.pending_extended_actions
            .push(ExtensionsExtendedAction::BisectStop);
        Ok(())
    }

    pub fn start_cpu_profile(&mut self) -> Result<(), String> {
        let profiler = self
            .profiler
            .get_or_insert_with(|| Arc::new(ExtHostProfiler::new()));
        profiler.start_cpu_profile(1_000)?;
        self.show_running_extensions = true;
        self.status_message = Some("Recording Extension Host CPU profile...".to_string());
        self.pending_extended_actions
            .push(ExtensionsExtendedAction::StartCpuProfile);
        Ok(())
    }

    pub fn stop_cpu_profile(&mut self) -> Result<String, String> {
        let profiler = self
            .profiler
            .as_ref()
            .ok_or_else(|| "No Extension Host profiler attached".to_string())?;
        let profile = profiler.stop_cpu_profile()?;
        let msg = format!(
            "CPU profile captured ({:.1} ms, {} samples)",
            profile.duration_us() as f64 / 1000.0,
            profile.samples.len()
        );
        self.status_message = Some(msg.clone());
        self.pending_extended_actions
            .push(ExtensionsExtendedAction::StopCpuProfile);
        Ok(msg)
    }

    pub fn export_cpu_profile_json(&self) -> Result<String, String> {
        self.profiler
            .as_ref()
            .ok_or_else(|| "No Extension Host profiler attached".to_string())?
            .export_cpuprofile_json()
    }

    pub fn has_pack_or_dependencies(&self, id: &str) -> bool {
        self.cached_metadata(id).is_some_and(|m| {
            !m.extension_pack.is_empty() || !m.extension_dependencies.is_empty()
        })
    }

    /// Install an extension together with its transitive `extensionPack` and
    /// `extensionDependencies` synchronously via the attached `ExtensionInstaller`.
    pub fn install_with_pack_sync(
        &mut self,
        namespace: &str,
        name: &str,
        pre_release: bool,
    ) -> Result<Vec<InstalledExtensionItem>, MarketplaceError> {
        let installer = Arc::clone(self.installer.as_ref().ok_or_else(|| {
            MarketplaceError::NotFound("No ExtensionInstaller configured".to_string())
        })?);
        let ns = namespace.to_string();
        let nm = name.to_string();
        let root_id = ExtensionInstaller::extension_id(namespace, name);
        self.is_loading = true;
        self.mark_installing(&root_id, true);
        let installer_bg = Arc::clone(&installer);
        let res = block_on_future(async move {
            installer_bg.install_with_pack(&ns, &nm, pre_release).await
        });
        self.is_loading = false;
        self.mark_installing(&root_id, false);
        let loaded_vec = res?;
        let ws = self.active_workspace_id.as_deref();
        let items: Vec<InstalledExtensionItem> = loaded_vec
            .iter()
            .map(|ext| {
                let id = ExtensionInstaller::extension_id(
                    &ext.manifest.publisher,
                    &ext.manifest.name,
                );
                InstalledExtensionItem::from_loaded(ext, installer.is_enabled_in_workspace(&id, ws))
            })
            .collect();
        self.refresh_installed();
        self.status_message = Some(format!(
            "Installed {} ({} extension(s) in pack)",
            root_id,
            items.len()
        ));
        Ok(items)
    }

    /// Install a specific version (optionally pinning it against auto-updates for rollback).
    pub fn install_specific_version_sync(
        &mut self,
        namespace: &str,
        name: &str,
        version: &str,
        pin_for_rollback: bool,
    ) -> Result<InstalledExtensionItem, MarketplaceError> {
        let installer = Arc::clone(self.installer.as_ref().ok_or_else(|| {
            MarketplaceError::NotFound("No ExtensionInstaller configured".to_string())
        })?);
        let ns = namespace.to_string();
        let nm = name.to_string();
        let ver = version.to_string();
        let ext_id = ExtensionInstaller::extension_id(namespace, name);
        self.is_loading = true;
        self.mark_installing(&ext_id, true);
        let installer_bg = Arc::clone(&installer);
        let res = block_on_future(async move {
            installer_bg
                .install_specific_version(&ns, &nm, &ver, pin_for_rollback)
                .await
        });
        self.is_loading = false;
        self.mark_installing(&ext_id, false);
        let loaded = res?;
        let id = ExtensionInstaller::extension_id(
            &loaded.manifest.publisher,
            &loaded.manifest.name,
        );
        let enabled = installer.is_enabled_in_workspace(&id, self.active_workspace_id.as_deref());
        let item = InstalledExtensionItem::from_loaded(&loaded, enabled);
        self.refresh_installed();
        self.status_message = Some(if pin_for_rollback {
            format!("Installed {} v{} (pinned)", id, loaded.manifest.version)
        } else {
            format!("Installed {} v{}", id, loaded.manifest.version)
        });
        Ok(item)
    }

    /// Append a subsequent page of marketplace search results, deduplicating by lowercase ID.
    pub fn append_marketplace_page(&mut self, query: &str, response: SearchResponse) {
        if self.search_query != query {
            return;
        }
        let fetched = response.extensions.len();
        let installed_ids = self.installed_id_set();
        let mut seen: HashSet<String> = self
            .marketplace_results
            .iter()
            .map(|item| item.id.to_ascii_lowercase())
            .collect();
        for meta in response.extensions {
            let key = meta.id().to_ascii_lowercase();
            self.metadata_cache.insert(key.clone(), meta.clone());
            if seen.insert(key) {
                self.marketplace_results
                    .push(MarketplaceExtensionItem::from_metadata(&meta, &installed_ids));
            }
        }
        self.current_offset = self.current_offset.saturating_add(fetched);
        self.total_marketplace_results = response
            .total_size
            .max(self.marketplace_results.len());
        self.has_more_results = fetched > 0 && self.current_offset < self.total_marketplace_results;
        self.is_loading_more = false;
        self.is_loading = false;
    }

    /// Load the next marketplace search page asynchronously (appending deduplicated items).
    pub async fn load_next_page(&mut self) -> Result<usize, MarketplaceError> {
        if !self.has_more_results || self.is_loading_more {
            return Ok(0);
        }
        let query = self.search_query.clone();
        let parsed = ParsedExtensionQuery::parse(&query);
        if !parsed.should_query_remote_marketplace() {
            self.has_more_results = false;
            return Ok(0);
        }
        let Some(client) = self.effective_client() else {
            self.has_more_results = false;
            return Ok(0);
        };
        let offset = self.current_offset;
        let size = self.page_size.max(1);
        self.is_loading_more = true;
        let res = client.search_query(&query, Some(size), Some(offset)).await;
        match res {
            Ok(page) => {
                let count = page.items.len();
                let resp = SearchResponse {
                    total_size: page.total_size,
                    extensions: page.items,
                };
                self.append_marketplace_page(&query, resp);
                Ok(count)
            }
            Err(err) => {
                self.is_loading_more = false;
                Err(err)
            }
        }
    }

    /// Load the next marketplace page synchronously (or emit `LoadNextPage` in `async_mode`).
    pub fn load_next_page_sync(&mut self) -> Result<usize, MarketplaceError> {
        if !self.has_more_results || self.is_loading_more {
            return Ok(0);
        }
        if self.async_mode {
            self.is_loading_more = true;
            self.pending_extended_actions
                .push(ExtensionsExtendedAction::LoadNextPage {
                    query: self.search_query.clone(),
                    offset: self.current_offset,
                    page_size: self.page_size.max(1),
                });
            return Ok(0);
        }
        let query = self.search_query.clone();
        let Some(client) = self.effective_client() else {
            self.has_more_results = false;
            return Ok(0);
        };
        let offset = self.current_offset;
        let size = self.page_size.max(1);
        self.is_loading_more = true;
        let q_bg = query.clone();
        let res = block_on_future(async move {
            client.search_query(&q_bg, Some(size), Some(offset)).await
        });
        match res {
            Ok(page) => {
                let count = page.items.len();
                self.append_marketplace_page(
                    &query,
                    SearchResponse {
                        total_size: page.total_size,
                        extensions: page.items,
                    },
                );
                Ok(count)
            }
            Err(err) => {
                self.is_loading_more = false;
                Err(err)
            }
        }
    }

    fn trigger_infinite_scroll_if_needed(&mut self, viewport_h: f32) {
        if !self.has_more_results || self.is_loading_more || self.is_loading {
            return;
        }
        let content_h = self.compute_total_content_height();
        if content_h <= viewport_h {
            return;
        }
        if self.scroll_top + viewport_h + INFINITE_SCROLL_TRIGGER_PX >= content_h {
            let _ = self.load_next_page_sync();
        }
    }

    pub fn set_available_updates(&mut self, updates: Vec<ExtensionUpdateAvailable>) {
        self.available_updates.clear();
        for upd in updates {
            self.available_updates
                .insert(upd.id.to_ascii_lowercase(), upd.available_version);
        }
    }

    pub fn mark_pre_release(&mut self, id: &str, pre_release: bool) {
        let key = id.trim().to_ascii_lowercase();
        if pre_release {
            self.pre_release_ids.insert(key);
        } else {
            self.pre_release_ids.remove(&key);
        }
    }

    pub fn mark_installing(&mut self, id: &str, installing: bool) {
        let key = id.trim().to_ascii_lowercase();
        if installing {
            self.installing_ids.insert(key);
        } else {
            self.installing_ids.remove(&key);
        }
    }

    pub fn is_installing(&self, id: &str) -> bool {
        self.installing_ids.contains(&id.trim().to_ascii_lowercase())
    }

    pub fn cache_metadata(&mut self, meta: ExtensionMetadata) {
        self.metadata_cache
            .insert(meta.id().to_ascii_lowercase(), meta);
    }

    pub fn cached_metadata(&self, id: &str) -> Option<&ExtensionMetadata> {
        let key = id.trim().to_ascii_lowercase();
        self.metadata_cache
            .get(&key)
            .or_else(|| self.catalog.iter().find(|m| m.id().eq_ignore_ascii_case(id)))
    }

    pub fn is_extension_disabled_by_trust(&self, id: &str) -> bool {
        self.trust_disabled_ids.contains(&id.trim().to_ascii_lowercase())
    }

    pub fn sync_trust_disabled_from_loader(&mut self, is_trusted: bool, loader: &ExtensionLoader) {
        self.trust_disabled_ids.clear();
        if is_trusted {
            return;
        }
        for ext in loader.loaded_extensions() {
            if !ext.is_supported_in_untrusted_workspace() {
                self.trust_disabled_ids.insert(ext.id().to_ascii_lowercase());
            }
        }
    }

    pub fn sync_trust_disabled_from_snapshots(&mut self, is_trusted: bool, snapshots: &[ExtensionSnapshot]) {
        self.trust_disabled_ids.clear();
        if is_trusted {
            return;
        }
        for snap in snapshots {
            let cap = snap
                .package_json
                .get("capabilities")
                .and_then(|c| c.get("untrustedWorkspaces"))
                .and_then(|u| u.get("supported"));
            let supported = match cap {
                Some(serde_json::Value::Bool(true)) => true,
                Some(serde_json::Value::Bool(false)) => false,
                Some(serde_json::Value::String(s)) if s.eq_ignore_ascii_case("limited") => true,
                Some(serde_json::Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
                Some(serde_json::Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
                _ => snap
                    .package_json
                    .get("main")
                    .and_then(|m| m.as_str())
                    .is_none_or(|s| s.trim().is_empty()),
            };
            if !supported {
                self.trust_disabled_ids.insert(snap.id.to_ascii_lowercase());
            }
        }
    }

    pub fn open_detail(&mut self, id: &str) {
        self.selected_id = Some(id.to_string());
        self.last_action = Some(ExtensionsViewAction::OpenDetail(id.to_string()));
    }

    /// Schedule a debounced remote search (fired later by [`take_due_debounced_search`]).
    pub fn schedule_debounced_search(&mut self) {
        self.pending_search_deadline = Some(Instant::now() + self.debounce_duration);
    }

    pub fn cancel_debounced_search(&mut self) {
        self.pending_search_deadline = None;
    }

    /// Return the current search query if the debounce interval has elapsed, clearing the timer.
    pub fn take_due_debounced_search(&mut self) -> Option<String> {
        let deadline = self.pending_search_deadline?;
        if Instant::now() >= deadline {
            self.pending_search_deadline = None;
            Some(self.search_query.clone())
        } else {
            None
        }
    }

    /// Remaining wait time until a pending debounced search fires (useful for event-loop timers).
    pub fn next_debounce_deadline(&self) -> Option<Instant> {
        self.pending_search_deadline
    }

    fn installed_id_set(&self) -> HashSet<String> {
        self.installed
            .iter()
            .map(|ext| ext.id.to_ascii_lowercase())
            .collect()
    }

    fn sync_installed_flags(&mut self) {
        let installed_ids = self.installed_id_set();
        for item in &mut self.marketplace_results {
            item.is_installed = installed_ids.contains(&item.id.to_ascii_lowercase());
        }
    }

    /// Reload installed extensions from `self.installer` (if present), syncing workspace
    /// enablement, rollback-pinned versions, persisted bisect state, and `is_installed` badges.
    pub fn refresh_installed(&mut self) {
        if let Some(installer) = &self.installer {
            let loaded = installer.list_installed();
            let ws = self.active_workspace_id.as_deref();
            self.workspace_enablement.clear();
            let mut items: Vec<InstalledExtensionItem> = loaded
                .iter()
                .map(|ext| {
                    let id = ExtensionInstaller::extension_id(
                        &ext.manifest.publisher,
                        &ext.manifest.name,
                    );
                    let state = installer.enablement_state(&id, ws);
                    self.workspace_enablement
                        .insert(id.to_ascii_lowercase(), state);
                    if !ext.is_supported_in_untrusted_workspace() {
                        self.workspace_unsupported_ids
                            .insert(id.to_ascii_lowercase());
                    }
                    InstalledExtensionItem::from_loaded(ext, state.is_enabled())
                })
                .collect();
            items.sort_by(|a, b| {
                a.display_name
                    .to_ascii_lowercase()
                    .cmp(&b.display_name.to_ascii_lowercase())
                    .then_with(|| a.id.to_ascii_lowercase().cmp(&b.id.to_ascii_lowercase()))
            });
            self.installed = items;
            self.pinned_versions = installer.load_pinned_versions().into_iter().collect();
            if self.bisect_session.is_none() {
                if let Ok(Some(session)) = installer.load_bisect_session() {
                    self.bisect_session = Some(session);
                }
            }
        }
        self.sync_installed_flags();
    }

    pub fn parsed_query(&self) -> ParsedExtensionQuery {
        ParsedExtensionQuery::parse(&self.search_query)
    }

    /// Resolve recommended extension items (from `recommended_extensions`) for the `RECOMMENDED` section.
    pub fn filtered_recommended(&self) -> Vec<MarketplaceExtensionItem> {
        if self.recommended_extensions.is_empty() {
            return Vec::new();
        }
        let parsed = self.parsed_query();
        if parsed.only_installed || parsed.popular {
            return Vec::new();
        }
        let installed_ids = self.installed_id_set();
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for rec_id in &self.recommended_extensions {
            let trimmed = rec_id.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = trimmed.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                continue;
            }
            let item = if let Some(meta) = self.cached_metadata(trimmed) {
                MarketplaceExtensionItem::from_metadata(meta, &installed_ids)
            } else {
                let (ns, nm) = trimmed
                    .split_once('.')
                    .map(|(p, n)| (p.to_string(), n.to_string()))
                    .unwrap_or_else(|| (String::new(), trimmed.to_string()));
                MarketplaceExtensionItem {
                    id: trimmed.to_string(),
                    namespace: ns.clone(),
                    name: nm.clone(),
                    version: String::new(),
                    display_name: nm,
                    description: "Workspace recommended extension".to_string(),
                    download_url: None,
                    is_installed: installed_ids.contains(&key),
                    publisher_display: ns,
                    verified: false,
                    download_count: None,
                    average_rating: None,
                    categories: Vec::new(),
                }
            };
            if !parsed.terms.is_empty() {
                let matches = parsed.terms.iter().all(|term| {
                    let tl = term.to_ascii_lowercase();
                    item.id.to_ascii_lowercase().contains(&tl)
                        || item.display_name.to_ascii_lowercase().contains(&tl)
                        || item.description.to_ascii_lowercase().contains(&tl)
                });
                if !matches {
                    continue;
                }
            }
            if !parsed.ids.is_empty() && !parsed.ids.contains(&key) {
                continue;
            }
            items.push(item);
        }
        items
    }

    fn show_recommended_section(&self, parsed: &ParsedExtensionQuery) -> bool {
        if self.show_running_extensions {
            return false;
        }
        if parsed.only_recommended {
            return true;
        }
        !parsed.only_installed
            && !parsed.popular
            && !parsed.recently_published
            && !parsed.featured
            && parsed.terms.is_empty()
            && parsed.categories.is_empty()
            && parsed.tags.is_empty()
            && parsed.ids.is_empty()
            && parsed.file_extensions.is_empty()
            && !self.recommended_extensions.is_empty()
    }

    pub fn filtered_installed(&self) -> Vec<&InstalledExtensionItem> {
        let parsed = self.parsed_query();
        if parsed.popular || parsed.only_recommended || parsed.recently_published {
            return Vec::new();
        }

        let mut list: Vec<&InstalledExtensionItem> = self
            .installed
            .iter()
            .filter(|ext| {
                let id_low = ext.id.to_ascii_lowercase();
                if parsed.only_enabled && !ext.enabled {
                    return false;
                }
                if parsed.only_disabled && ext.enabled {
                    return false;
                }
                if parsed.only_updates && !self.available_updates.contains_key(&id_low) {
                    return false;
                }
                if parsed.only_builtin && !self.builtin_ids.contains(&id_low) {
                    return false;
                }
                if parsed.only_workspace_unsupported
                    && !self.workspace_unsupported_ids.contains(&id_low)
                    && !self.trust_disabled_ids.contains(&id_low)
                {
                    return false;
                }
                if !parsed.ids.is_empty() && !parsed.ids.contains(&id_low) {
                    return false;
                }
                if !parsed.categories.is_empty() {
                    let matches_cat = self.cached_metadata(&ext.id).is_some_and(|m| {
                        parsed.categories.iter().all(|wanted| {
                            let wl = wanted.to_ascii_lowercase();
                            m.categories
                                .iter()
                                .any(|c| c.to_ascii_lowercase().contains(&wl))
                        })
                    });
                    if !matches_cat {
                        return false;
                    }
                }
                if !parsed.tags.is_empty() {
                    let matches_tag = self.cached_metadata(&ext.id).is_some_and(|m| {
                        parsed
                            .tags
                            .iter()
                            .all(|t| m.tags.iter().any(|mt| mt.eq_ignore_ascii_case(t)))
                    });
                    if !matches_tag {
                        return false;
                    }
                }
                if !parsed.file_extensions.is_empty() {
                    let matches_ext = parsed.file_extensions.iter().any(|fe| {
                        map_file_extension_to_recommendations(fe)
                            .iter()
                            .any(|rec| rec.eq_ignore_ascii_case(&id_low))
                    });
                    if !matches_ext {
                        return false;
                    }
                }
                if parsed.terms.is_empty() {
                    return true;
                }
                let disp = ext.display_name.to_ascii_lowercase();
                let pub_l = ext.publisher.to_ascii_lowercase();
                let nm = ext.name.to_ascii_lowercase();
                let desc = ext.description.to_ascii_lowercase();
                parsed.terms.iter().all(|t| {
                    let tl = t.to_ascii_lowercase();
                    id_low.contains(&tl)
                        || disp.contains(&tl)
                        || pub_l.contains(&tl)
                        || nm.contains(&tl)
                        || desc.contains(&tl)
                })
            })
            .collect();

        if let Some(sk) = parsed.sort_key.as_deref() {
            match sk {
                "name" => list.sort_by(|a, b| {
                    a.display_name
                        .to_ascii_lowercase()
                        .cmp(&b.display_name.to_ascii_lowercase())
                }),
                "installs" => list.sort_by_key(|a| {
                    std::cmp::Reverse(
                        self.cached_metadata(&a.id)
                            .and_then(|m| m.download_count)
                            .unwrap_or(0),
                    )
                }),
                "rating" => list.sort_by(|a, b| {
                    let ra = self
                        .cached_metadata(&a.id)
                        .and_then(|m| m.average_rating)
                        .unwrap_or(0.0);
                    let rb = self
                        .cached_metadata(&b.id)
                        .and_then(|m| m.average_rating)
                        .unwrap_or(0.0);
                    rb.partial_cmp(&ra).unwrap_or(std::cmp::Ordering::Equal)
                }),
                _ => {}
            }
        }
        list
    }

    pub fn filtered_marketplace(&self) -> Vec<&MarketplaceExtensionItem> {
        let parsed = self.parsed_query();
        if parsed.only_installed {
            return Vec::new();
        }
        if parsed.only_recommended {
            let rec_lower: HashSet<String> = self
                .recommended_extensions
                .iter()
                .map(|r| r.trim().to_ascii_lowercase())
                .collect();
            return self
                .marketplace_results
                .iter()
                .filter(|ext| {
                    rec_lower.contains(&ext.id.to_ascii_lowercase())
                        && parsed.terms.iter().all(|term| {
                            let tl = term.to_ascii_lowercase();
                            ext.id.to_ascii_lowercase().contains(&tl)
                                || ext.display_name.to_ascii_lowercase().contains(&tl)
                                || ext.description.to_ascii_lowercase().contains(&tl)
                        })
                })
                .collect();
        }

        let no_local_filters = parsed.terms.is_empty()
            && parsed.categories.is_empty()
            && parsed.tags.is_empty()
            && parsed.ids.is_empty()
            && parsed.file_extensions.is_empty()
            && !parsed.featured;
        if no_local_filters || self.live_search_query.as_deref() == Some(self.search_query.as_str())
        {
            return self.marketplace_results.iter().collect();
        }
        self.marketplace_results
            .iter()
            .filter(|ext| {
                let id_low = ext.id.to_ascii_lowercase();
                if !parsed.ids.is_empty() && !parsed.ids.contains(&id_low) {
                    return false;
                }
                if !parsed.categories.is_empty()
                    && !parsed.categories.iter().all(|cat| {
                        let cl = cat.to_ascii_lowercase();
                        ext.categories
                            .iter()
                            .any(|c| c.to_ascii_lowercase().contains(&cl))
                    })
                {
                    return false;
                }
                if !parsed.tags.is_empty() {
                    let ok = self.cached_metadata(&ext.id).is_some_and(|m| {
                        parsed
                            .tags
                            .iter()
                            .all(|t| m.tags.iter().any(|mt| mt.eq_ignore_ascii_case(t)))
                    });
                    if !ok {
                        return false;
                    }
                }
                if !parsed.file_extensions.is_empty() {
                    let ok = parsed.file_extensions.iter().any(|fe| {
                        map_file_extension_to_recommendations(fe)
                            .iter()
                            .any(|rec| rec.eq_ignore_ascii_case(&id_low))
                    });
                    if !ok {
                        return false;
                    }
                }
                if parsed.featured && !ext.verified {
                    return false;
                }
                parsed.terms.iter().all(|term| {
                    let tl = term.to_ascii_lowercase();
                    id_low.contains(&tl)
                        || ext.display_name.to_ascii_lowercase().contains(&tl)
                        || ext.namespace.to_ascii_lowercase().contains(&tl)
                        || ext.name.to_ascii_lowercase().contains(&tl)
                        || ext.description.to_ascii_lowercase().contains(&tl)
                })
            })
            .collect()
    }

    /// Update marketplace results from a live (or mocked) API response, caching rich metadata
    /// and updating pagination cursor fields (`current_offset`, `total_marketplace_results`, `has_more_results`).
    pub fn set_marketplace_results(&mut self, response: SearchResponse) {
        let installed_ids = self.installed_id_set();
        let fetched = response.extensions.len();
        let total = response.total_size.max(fetched);
        for meta in &response.extensions {
            self.metadata_cache
                .insert(meta.id().to_ascii_lowercase(), meta.clone());
        }
        self.marketplace_results = response
            .extensions
            .iter()
            .map(|meta| MarketplaceExtensionItem::from_metadata(meta, &installed_ids))
            .collect();
        self.current_offset = fetched;
        self.total_marketplace_results = total;
        self.has_more_results = fetched > 0 && fetched < total;
        self.is_loading_more = false;
        self.live_search_query = Some(self.search_query.clone());
        self.is_offline_fallback = false;
    }

    /// Update marketplace results for a specific query string (called on async search completion).
    pub fn apply_live_search_response(&mut self, query: &str, response: SearchResponse) {
        if self.search_query != query {
            return;
        }
        let count = response.extensions.len();
        self.set_marketplace_results(response);
        self.has_loaded_live_marketplace = true;
        self.is_loading = false;
        self.is_offline_fallback = false;
        if query.trim().is_empty() || query.trim().eq_ignore_ascii_case("@popular") {
            self.status_message = if count > 0 {
                None
            } else {
                Some("No marketplace extensions found".to_string())
            };
        } else {
            self.status_message = Some(format!("Found {} extension(s)", count));
        }
    }

    /// Apply a graceful offline fallback when the live marketplace request fails.
    pub fn apply_offline_search_fallback(&mut self, query: &str, reason: &str) {
        if self.search_query != query {
            return;
        }
        let parsed = ParsedExtensionQuery::parse(query);
        let fallback = filter_curated_for_parsed(&self.catalog, &parsed);
        let installed_ids = self.installed_id_set();
        self.marketplace_results = fallback
            .extensions
            .iter()
            .map(|meta| MarketplaceExtensionItem::from_metadata(meta, &installed_ids))
            .collect();
        self.live_search_query = None;
        self.current_offset = self.marketplace_results.len();
        self.total_marketplace_results = self.marketplace_results.len();
        self.has_more_results = false;
        self.is_loading_more = false;
        self.is_loading = false;
        self.is_offline_fallback = true;
        self.status_message = Some(format!("Offline — showing built-in catalog ({})", reason));
    }

    /// Focus the marketplace search input box, optionally selecting any existing query.
    pub fn focus_search(&mut self, select_all: bool) {
        self.search_focused = true;
        self.filter_menu_open = false;
        self.more_menu_open = false;
        if select_all {
            self.search_input.select_all(&self.search_query);
        } else {
            self.search_input.move_to_end(&self.search_query);
        }
    }

    /// Filter the local curated catalog using `query`, schedule debounced live search,
    /// and emit `ExtensionsViewAction::Search`.
    pub fn apply_search_query(&mut self, query: &str) {
        self.search_query = query.to_string();
        self.search_input.clamp_state(&self.search_query);
        self.scroll_top = 0.0;
        self.live_search_query = None;

        let parsed = ParsedExtensionQuery::parse(query);
        let installed_ids = self.installed_id_set();
        let fallback = filter_curated_for_parsed(&self.catalog, &parsed);
        self.marketplace_results = fallback
            .extensions
            .iter()
            .map(|m| MarketplaceExtensionItem::from_metadata(m, &installed_ids))
            .collect();
        self.current_offset = self.marketplace_results.len();
        self.total_marketplace_results = self.marketplace_results.len();
        self.has_more_results = false;
        self.is_loading_more = false;
        if self.async_mode && parsed.should_query_remote_marketplace() {
            self.schedule_debounced_search();
        } else {
            self.cancel_debounced_search();
            if !parsed.should_query_remote_marketplace() {
                self.is_loading = false;
                self.is_offline_fallback = false;
                if matches!(
                    self.status_message.as_deref(),
                    Some("Searching marketplace..." | "Refreshing extensions...")
                ) {
                    self.status_message = None;
                }
            }
        }
        self.last_action = Some(ExtensionsViewAction::Search(query.to_string()));
    }

    fn set_query_from_preset(&mut self, preset: &str) {
        self.search_query = preset.to_string();
        self.search_input.move_to_end(&self.search_query);
        self.scroll_top = 0.0;
        self.live_search_query = None;
        self.filter_menu_open = false;
        self.more_menu_open = false;
        let parsed = ParsedExtensionQuery::parse(preset);
        let installed_ids = self.installed_id_set();
        let fallback = filter_curated_for_parsed(&self.catalog, &parsed);
        self.marketplace_results = fallback
            .extensions
            .iter()
            .map(|m| MarketplaceExtensionItem::from_metadata(m, &installed_ids))
            .collect();
        self.cancel_debounced_search();
        if self.async_mode {
            if parsed.should_query_remote_marketplace() {
                self.is_loading = true;
                self.status_message = Some("Searching marketplace...".to_string());
                self.last_action = Some(ExtensionsViewAction::ExecuteSearch(preset.to_string()));
            } else {
                self.is_loading = false;
                self.status_message = None;
                self.last_action = Some(ExtensionsViewAction::Search(preset.to_string()));
            }
        } else if parsed.should_query_remote_marketplace() && self.effective_client().is_some() {
            let _ = self.execute_search_sync();
        } else {
            self.last_action = Some(ExtensionsViewAction::Search(preset.to_string()));
        }
    }

    /// Enable or disable an installed extension, persisting `.disabled.json` if an installer is attached.
    pub fn set_extension_enabled(
        &mut self,
        id: &str,
        enabled: bool,
    ) -> Result<bool, MarketplaceError> {
        if let Some(installer) = &self.installer {
            installer.set_enabled(id, enabled)?;
        }

        let mut updated = false;
        for item in &mut self.installed {
            if item.id.eq_ignore_ascii_case(id) {
                item.enabled = enabled;
                updated = true;
            }
        }

        if updated {
            self.status_message = Some(if enabled {
                format!("Enabled {}", id)
            } else {
                format!("Disabled {}", id)
            });
            self.last_action = Some(if enabled {
                ExtensionsViewAction::Enable { id: id.to_string() }
            } else {
                ExtensionsViewAction::Disable { id: id.to_string() }
            });
        }

        Ok(updated)
    }

    /// Uninstall an extension by ID (`<publisher>.<name>` or `<name>`).
    pub fn uninstall_extension(&mut self, id: &str) -> Result<bool, MarketplaceError> {
        let removed = if let Some(installer) = &self.installer {
            let (publisher, name) = if let Some(existing) = self
                .installed
                .iter()
                .find(|item| item.id.eq_ignore_ascii_case(id))
            {
                (existing.publisher.clone(), existing.name.clone())
            } else if let Some((p, n)) = id.split_once('.') {
                (p.to_string(), n.to_string())
            } else {
                (String::new(), id.to_string())
            };
            let ok = installer.uninstall(&publisher, &name)?;
            self.refresh_installed();
            ok
        } else {
            let before = self.installed.len();
            self.installed
                .retain(|item| !item.id.eq_ignore_ascii_case(id));
            self.sync_installed_flags();
            self.installed.len() != before
        };

        if removed {
            if self
                .selected_id
                .as_deref()
                .is_some_and(|sel| sel.eq_ignore_ascii_case(id))
            {
                self.selected_id = None;
            }
            self.status_message = Some(format!("Uninstalled {}", id));
            self.last_action = Some(ExtensionsViewAction::Uninstall { id: id.to_string() });
        }

        Ok(removed)
    }

    /// Install an extension directly from `.vsix` bytes via the attached `ExtensionInstaller`.
    pub fn install_from_vsix_bytes(
        &mut self,
        vsix_bytes: &[u8],
    ) -> Result<InstalledExtensionItem, MarketplaceError> {
        let installer = self.installer.as_ref().ok_or_else(|| {
            MarketplaceError::NotFound("No ExtensionInstaller configured".to_string())
        })?;
        let loaded = installer.install_from_vsix(vsix_bytes, None)?;
        let id = ExtensionInstaller::extension_id(
            &loaded.manifest.publisher,
            &loaded.manifest.name,
        );
        let enabled = installer.is_enabled(&id);
        let item = InstalledExtensionItem::from_loaded(&loaded, enabled);
        self.refresh_installed();
        self.status_message = Some(format!("Installed {}", item.id));
        Ok(item)
    }

    pub fn effective_client(&self) -> Option<Arc<MarketplaceClient>> {
        self.client
            .clone()
            .or_else(|| self.installer.as_ref().map(|i| Arc::clone(i.client())))
    }

    /// Execute a marketplace search asynchronously via `client` (or fall back to the curated catalog).
    pub async fn execute_search(&mut self) -> Result<SearchResponse, MarketplaceError> {
        self.is_loading = true;
        self.scroll_top = 0.0;
        let query = self.search_query.clone();
        let parsed = ParsedExtensionQuery::parse(&query);

        let res = if !parsed.should_query_remote_marketplace() {
            Ok(filter_curated_for_parsed(&self.catalog, &parsed))
        } else if let Some(client) = self.effective_client() {
            let page_sz = self.page_size.max(1);
            client
                .search_with_options(
                    &parsed.keywords,
                    parsed.category.as_deref(),
                    parsed.sort_by.as_deref(),
                    parsed.sort_order.as_deref(),
                    Some(page_sz),
                    Some(0),
                )
                .await
        } else {
            Ok(search_curated_catalog(&parsed.keywords))
        };

        self.is_loading = false;
        match res {
            Ok(response) => {
                let count = response.extensions.len();
                self.set_marketplace_results(response.clone());
                self.has_loaded_live_marketplace = true;
                self.status_message = Some(format!("Found {} extension(s)", count));
                self.last_action = Some(ExtensionsViewAction::Search(query));
                Ok(response)
            }
            Err(err) => {
                let fallback = filter_curated_for_parsed(&self.catalog, &parsed);
                self.set_marketplace_results(fallback);
                self.live_search_query = None;
                self.is_offline_fallback = true;
                self.status_message = Some(format!("Offline search fallback ({})", err));
                self.last_action = Some(ExtensionsViewAction::Search(query));
                Err(err)
            }
        }
    }

    /// Execute a marketplace install asynchronously via `self.installer`.
    pub async fn execute_install(
        &mut self,
        namespace: &str,
        name: &str,
        version: Option<&str>,
    ) -> Result<InstalledExtensionItem, MarketplaceError> {
        let installer = Arc::clone(self.installer.as_ref().ok_or_else(|| {
            MarketplaceError::NotFound("No ExtensionInstaller configured".to_string())
        })?);

        let ext_id = ExtensionInstaller::extension_id(namespace, name);
        self.is_loading = true;
        self.mark_installing(&ext_id, true);
        let loaded = installer
            .install_from_marketplace(namespace, name, version)
            .await;
        self.is_loading = false;
        self.mark_installing(&ext_id, false);

        let loaded = loaded?;
        let id = ExtensionInstaller::extension_id(
            &loaded.manifest.publisher,
            &loaded.manifest.name,
        );
        let enabled = installer.is_enabled(&id);
        let item = InstalledExtensionItem::from_loaded(&loaded, enabled);
        self.refresh_installed();
        self.selected_id = Some(item.id.clone());
        self.status_message = Some(format!("Installed {}", item.id));
        self.last_action = Some(ExtensionsViewAction::Install {
            namespace: namespace.to_string(),
            name: name.to_string(),
            version: version.map(|v| v.to_string()),
        });
        Ok(item)
    }

    /// Execute search synchronously (panic-safe inside an active `#[tokio::test]` runtime).
    pub fn execute_search_sync(&mut self) -> Result<SearchResponse, MarketplaceError> {
        let query = self.search_query.clone();
        let parsed = ParsedExtensionQuery::parse(&query);
        if !parsed.should_query_remote_marketplace() {
            let resp = filter_curated_for_parsed(&self.catalog, &parsed);
            self.set_marketplace_results(resp.clone());
            self.status_message = None;
            self.last_action = Some(ExtensionsViewAction::Search(query));
            return Ok(resp);
        }
        if let Some(client) = self.effective_client() {
            self.is_loading = true;
            self.scroll_top = 0.0;
            let kw = parsed.keywords.clone();
            let cat = parsed.category.clone();
            let sb = parsed.sort_by.clone();
            let so = parsed.sort_order.clone();
            let page_sz = self.page_size.max(1);
            let res = block_on_future(async move {
                client
                    .search_with_options(
                        &kw,
                        cat.as_deref(),
                        sb.as_deref(),
                        so.as_deref(),
                        Some(page_sz),
                        Some(0),
                    )
                    .await
            });
            self.is_loading = false;

            match res {
                Ok(response) => {
                    let count = response.extensions.len();
                    self.set_marketplace_results(response.clone());
                    self.has_loaded_live_marketplace = true;
                    self.status_message = Some(format!("Found {} extension(s)", count));
                    self.last_action = Some(ExtensionsViewAction::Search(self.search_query.clone()));
                    Ok(response)
                }
                Err(err) => {
                    let fallback = filter_curated_for_parsed(&self.catalog, &parsed);
                    self.set_marketplace_results(fallback);
                    self.live_search_query = None;
                    self.is_offline_fallback = true;
                    self.status_message = Some(format!("Offline search fallback ({})", err));
                    self.last_action = Some(ExtensionsViewAction::Search(self.search_query.clone()));
                    Err(err)
                }
            }
        } else {
            self.apply_search_query(&query);
            let resp = filter_curated_for_parsed(&self.catalog, &parsed);
            self.status_message = Some(format!("Found {} extension(s)", resp.extensions.len()));
            Ok(resp)
        }
    }

    /// Execute install synchronously (panic-safe inside an active `#[tokio::test]` runtime).
    pub fn execute_install_sync(
        &mut self,
        namespace: &str,
        name: &str,
        version: Option<&str>,
    ) -> Result<InstalledExtensionItem, MarketplaceError> {
        let installer = Arc::clone(self.installer.as_ref().ok_or_else(|| {
            MarketplaceError::NotFound("No ExtensionInstaller configured".to_string())
        })?);
        let installer_arc = Arc::clone(&installer);
        let ns = namespace.to_string();
        let nm = name.to_string();
        let ver = version.map(|v| v.to_string());
        let ext_id = ExtensionInstaller::extension_id(namespace, name);

        self.is_loading = true;
        self.mark_installing(&ext_id, true);
        let res = block_on_future(async move {
            installer_arc
                .install_from_marketplace(&ns, &nm, ver.as_deref())
                .await
        });
        self.is_loading = false;
        self.mark_installing(&ext_id, false);

        let loaded = res?;
        let id = ExtensionInstaller::extension_id(
            &loaded.manifest.publisher,
            &loaded.manifest.name,
        );
        let enabled = installer.is_enabled(&id);
        let item = InstalledExtensionItem::from_loaded(&loaded, enabled);
        self.refresh_installed();
        self.selected_id = Some(item.id.clone());
        self.status_message = Some(format!("Installed {}", item.id));
        self.last_action = Some(ExtensionsViewAction::Install {
            namespace: namespace.to_string(),
            name: name.to_string(),
            version: version.map(|v| v.to_string()),
        });
        Ok(item)
    }

    fn row_height() -> f32 {
        60.0
    }

    fn bisect_banner_height(&self) -> f32 {
        if self.bisect_session.is_some() {
            54.0
        } else {
            0.0
        }
    }

    fn compute_total_content_height(&self) -> f32 {
        if self.show_running_extensions {
            let act_cnt = self
                .profiler
                .as_ref()
                .map(|p| p.snapshot().activations.len())
                .unwrap_or(0);
            let cpu_cnt = self
                .profiler
                .as_ref()
                .map(|p| p.top_cpu_extensions(10).len())
                .unwrap_or(0);
            return 90.0 + (act_cnt.max(1) as f32 * 22.0) + (cpu_cnt as f32 * 22.0) + 32.0;
        }
        let section_h = 24.0;
        let row_h = Self::row_height();
        let parsed = self.parsed_query();
        let show_installed = !parsed.popular && !parsed.only_recommended && !parsed.recently_published;
        let show_recommended = self.show_recommended_section(&parsed);
        let show_marketplace = !parsed.only_installed && !parsed.only_recommended;

        let installed_count = self.filtered_installed().len();
        let recommended_count = if show_recommended {
            self.filtered_recommended().len()
        } else {
            0
        };
        let marketplace_count = self.filtered_marketplace().len();

        let mut total = self.bisect_banner_height();
        if show_installed {
            total += section_h;
            if !self.installed_collapsed {
                total += if installed_count == 0 {
                    24.0
                } else {
                    installed_count as f32 * row_h
                };
            }
        }
        if show_recommended {
            total += section_h;
            if !self.recommended_collapsed {
                total += if recommended_count == 0 {
                    24.0
                } else {
                    recommended_count as f32 * row_h
                };
            }
        }
        if show_marketplace {
            total += section_h;
            if !self.marketplace_collapsed {
                total += if marketplace_count == 0 {
                    24.0
                } else {
                    marketplace_count as f32 * row_h
                };
                if self.has_more_results || self.is_loading_more {
                    total += 28.0;
                }
            }
        }
        total
    }

    fn push_clipped_target(
        targets: &mut Vec<(Rect, ExtensionsClickTarget)>,
        rect: Rect,
        clip: Rect,
        target: ExtensionsClickTarget,
    ) {
        if let Some(clipped) = rect.intersect(&clip) {
            if clipped.width() > 0.0 && clipped.height() > 0.0 {
                targets.push((clipped, target));
            }
        }
    }

    pub fn compute_layout(&self, bounds: Rect) -> ExtensionsSidebarLayout {
        let header_h = 28.0;
        let input_h = 26.0;
        let safe_bounds = if bounds.is_finite()
            && (bounds.min_y() + header_h + input_h + 6.0).is_finite()
        {
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), bounds.height())
        } else {
            Rect::zero()
        };

        let mut cur_y = safe_bounds.min_y() + header_h;

        let search_rect = Rect::from_xywh(
            safe_bounds.min_x() + 8.0,
            cur_y,
            (safe_bounds.width() - 16.0).max(0.0),
            input_h,
        );
        cur_y += input_h + 6.0;

        let footer_h = if self.status_message.is_some() || self.is_loading {
            22.0
        } else {
            0.0
        };
        let body_h = (safe_bounds.max_y() - cur_y - footer_h).max(0.0);
        let body_rect = Rect::from_xywh(safe_bounds.min_x(), cur_y, safe_bounds.width(), body_h);

        let parsed = self.parsed_query();
        let show_installed =
            !self.show_running_extensions && !parsed.popular && !parsed.only_recommended && !parsed.recently_published;
        let show_recommended = self.show_recommended_section(&parsed);
        let show_marketplace =
            !self.show_running_extensions && !parsed.only_installed && !parsed.only_recommended;

        let installed_items = self.filtered_installed();
        let recommended_items = if show_recommended {
            self.filtered_recommended()
        } else {
            Vec::new()
        };
        let marketplace_items = self.filtered_marketplace();
        let total_h = self.compute_total_content_height();

        let max_scroll = (total_h - body_h).max(0.0);
        let max_scroll = if max_scroll.is_finite() { max_scroll } else { 0.0 };
        let safe_scroll_top = if self.scroll_top.is_finite() {
            self.scroll_top
        } else {
            0.0
        };
        let scroll = safe_scroll_top.clamp(0.0, max_scroll);

        let section_h = 24.0;
        let row_h = Self::row_height();
        let mut y = body_rect.min_y() - scroll + self.bisect_banner_height();

        let clamp_body_y = |val: f32| -> f32 {
            let min_y = body_rect.min_y();
            let max_y = body_rect.max_y();
            if val.is_finite() && min_y.is_finite() && max_y.is_finite() && min_y <= max_y {
                val.clamp(min_y, max_y)
            } else if min_y.is_finite() {
                min_y
            } else {
                0.0
            }
        };

        let (installed_header_rect, installed_list_rect, installed_rows) = if show_installed {
            let hdr = Rect::from_xywh(safe_bounds.min_x(), y, safe_bounds.width(), section_h);
            y += section_h;
            let body_start = y;
            let mut rows = Vec::new();
            if !self.installed_collapsed {
                if installed_items.is_empty() {
                    y += 24.0;
                } else {
                    for item in &installed_items {
                        rows.push((
                            item.id.clone(),
                            Rect::from_xywh(safe_bounds.min_x(), y, safe_bounds.width(), row_h),
                        ));
                        y += row_h;
                    }
                }
            }
            let raw_rect = Rect::from_xywh(
                safe_bounds.min_x(),
                body_start,
                safe_bounds.width(),
                (y - body_start).max(0.0),
            );
            let list_rect = raw_rect.intersect(&body_rect).unwrap_or_else(|| {
                Rect::from_xywh(safe_bounds.min_x(), clamp_body_y(body_start), safe_bounds.width(), 0.0)
            });
            (hdr, list_rect, rows)
        } else {
            let empty = Rect::from_xywh(safe_bounds.min_x(), clamp_body_y(y), safe_bounds.width(), 0.0);
            (empty, empty, Vec::new())
        };

        let (recommended_header_rect, recommended_list_rect, recommended_rows) = if show_recommended
        {
            let hdr = Rect::from_xywh(safe_bounds.min_x(), y, safe_bounds.width(), section_h);
            y += section_h;
            let body_start = y;
            let mut rows = Vec::new();
            if !self.recommended_collapsed {
                if recommended_items.is_empty() {
                    y += 24.0;
                } else {
                    for item in &recommended_items {
                        rows.push((
                            item.id.clone(),
                            Rect::from_xywh(safe_bounds.min_x(), y, safe_bounds.width(), row_h),
                        ));
                        y += row_h;
                    }
                }
            }
            let raw_rect = Rect::from_xywh(
                safe_bounds.min_x(),
                body_start,
                safe_bounds.width(),
                (y - body_start).max(0.0),
            );
            let list_rect = raw_rect.intersect(&body_rect).unwrap_or_else(|| {
                Rect::from_xywh(
                    safe_bounds.min_x(),
                    clamp_body_y(body_start),
                    safe_bounds.width(),
                    0.0,
                )
            });
            (hdr, list_rect, rows)
        } else {
            let empty = Rect::from_xywh(
                safe_bounds.min_x(),
                clamp_body_y(y),
                safe_bounds.width(),
                0.0,
            );
            (empty, empty, Vec::new())
        };

        let (marketplace_header_rect, marketplace_list_rect, marketplace_rows) = if show_marketplace {
            let hdr = Rect::from_xywh(safe_bounds.min_x(), y, safe_bounds.width(), section_h);
            y += section_h;
            let body_start = y;
            let mut rows = Vec::new();
            if !self.marketplace_collapsed {
                if marketplace_items.is_empty() {
                    y += 24.0;
                } else {
                    for item in &marketplace_items {
                        rows.push((
                            item.id.clone(),
                            Rect::from_xywh(safe_bounds.min_x(), y, safe_bounds.width(), row_h),
                        ));
                        y += row_h;
                    }
                }
            }
            let raw_rect = Rect::from_xywh(
                safe_bounds.min_x(),
                body_start,
                safe_bounds.width(),
                (y - body_start).max(0.0),
            );
            let list_rect = raw_rect.intersect(&body_rect).unwrap_or_else(|| {
                Rect::from_xywh(safe_bounds.min_x(), clamp_body_y(body_start), safe_bounds.width(), 0.0)
            });
            (hdr, list_rect, rows)
        } else {
            let empty = Rect::from_xywh(safe_bounds.min_x(), clamp_body_y(y), safe_bounds.width(), 0.0);
            (empty, empty, Vec::new())
        };

        ExtensionsSidebarLayout {
            search_rect,
            body_rect,
            installed_header_rect,
            installed_list_rect,
            installed_rows,
            recommended_header_rect,
            recommended_list_rect,
            recommended_rows,
            marketplace_header_rect,
            marketplace_list_rect,
            marketplace_rows,
        }
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return CursorShape::Default;
        }
        if let Some((_, target)) = self
            .click_targets
            .read()
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(pos))
        {
            return match target {
                ExtensionsClickTarget::SearchInput => CursorShape::Text,
                _ => CursorShape::Pointer,
            };
        }
        let layout = self.compute_layout(bounds);
        if layout.search_rect.contains(pos) {
            return CursorShape::Text;
        }
        if layout.installed_header_rect.contains(pos)
            || layout.recommended_header_rect.contains(pos)
            || layout.marketplace_header_rect.contains(pos)
            || (layout.installed_list_rect.contains(pos)
                && layout.installed_rows.iter().any(|(_, r)| r.contains(pos)))
            || (layout.recommended_list_rect.contains(pos)
                && layout.recommended_rows.iter().any(|(_, r)| r.contains(pos)))
            || (layout.marketplace_list_rect.contains(pos)
                && layout.marketplace_rows.iter().any(|(_, r)| r.contains(pos)))
        {
            return CursorShape::Pointer;
        }
        CursorShape::Default
    }

    fn search_text_clip_rect(&self, input_rect: Rect) -> Rect {
        let right_icons_w = if !self.search_query.is_empty() {
            42.0
        } else {
            22.0
        };
        Rect::from_xywh(
            input_rect.min_x() + 6.0,
            input_rect.min_y() + 1.0,
            (input_rect.width() - 10.0 - right_icons_w).max(0.0),
            (input_rect.height() - 2.0).max(0.0),
        )
    }

    /// Draw a single-line pill/badge/button label centered horizontally and vertically inside `rect`.
    /// Sets `GlyphRun::line_height` to `rect.height()` so smaller labels don't inherit the full UI
    /// `font.line_height` and sink toward the bottom edge of compact badges/buttons.
    fn push_centered_pill_text(
        scene: &mut Scene,
        text: impl Into<String>,
        rect: Rect,
        color: Rgba,
        font: &FontMetrics,
        font_size: f32,
        bold: bool,
    ) {
        if !rect.is_finite_positive() {
            return;
        }
        let text = text.into();
        let text_w = font.measure_styled_text(&text, &font.font_family, font_size, bold, false);
        let x = rect.min_x() + ((rect.width() - text_w) * 0.5).max(0.0);
        scene.push_finite_text(
            GlyphRun::new(text, Point::new(x, rect.min_y()), rect, color, font_size)
                .with_font_metrics(font)
                .with_line_height(rect.height())
                .with_style(bold, false, false),
        );
    }

    fn render_row_badge(
        &self,
        scene: &mut Scene,
        font: &FontMetrics,
        ext_id: &str,
        display_name: &str,
        x: f32,
        y: f32,
    ) {
        let badge_sz = 36.0;
        let rect = Rect::from_xywh(x, y, badge_sz, badge_sz);
        if let Some(icon) = self.icon_images.get(&ext_id.trim().to_ascii_lowercase()) {
            scene.push_finite_image(ImageQuad::new(rect, icon.clone()));
            return;
        }
        // No logo (yet): VS Code's neutral default extension icon, never a coloured monogram.
        let _ = display_name;
        crate::hover::push_centered_codicon(
            scene,
            "$(extensions)",
            rect,
            32.0,
            DEFAULT_EXTENSION_ICON_FG,
            font,
        );
    }

    fn render_section_header(
        scene: &mut Scene,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        rect: Rect,
        collapsed: bool,
        title: &str,
        count: usize,
    ) {
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.chrome.side_section_bg)
                .with_border_edges(theme.chrome.side_section_border, Edges::new(1.0, 0.0, 0.0, 0.0)),
        );
        let chevron = if collapsed {
            "$(chevron-right)"
        } else {
            "$(chevron-down)"
        };
        let label = format!("{} {} ({})", chevron, title, count);
        let sz = (font.font_size * 0.82).max(10.0);
        let pill_reserve = if count > 0 { 32.0 } else { 8.0 };
        let text_y = rect.min_y() + ((rect.height() - font.line_height) * 0.5).max(0.0);
        let _ = push_label_glyph_runs(
            scene,
            &label,
            Point::new(rect.min_x() + 8.0, text_y),
            Rect::from_xywh(
                rect.min_x() + 8.0,
                rect.min_y() + 2.0,
                (rect.width() - pill_reserve - 8.0).max(20.0),
                rect.height() - 4.0,
            ),
            font,
            sz,
            theme.sidebar_header_fg,
            true,
            false,
            false,
        );

        // Right-aligned VS Code count pill badge
        if count > 0 {
            let cnt_str = count.to_string();
            let badge_sz = (font.font_size * 0.74).max(9.0);
            let bw = (font.text_width_sized(&cnt_str, badge_sz) + 10.0).max(18.0);
            let bh = 16.0;
            let badge_rect = Rect::from_xywh(
                rect.max_x() - bw - 8.0,
                rect.min_y() + (rect.height() - bh) * 0.5,
                bw,
                bh,
            );
            scene.push_finite_quad(
                Quad::new(badge_rect)
                    .with_background(theme.activity_bar_badge_bg)
                    .with_corner_radius(8.0),
            );
            Self::push_centered_pill_text(
                scene,
                cnt_str,
                badge_rect,
                theme.activity_bar_badge_fg,
                font,
                badge_sz,
                false,
            );
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionsSidebarLayout {
    pub search_rect: Rect,
    pub body_rect: Rect,
    pub installed_header_rect: Rect,
    pub installed_list_rect: Rect,
    pub installed_rows: Vec<(String, Rect)>,
    pub recommended_header_rect: Rect,
    pub recommended_list_rect: Rect,
    pub recommended_rows: Vec<(String, Rect)>,
    pub marketplace_header_rect: Rect,
    pub marketplace_list_rect: Rect,
    pub marketplace_rows: Vec<(String, Rect)>,
}

fn filter_curated_for_parsed(
    catalog: &[ExtensionMetadata],
    parsed: &ParsedExtensionQuery,
) -> SearchResponse {
    let mq = parsed.to_marketplace_query();
    let extensions = filter_and_sort_metadata(catalog.to_vec(), &mq);
    let total_size = extensions.len();
    SearchResponse {
        total_size,
        extensions,
    }
}

fn block_on_future<F>(fut: F) -> F::Output
where
    F: Future + Send,
    F::Output: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| {
            s.spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to build current_thread tokio runtime");
                rt.block_on(fut)
            })
            .join()
            .expect("extensions_view async helper thread panicked")
        })
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to build current_thread tokio runtime");
        rt.block_on(fut)
    }
}

fn truncate_text_to_width(text: &str, max_width: f32, font: &FontMetrics, scale: f32) -> String {
    font.truncate_text_to_width(text, max_width, (font.font_size * scale.max(0.1)).max(1.0))
}

impl View for ExtensionsSidebarView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive()
            || !font.is_finite()
            || !(bounds.min_x() + 12.0).is_finite()
            || !(bounds.min_y() + 60.0).is_finite()
        {
            return;
        }
        *self.last_font.write() = font.clone();
        let mut targets = Vec::new();

        // 1. Sidebar background + right border
        scene.push_quad(
            Quad::new(bounds)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.sidebar_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );

        let layout = self.compute_layout(bounds);
        let cur_y = bounds.min_y();

        // 2. Header (28.0 px) with Refresh + More Actions buttons (matching VS Code)
        let icon_btn_sz = 20.0;
        let more_rect = Rect::from_xywh(
            bounds.max_x() - 8.0 - icon_btn_sz,
            cur_y + 4.0,
            icon_btn_sz,
            icon_btn_sz,
        );
        let refresh_rect = Rect::from_xywh(
            more_rect.min_x() - 4.0 - icon_btn_sz,
            cur_y + 4.0,
            icon_btn_sz,
            icon_btn_sz,
        );
        let title_max_w = (refresh_rect.min_x() - bounds.min_x() - 16.0).max(20.0);
        let title_y = cur_y + ((28.0 - font.line_height) * 0.5).max(0.0);
        scene.push_text(
            GlyphRun::new(
                self.localizer.t("extensions.title", "Extensions"),
                Point::new(bounds.min_x() + 12.0, title_y),
                Rect::from_xywh(
                    bounds.min_x() + 12.0,
                    title_y,
                    title_max_w,
                    font.line_height.min(28.0),
                ),
                theme.sidebar_header_fg,
                font.font_size * 0.85,
            )
            .with_font_metrics(font),
        );

        let hdr_icon_sz = (font.font_size * 0.95).max(11.0);
        let _ = push_label_glyph_runs(
            scene,
            "$(refresh)",
            Point::new(refresh_rect.min_x() + 3.0, refresh_rect.min_y() + 2.0),
            refresh_rect,
            font,
            hdr_icon_sz,
            theme.sidebar_header_fg,
            false,
            false,
            false,
        );
        Self::push_clipped_target(
            &mut targets,
            refresh_rect,
            bounds,
            ExtensionsClickTarget::RefreshBtn,
        );

        let _ = push_label_glyph_runs(
            scene,
            "$(ellipsis)",
            Point::new(more_rect.min_x() + 3.0, more_rect.min_y() + 2.0),
            more_rect,
            font,
            hdr_icon_sz,
            theme.sidebar_header_fg,
            false,
            false,
            false,
        );
        Self::push_clipped_target(
            &mut targets,
            more_rect,
            bounds,
            ExtensionsClickTarget::MoreActionsBtn,
        );

        // 3. Search input box (26.0 px + 6.0 bottom padding)
        let input_h = 26.0;
        let input_rect = layout.search_rect;
        let input_border = if self.search_focused {
            theme.activity_bar_active_border
        } else {
            theme.widgets.input_border
        };
        scene.push_quad(
            Quad::new(input_rect)
                .with_background(theme.widgets.input_bg)
                .with_border(input_border, 1.0)
                .with_corner_radius(2.0),
        );
        Self::push_clipped_target(
            &mut targets,
            input_rect,
            bounds,
            ExtensionsClickTarget::SearchInput,
        );

        let text_clip = self.search_text_clip_rect(input_rect);
        *self.last_search_text_rect.write() = Some(text_clip);
        self.search_input.render_text(
            &self.search_query,
            "Search Extensions in Marketplace",
            self.search_focused,
            input_rect,
            text_clip,
            theme,
            font,
            scene,
        );

        let box_icon_sz = (font.font_size * 0.9).max(11.0);
        let filter_rect = Rect::from_xywh(
            input_rect.max_x() - 21.0,
            input_rect.min_y() + 3.0,
            19.0,
            input_h - 6.0,
        );
        if self.filter_menu_open {
            scene.push_finite_quad(
                Quad::new(filter_rect)
                    .with_background(theme.chrome.option_active_bg)
                    .with_corner_radius(2.0),
            );
        }
        let _ = push_label_glyph_runs(
            scene,
            "$(filter)",
            Point::new(filter_rect.min_x() + 3.0, filter_rect.min_y() + 2.0),
            filter_rect,
            font,
            box_icon_sz,
            if self.filter_menu_open {
                theme.chrome.option_active_fg
            } else {
                theme.tab_inactive_fg
            },
            false,
            false,
            false,
        );
        Self::push_clipped_target(
            &mut targets,
            filter_rect,
            bounds,
            ExtensionsClickTarget::FilterBtn,
        );

        if !self.search_query.is_empty() {
            let clear_rect = Rect::from_xywh(
                filter_rect.min_x() - 20.0,
                input_rect.min_y() + 3.0,
                19.0,
                input_h - 6.0,
            );
            Self::push_clipped_target(
                &mut targets,
                clear_rect,
                bounds,
                ExtensionsClickTarget::ClearSearch,
            );
            let _ = push_label_glyph_runs(
                scene,
                "$(clear-all)",
                Point::new(clear_rect.min_x() + 3.0, clear_rect.min_y() + 2.0),
                clear_rect,
                font,
                box_icon_sz,
                theme.tab_inactive_fg,
                false,
                false,
                false,
            );
        }

        // 4. Scrollable body clipped to `body_rect`
        let body_rect = layout.body_rect;
        let parsed = self.parsed_query();
        let show_installed =
            !self.show_running_extensions && !parsed.popular && !parsed.only_recommended && !parsed.recently_published;
        let show_recommended = self.show_recommended_section(&parsed);
        let show_marketplace =
            !self.show_running_extensions && !parsed.only_installed && !parsed.only_recommended;
        let installed_items = self.filtered_installed();
        let recommended_items = if show_recommended {
            self.filtered_recommended()
        } else {
            Vec::new()
        };
        let marketplace_items = self.filtered_marketplace();

        scene.push_clip(body_rect);

        // --- RUNNING EXTENSIONS / LIVE CPU PROFILER VIEW ---
        if self.show_running_extensions {
            let mut ry = body_rect.min_y() + 6.0;
            let pad = 8.0;
            let row_w = (bounds.width() - pad * 2.0).max(40.0);
            let title_sz = (font.font_size * 0.84).max(10.0);
            let small_sz = (font.font_size * 0.74).max(9.0);
            scene.push_finite_text(
                GlyphRun::new(
                    "RUNNING EXTENSIONS (CPU PROFILER)".to_string(),
                    Point::new(bounds.min_x() + pad, ry),
                    Rect::from_xywh(bounds.min_x() + pad, ry, row_w - 22.0, 18.0),
                    theme.sidebar_header_fg,
                    title_sz,
                )
                .with_font_metrics(font)
                .with_style(true, false, false),
            );
            let close_rect = Rect::from_xywh(bounds.max_x() - 24.0, ry - 1.0, 18.0, 18.0);
            scene.push_finite_text(
                GlyphRun::new(
                    "×".to_string(),
                    Point::new(close_rect.min_x() + 5.0, ry),
                    close_rect,
                    theme.sidebar_header_fg,
                    title_sz,
                )
                .with_font_metrics(font),
            );
            Self::push_clipped_target(
                &mut targets,
                close_rect,
                body_rect,
                ExtensionsClickTarget::CloseRunningExtensionsBtn,
            );
            ry += 22.0;

            let is_recording = self
                .profiler
                .as_ref()
                .is_some_and(|p| p.is_cpu_profiling());
            let mut bx = bounds.min_x() + pad;
            let (prof_lbl, prof_target) = if is_recording {
                ("Stop Profile", ExtensionsClickTarget::CpuProfileStopBtn)
            } else {
                ("Start Profile", ExtensionsClickTarget::CpuProfileStartBtn)
            };
            let prof_w = (font.text_width_sized(prof_lbl, small_sz) + 12.0).max(68.0);
            let prof_rect = Rect::from_xywh(bx, ry, prof_w, 19.0);
            scene.push_finite_quad(
                Quad::new(prof_rect)
                    .with_background(if is_recording {
                        theme.editor_error_foreground
                    } else {
                        theme.widgets.button_bg
                    })
                    .with_corner_radius(2.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    prof_lbl.to_string(),
                    Point::new(prof_rect.min_x() + 6.0, ry + 3.0),
                    prof_rect,
                    theme.chrome.button_fg,
                    small_sz,
                )
                .with_font_metrics(font),
            );
            Self::push_clipped_target(&mut targets, prof_rect, body_rect, prof_target);
            bx = prof_rect.max_x() + 6.0;

            if self
                .profiler
                .as_ref()
                .and_then(|p| p.latest_cpu_profile())
                .is_some()
            {
                let exp_lbl = "Export .cpuprofile";
                let exp_w = (font.text_width_sized(exp_lbl, small_sz) + 12.0).max(86.0);
                let exp_rect = Rect::from_xywh(bx, ry, exp_w, 19.0);
                scene.push_finite_quad(
                    Quad::new(exp_rect)
                        .with_background(theme.widgets.button_secondary_bg)
                        .with_border(theme.panel_border, 1.0)
                        .with_corner_radius(2.0),
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        exp_lbl.to_string(),
                        Point::new(exp_rect.min_x() + 6.0, ry + 3.0),
                        exp_rect,
                        theme.chrome.button_secondary_fg,
                        small_sz,
                    )
                    .with_font_metrics(font),
                );
                Self::push_clipped_target(
                    &mut targets,
                    exp_rect,
                    body_rect,
                    ExtensionsClickTarget::CpuProfileExportBtn,
                );
            }
            ry += 25.0;

            if let Some(profiler) = &self.profiler {
                let status_str = match profiler.cpu_profile_status() {
                    CpuProfileStatus::Idle => "Profiler idle".to_string(),
                    CpuProfileStatus::Recording {
                        samples_collected, ..
                    } => format!("Recording... ({} samples)", samples_collected),
                    CpuProfileStatus::Completed {
                        duration_us,
                        total_samples,
                    } => format!(
                        "Captured {:.1} ms ({} samples)",
                        duration_us as f64 / 1000.0,
                        total_samples
                    ),
                };
                scene.push_finite_text(
                    GlyphRun::new(
                        truncate_text_to_width(&status_str, row_w, font, 0.76),
                        Point::new(bounds.min_x() + pad, ry),
                        Rect::from_xywh(bounds.min_x() + pad, ry, row_w, 16.0),
                        theme.chrome.description_fg,
                        small_sz,
                    )
                    .with_font_metrics(font),
                );
                ry += 18.0;

                let snap = profiler.snapshot();
                if let Some(mem) = &snap.memory {
                    let mem_str = format!(
                        "RSS {} MB | Heap {} / {} MB",
                        mem.rss_bytes / (1024 * 1024),
                        mem.heap_used_bytes / (1024 * 1024),
                        mem.heap_total_bytes / (1024 * 1024)
                    );
                    scene.push_finite_text(
                        GlyphRun::new(
                            truncate_text_to_width(&mem_str, row_w, font, 0.74),
                            Point::new(bounds.min_x() + pad, ry),
                            Rect::from_xywh(bounds.min_x() + pad, ry, row_w, 16.0),
                            theme.tab_inactive_fg,
                            small_sz,
                        )
                        .with_font_metrics(font),
                    );
                    ry += 18.0;
                }

                for act in &snap.activations {
                    let line = format!(
                        "{}  {}ms ({})",
                        act.extension_id, act.duration_ms, act.activation_event
                    );
                    scene.push_finite_text(
                        GlyphRun::new(
                            truncate_text_to_width(&line, row_w, font, 0.76),
                            Point::new(bounds.min_x() + pad, ry),
                            Rect::from_xywh(bounds.min_x() + pad, ry, row_w, 18.0),
                            theme.sidebar_fg,
                            small_sz,
                        )
                        .with_font_metrics(font),
                    );
                    ry += 20.0;
                }

                let top_cpu = profiler.top_cpu_extensions(8);
                if !top_cpu.is_empty() {
                    ry += 4.0;
                    scene.push_finite_text(
                        GlyphRun::new(
                            "TOP CPU SAMPLES".to_string(),
                            Point::new(bounds.min_x() + pad, ry),
                            Rect::from_xywh(bounds.min_x() + pad, ry, row_w, 16.0),
                            theme.sidebar_header_fg,
                            small_sz,
                        )
                        .with_font_metrics(font)
                        .with_style(true, false, false),
                    );
                    ry += 18.0;
                    for sample in top_cpu {
                        let line = format!(
                            "{}  {:.1}% ({:.1}ms)",
                            sample.extension_id,
                            sample.cpu_percent,
                            sample.self_time_us as f64 / 1000.0
                        );
                        scene.push_finite_text(
                            GlyphRun::new(
                                truncate_text_to_width(&line, row_w, font, 0.74),
                                Point::new(bounds.min_x() + pad, ry),
                                Rect::from_xywh(bounds.min_x() + pad, ry, row_w, 18.0),
                                theme.editor_info_foreground,
                                small_sz,
                            )
                            .with_font_metrics(font),
                        );
                        ry += 18.0;
                    }
                }
            }
        }

        // --- EXTENSION BISECT BANNER ---
        if !self.show_running_extensions {
            if let Some(bisect) = &self.bisect_session {
                let banner_rect = Rect::from_xywh(
                    bounds.min_x() + 6.0,
                    body_rect.min_y() + 2.0,
                    (bounds.width() - 12.0).max(40.0),
                    self.bisect_banner_height() - 6.0,
                );
                scene.push_finite_quad(
                    Quad::new(banner_rect)
                        .with_background(theme.panel_bg)
                        .with_border(theme.activity_bar_active_border, 1.0)
                        .with_corner_radius(3.0),
                );
                let b_sz = (font.font_size * 0.74).max(9.0);
                let msg = truncate_text_to_width(
                    &bisect.summary_message(),
                    (banner_rect.width() - 12.0).max(20.0),
                    font,
                    0.74,
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        msg,
                        Point::new(banner_rect.min_x() + 6.0, banner_rect.min_y() + 4.0),
                        banner_rect,
                        theme.sidebar_fg,
                        b_sz,
                    )
                    .with_font_metrics(font),
                );
                let mut bx = banner_rect.min_x() + 6.0;
                let by = banner_rect.min_y() + 24.0;
                let btns: Vec<(&str, ExtensionsClickTarget)> = if bisect.is_running() {
                    vec![
                        ("Good", ExtensionsClickTarget::BisectGoodBtn),
                        ("Bad", ExtensionsClickTarget::BisectBadBtn),
                        ("Can't Repro", ExtensionsClickTarget::BisectCantReproBtn),
                        ("Stop", ExtensionsClickTarget::BisectStopBtn),
                    ]
                } else {
                    vec![("Dismiss", ExtensionsClickTarget::BisectStopBtn)]
                };
                for (lbl, target) in btns {
                    let bw = (font.text_width_sized(lbl, b_sz) + 10.0).max(38.0);
                    if bx + bw > banner_rect.max_x() - 4.0 {
                        break;
                    }
                    let r = Rect::from_xywh(bx, by, bw, 18.0);
                    scene.push_finite_quad(
                        Quad::new(r)
                            .with_background(theme.widgets.button_secondary_bg)
                            .with_border(theme.panel_border, 1.0)
                            .with_corner_radius(2.0),
                    );
                    scene.push_finite_text(
                        GlyphRun::new(
                            lbl.to_string(),
                            Point::new(r.min_x() + 5.0, by + 2.0),
                            r,
                            theme.chrome.button_secondary_fg,
                            b_sz,
                        )
                        .with_font_metrics(font),
                    );
                    Self::push_clipped_target(&mut targets, r, body_rect, target);
                    bx = r.max_x() + 4.0;
                }
            }
        }

        // --- INSTALLED SECTION ---
        if show_installed {
            let inst_header_rect = layout.installed_header_rect;
            if inst_header_rect.max_y() > body_rect.min_y()
                && inst_header_rect.min_y() < body_rect.max_y()
            {
                Self::render_section_header(
                    scene,
                    theme,
                    font,
                    inst_header_rect,
                    self.installed_collapsed,
                    "INSTALLED",
                    installed_items.len(),
                );
                Self::push_clipped_target(
                    &mut targets,
                    inst_header_rect,
                    body_rect,
                    ExtensionsClickTarget::ToggleInstalledSection,
                );
            }

            if !self.installed_collapsed {
                if installed_items.is_empty() {
                    let empty_y = inst_header_rect.max_y();
                    let empty_rect = Rect::from_xywh(bounds.min_x(), empty_y, bounds.width(), 24.0);
                    if empty_rect.max_y() > body_rect.min_y()
                        && empty_rect.min_y() < body_rect.max_y()
                    {
                        scene.push_text(
                            GlyphRun::new(
                                "No installed extensions".to_string(),
                                Point::new(bounds.min_x() + 12.0, empty_y + 4.0),
                                empty_rect,
                                theme.tab_inactive_fg,
                                font.font_size * 0.85,
                            )
                            .with_font_metrics(font),
                        );
                    }
                } else {
                    for (item, (_, row_rect_ref)) in
                        installed_items.iter().zip(layout.installed_rows.iter())
                    {
                        let row_rect = *row_rect_ref;
                        let y = row_rect.min_y();
                        if row_rect.max_y() > body_rect.min_y()
                            && row_rect.min_y() < body_rect.max_y()
                        {
                            let is_selected = self
                                .selected_id
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(&item.id));
                            if is_selected {
                                scene.push_quad(
                                    Quad::new(row_rect)
                                        .with_background(theme.list_active_selection_bg),
                                );
                            }
                            Self::push_clipped_target(
                                &mut targets,
                                row_rect,
                                body_rect,
                                ExtensionsClickTarget::SelectRow(item.id.clone()),
                            );

                            // Left icon badge (or decoded PNG/SVG extension icon)
                            let badge_x = bounds.min_x() + 10.0;
                            self.render_row_badge(
                                scene,
                                font,
                                &item.id,
                                &item.display_name,
                                badge_x,
                                y + 10.0,
                            );

                            let col_x = badge_x + 44.0;
                            let col_w = (bounds.max_x() - col_x - 8.0).max(40.0);

                            // Line 1: Display Name + Version/Status badge
                            let id_low = item.id.to_ascii_lowercase();
                            let disabled_by_trust = self.is_extension_disabled_by_trust(&item.id);
                            let is_effectively_enabled = item.enabled && !disabled_by_trust;
                            let ws_state = self.extension_enablement_state(&item.id);
                            let is_pinned = self.pinned_versions.contains_key(&id_low);
                            let is_builtin = self.builtin_ids.contains(&id_low);
                            let mut tags_buf = Vec::new();
                            if disabled_by_trust {
                                tags_buf.push("Restricted");
                            } else {
                                match ws_state {
                                    ExtensionEnablementState::EnabledWorkspace => {
                                        tags_buf.push("Workspace");
                                    }
                                    ExtensionEnablementState::DisabledWorkspace => {
                                        tags_buf.push("Disabled in WS");
                                    }
                                    ExtensionEnablementState::DisabledGlobally => {
                                        tags_buf.push("Disabled");
                                    }
                                    ExtensionEnablementState::EnabledGlobally => {}
                                }
                            }
                            if is_pinned {
                                tags_buf.push("Pinned");
                            }
                            if is_builtin {
                                tags_buf.push("Built-in");
                            }
                            let ver_label = if tags_buf.is_empty() {
                                format!("v{}", item.version)
                            } else {
                                format!("v{} ({})", item.version, tags_buf.join(", "))
                            };
                            let ver_size = (font.font_size * 0.76).max(9.0);
                            let ver_w = font.text_width_sized(&ver_label, ver_size);
                            let title_avail = (col_w - ver_w - 8.0).max(36.0);
                            let title_text =
                                truncate_text_to_width(&item.display_name, title_avail, font, 0.88);
                            scene.push_text(
                                GlyphRun::new(
                                    title_text,
                                    Point::new(col_x, y + 5.0),
                                    Rect::from_xywh(col_x, y + 5.0, title_avail, font.line_height),
                                    if is_effectively_enabled {
                                        theme.sidebar_fg
                                    } else {
                                        theme.tab_inactive_fg
                                    },
                                    font.font_size * 0.88,
                                )
                                .with_font_metrics(font)
                                .with_style(true, false, false),
                            );
                            scene.push_text(
                                GlyphRun::new(
                                    ver_label,
                                    Point::new(
                                        (bounds.max_x() - ver_w - 8.0).max(col_x),
                                        y + 6.0,
                                    ),
                                    row_rect,
                                    if is_effectively_enabled {
                                        theme.tab_inactive_fg
                                    } else {
                                        theme.editor_warning_foreground
                                    },
                                    ver_size,
                                )
                                .with_font_metrics(font),
                            );

                            // Line 2: Description
                            let sub_raw = if item.description.is_empty() {
                                item.publisher.clone()
                            } else {
                                item.description.clone()
                            };
                            let sub_text = truncate_text_to_width(&sub_raw, col_w, font, 0.78);
                            scene.push_text(
                                GlyphRun::new(
                                    sub_text,
                                    Point::new(col_x, y + 21.0),
                                    Rect::from_xywh(col_x, y + 21.0, col_w, font.line_height),
                                    theme.chrome.description_fg,
                                    font.font_size * 0.78,
                                )
                                .with_font_metrics(font),
                            );

                            // Line 3: Publisher on left + [Update] / [Disable|Enable] / [Uninstall]
                            let btn_y = y + 38.0;
                            let btn_h = 17.0;
                            let btn_sz = (font.font_size * 0.74).max(9.0);
                            let mut bx = col_x;

                            let toggle_label = if item.enabled { "Disable" } else { "Enable" };
                            let toggle_w = (font.text_width_sized(toggle_label, btn_sz) + 10.0).max(46.0);
                            let toggle_rect = Rect::from_xywh(bx, btn_y, toggle_w, btn_h);
                            scene.push_quad(
                                Quad::new(toggle_rect)
                                    .with_background(theme.widgets.button_secondary_bg)
                                    .with_border(theme.panel_border, 1.0)
                                    .with_corner_radius(2.0),
                            );
                            Self::push_centered_pill_text(
                                scene,
                                toggle_label,
                                toggle_rect,
                                theme.chrome.button_secondary_fg,
                                font,
                                btn_sz,
                                false,
                            );
                            let toggle_target = if item.enabled {
                                ExtensionsClickTarget::DisableBtn(item.id.clone())
                            } else {
                                ExtensionsClickTarget::EnableBtn(item.id.clone())
                            };
                            Self::push_clipped_target(&mut targets, toggle_rect, body_rect, toggle_target);
                            bx = toggle_rect.max_x() + 5.0;

                            let uninst_label = "Uninstall";
                            let uninst_w = (font.text_width_sized(uninst_label, btn_sz) + 10.0).max(52.0);
                            let uninst_rect = Rect::from_xywh(bx, btn_y, uninst_w, btn_h);
                            scene.push_quad(
                                Quad::new(uninst_rect)
                                    .with_background(theme.widgets.button_secondary_bg)
                                    .with_border(theme.editor_error_foreground, 1.0)
                                    .with_corner_radius(2.0),
                            );
                            Self::push_centered_pill_text(
                                scene,
                                uninst_label,
                                uninst_rect,
                                theme.editor_error_foreground,
                                font,
                                btn_sz,
                                false,
                            );
                            Self::push_clipped_target(
                                &mut targets,
                                uninst_rect,
                                body_rect,
                                ExtensionsClickTarget::UninstallBtn(item.id.clone()),
                            );
                            bx = uninst_rect.max_x() + 5.0;

                            if self.active_workspace_id.is_some() {
                                let ws_lbl = if item.enabled { "WS Off" } else { "WS On" };
                                let ws_w = (font.text_width_sized(ws_lbl, btn_sz) + 8.0).max(38.0);
                                if bx + ws_w <= bounds.max_x() - 6.0 {
                                    let ws_rect = Rect::from_xywh(bx, btn_y, ws_w, btn_h);
                                    scene.push_quad(
                                        Quad::new(ws_rect)
                                            .with_background(theme.widgets.button_secondary_bg)
                                            .with_border(theme.panel_border, 1.0)
                                            .with_corner_radius(2.0),
                                    );
                                    Self::push_centered_pill_text(
                                        scene,
                                        ws_lbl,
                                        ws_rect,
                                        theme.chrome.button_secondary_fg,
                                        font,
                                        btn_sz,
                                        false,
                                    );
                                    Self::push_clipped_target(
                                        &mut targets,
                                        ws_rect,
                                        body_rect,
                                        ExtensionsClickTarget::ToggleWorkspaceEnableBtn(
                                            item.id.clone(),
                                        ),
                                    );
                                    bx = ws_rect.max_x() + 4.0;
                                }
                            }

                            if self
                                .available_updates
                                .contains_key(&item.id.to_ascii_lowercase())
                            {
                                let upd_label = "Update";
                                let upd_w = (font.text_width_sized(upd_label, btn_sz) + 10.0).max(46.0);
                                if bx + upd_w <= bounds.max_x() - 6.0 {
                                    let upd_rect = Rect::from_xywh(bx, btn_y, upd_w, btn_h);
                                    scene.push_quad(
                                        Quad::new(upd_rect)
                                            .with_background(theme.widgets.button_bg)
                                            .with_corner_radius(2.0),
                                    );
                                    Self::push_centered_pill_text(
                                        scene,
                                        upd_label,
                                        upd_rect,
                                        theme.chrome.button_fg,
                                        font,
                                        btn_sz,
                                        false,
                                    );
                                    Self::push_clipped_target(
                                        &mut targets,
                                        upd_rect,
                                        body_rect,
                                        ExtensionsClickTarget::UpdateBtn(item.id.clone()),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // --- RECOMMENDED SECTION ---
        if show_recommended {
            let rec_header_rect = layout.recommended_header_rect;
            if rec_header_rect.max_y() > body_rect.min_y()
                && rec_header_rect.min_y() < body_rect.max_y()
            {
                Self::render_section_header(
                    scene,
                    theme,
                    font,
                    rec_header_rect,
                    self.recommended_collapsed,
                    "RECOMMENDED",
                    recommended_items.len(),
                );
                Self::push_clipped_target(
                    &mut targets,
                    rec_header_rect,
                    body_rect,
                    ExtensionsClickTarget::ToggleRecommendedSection,
                );
            }
            if !self.recommended_collapsed {
                if recommended_items.is_empty() {
                    let empty_y = rec_header_rect.max_y();
                    let empty_rect = Rect::from_xywh(bounds.min_x(), empty_y, bounds.width(), 24.0);
                    if empty_rect.max_y() > body_rect.min_y()
                        && empty_rect.min_y() < body_rect.max_y()
                    {
                        scene.push_text(
                            GlyphRun::new(
                                "No workspace recommendations".to_string(),
                                Point::new(bounds.min_x() + 12.0, empty_y + 4.0),
                                empty_rect,
                                theme.tab_inactive_fg,
                                font.font_size * 0.85,
                            )
                            .with_font_metrics(font),
                        );
                    }
                } else {
                    for (item, (_, row_rect_ref)) in
                        recommended_items.iter().zip(layout.recommended_rows.iter())
                    {
                        let row_rect = *row_rect_ref;
                        let y = row_rect.min_y();
                        if row_rect.max_y() <= body_rect.min_y()
                            || row_rect.min_y() >= body_rect.max_y()
                        {
                            continue;
                        }
                        Self::push_clipped_target(
                            &mut targets,
                            row_rect,
                            body_rect,
                            ExtensionsClickTarget::SelectRow(item.id.clone()),
                        );
                        let badge_x = bounds.min_x() + 10.0;
                        self.render_row_badge(
                            scene,
                            font,
                            &item.id,
                            &item.display_name,
                            badge_x,
                            y + 10.0,
                        );
                        let col_x = badge_x + 44.0;
                        let col_w = (bounds.max_x() - col_x - 8.0).max(40.0);
                        let src_label = match self
                            .recommendation_sources
                            .get(&item.id.to_ascii_lowercase())
                        {
                            Some(RecommendationSource::WorkspaceConfig) => "Workspace".to_string(),
                            Some(RecommendationSource::WorkspaceFileExtension { extension }) => {
                                format!("*.{}", extension)
                            }
                            Some(RecommendationSource::PopularFallback) => "Popular".to_string(),
                            None => "Recommended".to_string(),
                        };
                        let sz = (font.font_size * 0.74).max(9.0);
                        let src_w = font.text_width_sized(&src_label, sz);
                        let title_avail = (col_w - src_w - 8.0).max(36.0);
                        scene.push_text(
                            GlyphRun::new(
                                truncate_text_to_width(&item.display_name, title_avail, font, 0.88),
                                Point::new(col_x, y + 5.0),
                                Rect::from_xywh(col_x, y + 5.0, title_avail, font.line_height),
                                theme.sidebar_fg,
                                font.font_size * 0.88,
                            )
                            .with_font_metrics(font)
                            .with_style(true, false, false),
                        );
                        scene.push_text(
                            GlyphRun::new(
                                src_label,
                                Point::new((bounds.max_x() - src_w - 8.0).max(col_x), y + 6.0),
                                row_rect,
                                theme.editor_info_foreground,
                                sz,
                            )
                            .with_font_metrics(font),
                        );
                        scene.push_text(
                            GlyphRun::new(
                                truncate_text_to_width(&item.description, col_w, font, 0.78),
                                Point::new(col_x, y + 21.0),
                                Rect::from_xywh(col_x, y + 21.0, col_w, font.line_height),
                                theme.chrome.description_fg,
                                font.font_size * 0.78,
                            )
                            .with_font_metrics(font),
                        );
                        let btn_y = y + 38.0;
                        let btn_h = 17.0;
                        if !item.is_installed {
                            let btn_w = (font.text_width_sized("Install", sz) + 14.0).max(48.0);
                            let btn_rect = Rect::from_xywh(
                                (bounds.max_x() - btn_w - 8.0).max(col_x),
                                btn_y,
                                btn_w,
                                btn_h,
                            );
                            scene.push_quad(
                                Quad::new(btn_rect)
                                    .with_background(theme.widgets.button_bg)
                                    .with_corner_radius(2.0),
                            );
                            Self::push_centered_pill_text(
                                scene,
                                "Install",
                                btn_rect,
                                theme.chrome.button_fg,
                                font,
                                sz,
                                false,
                            );
                            Self::push_clipped_target(
                                &mut targets,
                                btn_rect,
                                body_rect,
                                ExtensionsClickTarget::InstallRecommendedBtn(item.id.clone()),
                            );
                        }
                    }
                }
            }
        }

        // --- MARKETPLACE SECTION ---
        if show_marketplace {
            let mkt_header_rect = layout.marketplace_header_rect;
            let section_title = if parsed.only_recommended {
                "RECOMMENDED"
            } else {
                "MARKETPLACE"
            };
            if mkt_header_rect.max_y() > body_rect.min_y()
                && mkt_header_rect.min_y() < body_rect.max_y()
            {
                Self::render_section_header(
                    scene,
                    theme,
                    font,
                    mkt_header_rect,
                    self.marketplace_collapsed,
                    section_title,
                    marketplace_items.len(),
                );
                Self::push_clipped_target(
                    &mut targets,
                    mkt_header_rect,
                    body_rect,
                    ExtensionsClickTarget::ToggleMarketplaceSection,
                );
            }

            if !self.marketplace_collapsed {
                if marketplace_items.is_empty() {
                    let empty_y = mkt_header_rect.max_y();
                    let empty_rect = Rect::from_xywh(bounds.min_x(), empty_y, bounds.width(), 24.0);
                    if empty_rect.max_y() > body_rect.min_y()
                        && empty_rect.min_y() < body_rect.max_y()
                    {
                        let empty_msg = if self.is_loading {
                            "Searching marketplace..."
                        } else if parsed.only_recommended {
                            "No workspace recommendations"
                        } else {
                            "No matching marketplace extensions"
                        };
                        scene.push_text(
                            GlyphRun::new(
                                empty_msg.to_string(),
                                Point::new(bounds.min_x() + 12.0, empty_y + 4.0),
                                empty_rect,
                                theme.tab_inactive_fg,
                                font.font_size * 0.85,
                            )
                            .with_font_metrics(font),
                        );
                    }
                } else {
                    for (item, (_, row_rect_ref)) in
                        marketplace_items.iter().zip(layout.marketplace_rows.iter())
                    {
                        let row_rect = *row_rect_ref;
                        let y = row_rect.min_y();
                        if row_rect.max_y() > body_rect.min_y()
                            && row_rect.min_y() < body_rect.max_y()
                        {
                            let is_selected = self
                                .selected_id
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(&item.id));
                            if is_selected {
                                scene.push_quad(
                                    Quad::new(row_rect)
                                        .with_background(theme.list_active_selection_bg),
                                );
                            }
                            Self::push_clipped_target(
                                &mut targets,
                                row_rect,
                                body_rect,
                                ExtensionsClickTarget::SelectRow(item.id.clone()),
                            );

                            // Left icon badge (or decoded PNG/SVG extension icon)
                            let badge_x = bounds.min_x() + 10.0;
                            self.render_row_badge(
                                scene,
                                font,
                                &item.id,
                                &item.display_name,
                                badge_x,
                                y + 10.0,
                            );

                            let col_x = badge_x + 44.0;
                            let col_w = (bounds.max_x() - col_x - 8.0).max(40.0);

                            // Line 1: Display Name + compact stats (downloads / version)
                            let stat_sz = (font.font_size * 0.74).max(9.0);
                            let stat_text = match (item.download_count, item.average_rating) {
                                (Some(dl), Some(r)) => {
                                    format!("{} ★{:.1}", format_compact_downloads(dl), r)
                                }
                                (Some(dl), None) => format_compact_downloads(dl),
                                _ => format!("v{}", item.version),
                            };
                            let stat_w = font.text_width_sized(&stat_text, stat_sz);
                            let title_avail = (col_w - stat_w - 8.0).max(36.0);
                            let title_text =
                                truncate_text_to_width(&item.display_name, title_avail, font, 0.88);
                            scene.push_text(
                                GlyphRun::new(
                                    title_text,
                                    Point::new(col_x, y + 5.0),
                                    Rect::from_xywh(col_x, y + 5.0, title_avail, font.line_height),
                                    theme.sidebar_fg,
                                    font.font_size * 0.88,
                                )
                                .with_font_metrics(font)
                                .with_style(true, false, false),
                            );
                            scene.push_text(
                                GlyphRun::new(
                                    stat_text,
                                    Point::new(
                                        (bounds.max_x() - stat_w - 8.0).max(col_x),
                                        y + 6.0,
                                    ),
                                    row_rect,
                                    theme.tab_inactive_fg,
                                    stat_sz,
                                )
                                .with_font_metrics(font),
                            );

                            // Line 2: description
                            let desc_raw = if item.description.is_empty() {
                                item.id.clone()
                            } else {
                                item.description.clone()
                            };
                            let desc_text = truncate_text_to_width(&desc_raw, col_w, font, 0.78);
                            scene.push_text(
                                GlyphRun::new(
                                    desc_text,
                                    Point::new(col_x, y + 21.0),
                                    Rect::from_xywh(col_x, y + 21.0, col_w, font.line_height),
                                    theme.chrome.description_fg,
                                    font.font_size * 0.78,
                                )
                                .with_font_metrics(font),
                            );

                            // Line 3: Verified badge + Publisher on left, [Install] / [Installing...] / Installed on right
                            let btn_y = y + 38.0;
                            let btn_h = 17.0;
                            let btn_sz = (font.font_size * 0.74).max(9.0);
                            let is_installing = self.is_installing(&item.id);

                            let right_w = if is_installing {
                                (font.text_width_sized("Installing...", btn_sz) + 12.0).max(68.0)
                            } else if item.is_installed {
                                (font.text_width_sized("Installed", btn_sz) + 8.0).max(52.0)
                            } else {
                                (font.text_width_sized("Install", btn_sz) + 14.0).max(48.0)
                            };

                            let pub_max_w = (col_w - right_w - 6.0).max(20.0);
                            let mut px = col_x;
                            if item.verified && pub_max_w > 18.0 {
                                let v_rect = Rect::from_xywh(px, btn_y + 1.0, 14.0, btn_h);
                                let _ = push_label_glyph_runs(
                                    scene,
                                    "$(verified-filled)",
                                    Point::new(px, btn_y + 1.0),
                                    v_rect,
                                    font,
                                    btn_sz,
                                    theme.chrome.link_fg,
                                    false,
                                    false,
                                    false,
                                );
                                px += 15.0;
                            }
                            let pub_avail = (col_x + pub_max_w - px).max(16.0);
                            let pub_txt =
                                font.truncate_text_to_width(&item.publisher_display, pub_avail, btn_sz);
                            scene.push_text(
                                GlyphRun::new(
                                    pub_txt,
                                    Point::new(px, btn_y + 2.0),
                                    Rect::from_xywh(px, btn_y, pub_avail, btn_h),
                                    theme.tab_inactive_fg,
                                    btn_sz,
                                )
                                .with_font_metrics(font),
                            );

                            let btn_x = (bounds.max_x() - right_w - 8.0).max(col_x);
                            let btn_rect = Rect::from_xywh(btn_x, btn_y, right_w, btn_h);
                            if is_installing {
                                scene.push_quad(
                                    Quad::new(btn_rect)
                                        .with_background(theme.widgets.button_secondary_bg)
                                        .with_corner_radius(2.0),
                                );
                                Self::push_centered_pill_text(
                                    scene,
                                    "Installing...",
                                    btn_rect,
                                    theme.tab_inactive_fg,
                                    font,
                                    btn_sz,
                                    false,
                                );
                            } else if item.is_installed {
                                Self::push_centered_pill_text(
                                    scene,
                                    "Installed",
                                    btn_rect,
                                    theme.editor_info_foreground,
                                    font,
                                    btn_sz,
                                    false,
                                );
                            } else {
                                let is_pack = self.has_pack_or_dependencies(&item.id);
                                let install_lbl = if is_pack { "Install Pack" } else { "Install" };
                                let draw_w = if is_pack {
                                    (font.text_width_sized(install_lbl, btn_sz) + 12.0).max(66.0)
                                } else {
                                    right_w
                                };
                                let draw_rect = Rect::from_xywh(
                                    (bounds.max_x() - draw_w - 8.0).max(col_x),
                                    btn_y,
                                    draw_w,
                                    btn_h,
                                );
                                scene.push_quad(
                                    Quad::new(draw_rect)
                                        .with_background(theme.widgets.button_bg)
                                        .with_corner_radius(2.0),
                                );
                                Self::push_centered_pill_text(
                                    scene,
                                    install_lbl,
                                    draw_rect,
                                    theme.chrome.button_fg,
                                    font,
                                    btn_sz,
                                    false,
                                );
                                let click_target = if is_pack {
                                    ExtensionsClickTarget::InstallPackBtn {
                                        namespace: item.namespace.clone(),
                                        name: item.name.clone(),
                                    }
                                } else {
                                    ExtensionsClickTarget::InstallBtn {
                                        namespace: item.namespace.clone(),
                                        name: item.name.clone(),
                                        version: item.version.clone(),
                                    }
                                };
                                Self::push_clipped_target(
                                    &mut targets,
                                    draw_rect,
                                    body_rect,
                                    click_target,
                                );
                            }
                        }
                    }
                    if self.has_more_results || self.is_loading_more {
                        let more_y = layout
                            .marketplace_rows
                            .last()
                            .map(|(_, r)| r.max_y() + 4.0)
                            .unwrap_or_else(|| mkt_header_rect.max_y() + 4.0);
                        let lm_rect = Rect::from_xywh(
                            bounds.min_x() + 12.0,
                            more_y,
                            (bounds.width() - 24.0).max(60.0),
                            22.0,
                        );
                        if lm_rect.max_y() > body_rect.min_y()
                            && lm_rect.min_y() < body_rect.max_y()
                        {
                            let lm_lbl = if self.is_loading_more {
                                "Loading more...".to_string()
                            } else {
                                format!(
                                    "Load More ({} of {})",
                                    self.marketplace_results.len(),
                                    self.total_marketplace_results
                                )
                            };
                            scene.push_finite_quad(
                                Quad::new(lm_rect)
                                    .with_background(theme.widgets.button_secondary_bg)
                                    .with_border(theme.panel_border, 1.0)
                                    .with_corner_radius(2.0),
                            );
                            let sz = (font.font_size * 0.76).max(9.0);
                            Self::push_centered_pill_text(
                                scene,
                                lm_lbl,
                                lm_rect,
                                theme.chrome.button_secondary_fg,
                                font,
                                sz,
                                false,
                            );
                            if !self.is_loading_more {
                                Self::push_clipped_target(
                                    &mut targets,
                                    lm_rect,
                                    body_rect,
                                    ExtensionsClickTarget::LoadMoreBtn,
                                );
                            }
                        }
                    }
                }
            }
        }

        theme.push_scrollbar(
            scene,
            layout.body_rect,
            self.compute_total_content_height(),
            self.scroll_top,
        );
        scene.pop_clip();

        // 5. Optional Status / Loading Footer
        let footer_text = self.status_message.as_deref().or(if self.is_loading {
            Some("Loading extensions...")
        } else {
            None
        });
        if let Some(status) = footer_text {
            let footer_h = 22.0;
            let footer_rect = Rect::from_xywh(
                bounds.min_x(),
                bounds.max_y() - footer_h,
                bounds.width(),
                footer_h,
            );
            scene.push_quad(
                Quad::new(footer_rect)
                    .with_background(theme.panel_bg)
                    .with_border_edges(theme.panel_border, Edges::new(1.0, 0.0, 0.0, 0.0)),
            );
            let msg =
                truncate_text_to_width(status, (bounds.width() - 16.0).max(20.0), font, 0.78);
            let status_color = if self.is_offline_fallback
                || status.to_ascii_lowercase().contains("fail")
                || status.to_ascii_lowercase().contains("error")
            {
                theme.editor_warning_foreground
            } else {
                theme.tab_inactive_fg
            };
            scene.push_text(
                GlyphRun::new(
                    msg,
                    Point::new(bounds.min_x() + 8.0, footer_rect.min_y() + 4.0),
                    footer_rect,
                    status_color,
                    font.font_size * 0.78,
                )
                .with_font_metrics(font),
            );
        }

        // 6. Floating Filter or More Actions popup menu (rendered last -> top z-order)
        if self.filter_menu_open {
            let menu_w = (bounds.width() - 24.0).clamp(150.0, 230.0);
            let item_h = 20.0;
            let menu_h = FILTER_PRESETS.len() as f32 * item_h + 8.0;
            let menu_rect = Rect::from_xywh(
                (input_rect.max_x() - menu_w).max(bounds.min_x() + 8.0),
                input_rect.max_y() + 2.0,
                menu_w,
                menu_h,
            );
            scene.push_finite_quad(
                Quad::new(menu_rect)
                    .with_background(theme.widgets.menu_bg)
                    .with_border(theme.widgets.menu_border, 1.0)
                    .with_corner_radius(4.0),
            );
            let m_sz = (font.font_size * 0.84).max(10.0);
            for (idx, (label, preset)) in FILTER_PRESETS.iter().enumerate() {
                let iy = menu_rect.min_y() + 4.0 + idx as f32 * item_h;
                let item_rect = Rect::from_xywh(menu_rect.min_x() + 2.0, iy, menu_w - 4.0, item_h);
                if self.search_query.trim().eq_ignore_ascii_case(preset) {
                    scene.push_finite_quad(
                        Quad::new(item_rect)
                            .with_background(theme.widgets.menu_selection_bg)
                            .with_corner_radius(2.0),
                    );
                }
                scene.push_finite_text(
                    GlyphRun::new(
                        format!("{}  {}", label, preset),
                        Point::new(item_rect.min_x() + 8.0, iy + 4.0),
                        item_rect,
                        theme.widgets.menu_fg,
                        m_sz,
                    )
                    .with_font_metrics(font),
                );
                Self::push_clipped_target(
                    &mut targets,
                    item_rect,
                    bounds,
                    ExtensionsClickTarget::FilterOption((*preset).to_string()),
                );
            }
        } else if self.more_menu_open {
            let menu_w = (bounds.width() - 20.0).clamp(170.0, 235.0);
            let item_h = 21.0;
            let menu_h = MORE_MENU_ACTIONS.len() as f32 * item_h + 8.0;
            let menu_rect = Rect::from_xywh(
                (bounds.max_x() - menu_w - 8.0).max(bounds.min_x() + 8.0),
                bounds.min_y() + 26.0,
                menu_w,
                menu_h,
            );
            scene.push_finite_quad(
                Quad::new(menu_rect)
                    .with_background(theme.widgets.menu_bg)
                    .with_border(theme.widgets.menu_border, 1.0)
                    .with_corner_radius(4.0),
            );
            let m_sz = (font.font_size * 0.84).max(10.0);
            for (idx, (label, act_key)) in MORE_MENU_ACTIONS.iter().enumerate() {
                let iy = menu_rect.min_y() + 4.0 + idx as f32 * item_h;
                let item_rect = Rect::from_xywh(menu_rect.min_x() + 2.0, iy, menu_w - 4.0, item_h);
                scene.push_finite_text(
                    GlyphRun::new(
                        (*label).to_string(),
                        Point::new(item_rect.min_x() + 8.0, iy + 4.0),
                        item_rect,
                        theme.widgets.menu_fg,
                        m_sz,
                    )
                    .with_font_metrics(font),
                );
                Self::push_clipped_target(
                    &mut targets,
                    item_rect,
                    bounds,
                    ExtensionsClickTarget::MoreMenuAction((*act_key).to_string()),
                );
            }
        }

        *self.click_targets.write() = targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.is_finite_positive()
                    || !mouse.position.x.is_finite()
                    || !mouse.position.y.is_finite()
                    || mouse.button != MouseButton::Left
                    || !bounds.contains(mouse.position)
                {
                    self.filter_menu_open = false;
                    self.more_menu_open = false;
                    return EventResult::Ignored;
                }

                let matched = self
                    .click_targets
                    .read()
                    .iter()
                    .rev()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, target)| target.clone());

                if self.filter_menu_open || self.more_menu_open {
                    let filter_open = self.filter_menu_open;
                    let more_open = self.more_menu_open;
                    self.filter_menu_open = false;
                    self.more_menu_open = false;
                    match matched {
                        Some(ExtensionsClickTarget::FilterOption(preset)) if filter_open => {
                            self.search_focused = true;
                            self.set_query_from_preset(&preset);
                        }
                        Some(ExtensionsClickTarget::MoreMenuAction(key)) if more_open => {
                            match key.as_str() {
                                "checkUpdates" => {
                                    self.last_action = Some(ExtensionsViewAction::CheckForUpdates);
                                }
                                "applyUpdates" => {
                                    self.pending_extended_actions
                                        .push(ExtensionsExtendedAction::ApplyScheduledUpdates);
                                    self.status_message =
                                        Some("Applying available extension updates...".to_string());
                                }
                                "installVsix" => {
                                    self.last_action = Some(ExtensionsViewAction::InstallVsix);
                                }
                                "showInstalled" => {
                                    self.show_running_extensions = false;
                                    self.set_query_from_preset("@installed");
                                }
                                "showPopular" => {
                                    self.show_running_extensions = false;
                                    self.set_query_from_preset("@popular");
                                }
                                "showRunning" => {
                                    self.toggle_running_extensions(!self.show_running_extensions);
                                }
                                "startBisect" => {
                                    self.show_running_extensions = false;
                                    if let Err(err) = self.start_extension_bisect() {
                                        self.status_message =
                                            Some(format!("Bisect start failed: {}", err));
                                    }
                                }
                                "toggleCpuProfile" => {
                                    let recording = self
                                        .profiler
                                        .as_ref()
                                        .is_some_and(|p| p.is_cpu_profiling());
                                    if recording {
                                        if let Err(err) = self.stop_cpu_profile() {
                                            self.status_message = Some(err);
                                        }
                                    } else if let Err(err) = self.start_cpu_profile() {
                                        self.status_message = Some(err);
                                    }
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                    return EventResult::Consumed;
                }

                match matched {
                    Some(ExtensionsClickTarget::FilterOption(_))
                    | Some(ExtensionsClickTarget::MoreMenuAction(_)) => {}
                    Some(ExtensionsClickTarget::FilterBtn) => {
                        self.filter_menu_open = !self.filter_menu_open;
                        self.more_menu_open = false;
                    }
                    Some(ExtensionsClickTarget::MoreActionsBtn) => {
                        self.more_menu_open = !self.more_menu_open;
                        self.filter_menu_open = false;
                    }
                    Some(ExtensionsClickTarget::RefreshBtn) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.refresh_installed();
                        if self.async_mode {
                            self.is_loading = true;
                            self.status_message = Some("Refreshing extensions...".to_string());
                            self.last_action = Some(ExtensionsViewAction::Refresh);
                        } else {
                            let _ = self.execute_search_sync();
                            self.last_action = Some(ExtensionsViewAction::Refresh);
                        }
                    }
                    Some(ExtensionsClickTarget::SearchInput) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = true;
                        let font = self.last_font.read().clone();
                        let layout = self.compute_layout(bounds);
                        let clip = self
                            .last_search_text_rect
                            .read()
                            .unwrap_or_else(|| self.search_text_clip_rect(layout.search_rect));
                        let sz = (font.font_size * 0.9).max(1.0);
                        self.search_input.handle_mouse_down(
                            &self.search_query,
                            mouse,
                            clip.min_x(),
                            clip.width(),
                            &font,
                            sz,
                        );
                    }
                    Some(ExtensionsClickTarget::ClearSearch) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = true;
                        self.search_input.caret = 0;
                        self.search_input.clear_selection();
                        self.search_input.scroll_x = 0.0;
                        self.apply_search_query("");
                        if self.async_mode {
                            self.cancel_debounced_search();
                            self.last_action = Some(ExtensionsViewAction::ExecuteSearch(String::new()));
                        }
                    }
                    Some(ExtensionsClickTarget::ToggleInstalledSection) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.installed_collapsed = !self.installed_collapsed;
                        self.search_focused = false;
                    }
                    Some(ExtensionsClickTarget::ToggleMarketplaceSection) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.marketplace_collapsed = !self.marketplace_collapsed;
                        self.search_focused = false;
                    }
                    Some(ExtensionsClickTarget::ToggleRecommendedSection) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.recommended_collapsed = !self.recommended_collapsed;
                        self.search_focused = false;
                    }
                    Some(ExtensionsClickTarget::SelectRow(id)) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.selected_id = Some(id.clone());
                        self.search_focused = false;
                        self.last_action = Some(ExtensionsViewAction::OpenDetail(id));
                    }
                    Some(ExtensionsClickTarget::EnableBtn(id)) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = false;
                        if let Err(err) = self.set_extension_enabled(&id, true) {
                            self.status_message = Some(format!("Enable failed: {}", err));
                        }
                    }
                    Some(ExtensionsClickTarget::DisableBtn(id)) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = false;
                        if let Err(err) = self.set_extension_enabled(&id, false) {
                            self.status_message = Some(format!("Disable failed: {}", err));
                        }
                    }
                    Some(ExtensionsClickTarget::ToggleWorkspaceEnableBtn(id)) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = false;
                        let currently_enabled = self
                            .installed
                            .iter()
                            .find(|i| i.id.eq_ignore_ascii_case(&id))
                            .is_some_and(|i| i.enabled);
                        let res = if currently_enabled {
                            self.disable_extension_for_workspace(&id)
                        } else {
                            self.enable_extension_for_workspace(&id)
                        };
                        if let Err(err) = res {
                            self.status_message = Some(format!("Workspace toggle failed: {}", err));
                        }
                    }
                    Some(ExtensionsClickTarget::InstallPackBtn { namespace, name }) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = false;
                        let ext_id = ExtensionInstaller::extension_id(&namespace, &name);
                        if !self.async_mode && self.installer.is_some() {
                            if let Err(err) = self.install_with_pack_sync(&namespace, &name, false)
                            {
                                self.status_message = Some(format!("Pack install failed: {}", err));
                            }
                        } else {
                            self.mark_installing(&ext_id, true);
                            self.status_message = Some(format!("Installing pack {}...", ext_id));
                            self.pending_extended_actions.push(
                                ExtensionsExtendedAction::InstallWithPack {
                                    namespace,
                                    name,
                                    pre_release: false,
                                },
                            );
                        }
                    }
                    Some(ExtensionsClickTarget::InstallRecommendedBtn(id)) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = false;
                        if !self.async_mode && self.installer.is_some() {
                            if let Some((ns, nm)) = id.split_once('.') {
                                if let Err(err) = self.execute_install_sync(ns, nm, None) {
                                    self.status_message = Some(format!("Install failed: {}", err));
                                }
                            }
                        } else {
                            self.mark_installing(&id, true);
                            self.status_message = Some(format!("Installing {}...", id));
                            self.last_action = Some(ExtensionsViewAction::InstallRecommended(id));
                        }
                    }
                    Some(ExtensionsClickTarget::LoadMoreBtn) => {
                        if let Err(err) = self.load_next_page_sync() {
                            self.status_message = Some(format!("Load more failed: {}", err));
                        }
                    }
                    Some(ExtensionsClickTarget::BisectGoodBtn) => {
                        if let Err(err) = self.respond_extension_bisect(BisectResponse::Good) {
                            self.status_message = Some(format!("Bisect error: {}", err));
                        }
                    }
                    Some(ExtensionsClickTarget::BisectBadBtn) => {
                        if let Err(err) = self.respond_extension_bisect(BisectResponse::Bad) {
                            self.status_message = Some(format!("Bisect error: {}", err));
                        }
                    }
                    Some(ExtensionsClickTarget::BisectCantReproBtn) => {
                        if let Err(err) =
                            self.respond_extension_bisect(BisectResponse::CantReproduce)
                        {
                            self.status_message = Some(format!("Bisect error: {}", err));
                        }
                    }
                    Some(ExtensionsClickTarget::BisectStopBtn) => {
                        if let Err(err) = self.stop_extension_bisect() {
                            self.status_message = Some(format!("Bisect stop error: {}", err));
                        }
                    }
                    Some(ExtensionsClickTarget::CpuProfileStartBtn) => {
                        if let Err(err) = self.start_cpu_profile() {
                            self.status_message = Some(err);
                        }
                    }
                    Some(ExtensionsClickTarget::CpuProfileStopBtn) => {
                        if let Err(err) = self.stop_cpu_profile() {
                            self.status_message = Some(err);
                        }
                    }
                    Some(ExtensionsClickTarget::CpuProfileExportBtn) => {
                        self.pending_extended_actions
                            .push(ExtensionsExtendedAction::ExportCpuProfile);
                        self.status_message =
                            Some("Exported .cpuprofile action queued".to_string());
                    }
                    Some(ExtensionsClickTarget::CloseRunningExtensionsBtn) => {
                        self.toggle_running_extensions(false);
                    }
                    Some(ExtensionsClickTarget::UninstallBtn(id)) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = false;
                        if let Err(err) = self.uninstall_extension(&id) {
                            self.status_message = Some(format!("Uninstall failed: {}", err));
                        }
                    }
                    Some(ExtensionsClickTarget::UpdateBtn(id)) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = false;
                        self.mark_installing(&id, true);
                        self.status_message = Some(format!("Updating {}...", id));
                        self.last_action = Some(ExtensionsViewAction::UpdateExtension(id));
                    }
                    Some(ExtensionsClickTarget::InstallBtn {
                        namespace,
                        name,
                        version,
                    }) => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        let ext_id = ExtensionInstaller::extension_id(&namespace, &name);
                        self.selected_id = Some(ext_id.clone());
                        self.search_focused = false;
                        let ver_opt = if version.is_empty() {
                            None
                        } else {
                            Some(version.as_str())
                        };
                        if !self.async_mode && self.installer.is_some() {
                            if let Err(err) = self.execute_install_sync(&namespace, &name, ver_opt) {
                                self.status_message = Some(format!("Install failed: {}", err));
                                self.last_action = None;
                            }
                        } else {
                            self.mark_installing(&ext_id, true);
                            self.status_message = Some(format!("Installing {}...", ext_id));
                            self.last_action = Some(ExtensionsViewAction::Install {
                                namespace,
                                name,
                                version: ver_opt.map(|v| v.to_string()),
                            });
                        }
                    }
                    None => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = false;
                    }
                }
                EventResult::Consumed
            }
            InputEvent::MouseMove(mv) => {
                if !self.search_input.dragging {
                    return EventResult::Ignored;
                }
                let font = self.last_font.read().clone();
                let layout = self.compute_layout(bounds);
                let clip = self
                    .last_search_text_rect
                    .read()
                    .unwrap_or_else(|| self.search_text_clip_rect(layout.search_rect));
                let sz = (font.font_size * 0.9).max(1.0);
                if self.search_input.handle_mouse_move(
                    &self.search_query,
                    mv.position,
                    clip.min_x(),
                    clip.width(),
                    &font,
                    sz,
                ) {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::MouseUp(_) => {
                if self.search_input.handle_mouse_up() {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ImeCommit(text) => {
                if !self.search_focused || text.is_empty() {
                    return EventResult::Ignored;
                }
                let mut next = self.search_query.clone();
                if self.search_input.insert_str(&mut next, text) {
                    self.apply_search_query(&next);
                    let font = self.last_font.read().clone();
                    let layout = self.compute_layout(bounds);
                    let clip = self.search_text_clip_rect(layout.search_rect);
                    self.search_input.ensure_caret_visible(
                        &self.search_query,
                        clip.width(),
                        &font,
                        (font.font_size * 0.9).max(1.0),
                    );
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                if !self.search_focused {
                    return EventResult::Ignored;
                }
                let mut next = self.search_query.clone();
                let outcome = self.search_input.handle_key_down(&mut next, key);
                match outcome {
                    TextInputOutcome::Submit => {
                        self.cancel_debounced_search();
                        if self.async_mode {
                            let parsed = self.parsed_query();
                            if parsed.should_query_remote_marketplace() {
                                self.is_loading = true;
                                self.status_message = Some("Searching marketplace...".to_string());
                                self.last_action = Some(ExtensionsViewAction::ExecuteSearch(
                                    self.search_query.clone(),
                                ));
                            } else {
                                self.last_action = Some(ExtensionsViewAction::Search(
                                    self.search_query.clone(),
                                ));
                            }
                        } else {
                            let _ = self.execute_search_sync();
                        }
                        EventResult::Consumed
                    }
                    TextInputOutcome::EscapeCleared => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.apply_search_query("");
                        EventResult::Consumed
                    }
                    TextInputOutcome::EscapeUnfocused => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.search_focused = false;
                        EventResult::Consumed
                    }
                    TextInputOutcome::Changed => {
                        self.filter_menu_open = false;
                        self.more_menu_open = false;
                        self.apply_search_query(&next);
                        let font = self.last_font.read().clone();
                        let layout = self.compute_layout(bounds);
                        let clip = self.search_text_clip_rect(layout.search_rect);
                        self.search_input.ensure_caret_visible(
                            &self.search_query,
                            clip.width(),
                            &font,
                            (font.font_size * 0.9).max(1.0),
                        );
                        EventResult::Consumed
                    }
                    TextInputOutcome::Consumed => {
                        let font = self.last_font.read().clone();
                        let layout = self.compute_layout(bounds);
                        let clip = self.search_text_clip_rect(layout.search_rect);
                        self.search_input.ensure_caret_visible(
                            &self.search_query,
                            clip.width(),
                            &font,
                            (font.font_size * 0.9).max(1.0),
                        );
                        EventResult::Consumed
                    }
                    TextInputOutcome::Ignored => EventResult::Ignored,
                }
            }
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.is_finite_positive()
                    || !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let footer_h = if self.status_message.is_some() || self.is_loading {
                    22.0
                } else {
                    0.0
                };
                let viewport_h = (bounds.height() - 28.0 - 32.0 - footer_h).max(0.0);
                let content_h = self.compute_total_content_height();
                let max_scroll = (content_h - viewport_h).max(0.0);
                let max_scroll = if max_scroll.is_finite() { max_scroll } else { 0.0 };
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top
                } else {
                    0.0
                };
                if !scroll.delta_y.is_finite() {
                    self.scroll_top = safe_scroll.clamp(0.0, max_scroll);
                    return EventResult::Ignored;
                }
                let raw = safe_scroll - scroll.delta_y;
                self.scroll_top = if raw.is_nan() {
                    0.0
                } else {
                    raw.clamp(0.0, max_scroll)
                };
                self.trigger_infinite_scroll_if_needed(viewport_h);
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

/// Colour of VS Code's default extension icon, shown until (or instead of) a real logo.
const DEFAULT_EXTENSION_ICON_FG: Rgba = Rgba {
    r: 0.55,
    g: 0.55,
    b: 0.55,
    a: 1.0,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Hand-test note P10: rows show the real logo when loaded, else VS Code's default icon.
    #[test]
    fn extension_rows_show_logo_or_default_icon_not_a_monogram() {
        let mut view = ExtensionsSidebarView::new();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render_row_badge(&mut scene, &font, "pub.alpha", "Alpha", 10.0, 10.0);
        let icon = rustcode_platform::render::codicon("extensions").unwrap().to_string();
        assert!(scene.glyph_runs().iter().any(|r| r.text == icon));
        assert!(!scene.glyph_runs().iter().any(|r| r.text == "A" || r.text == "AL"));

        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#;
        view.set_extension_icon_bytes("pub.alpha", svg, Some("image/svg+xml")).unwrap();
        let mut scene = Scene::new();
        view.render_row_badge(&mut scene, &font, "pub.alpha", "Alpha", 10.0, 10.0);
        assert_eq!(scene.images().len(), 1);
        assert!(scene.glyph_runs().is_empty());
    }
    use rustcode_ext_host::marketplace::MockHttpTransport;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyCode, KeyEvent, MouseEvent, MouseMoveEvent, ScrollEvent};
    use serde_json::json;

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), now))
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
            }
        }
        !crc
    }

    fn create_test_vsix(manifest_json: &str) -> Vec<u8> {
        let name = b"extension/package.json";
        let data = manifest_json.as_bytes();
        let crc = crc32(data);
        let len = data.len() as u32;
        let name_len = name.len() as u16;

        let mut out = Vec::new();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(data);

        let cd_offset = out.len() as u32;
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name);

        let cd_size = (out.len() as u32) - cd_offset;
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn center(rect: Rect) -> Point {
        Point::new(rect.min_x() + rect.width() * 0.5, rect.min_y() + rect.height() * 0.5)
    }

    #[test]
    fn test_extensions_view_default_render_and_search_filtering() {
        let mut view = ExtensionsSidebarView::new();
        assert!(view.installer.is_none());
        assert!(!view.marketplace_results.is_empty());

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Extensions"));
        assert!(scene.contains_text("Search Extensions in Marketplace"));
        assert!(scene.contains_text("INSTALLED (0)"));
        assert!(scene.contains_text("MARKETPLACE ("));
        assert!(scene.contains_text("rust-analyzer"));

        // Click search input and type "python"
        let search_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::SearchInput => Some(*r),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(center(search_rect), MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(view.search_focused);

        for ch in "python".chars() {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        assert_eq!(view.search_query, "python");
        assert_eq!(view.filtered_marketplace().len(), 1);
        assert_eq!(view.filtered_marketplace()[0].name, "python");

        // Escape clears query, second Escape unfocuses
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.search_query, "");
        assert!(view.search_focused);

        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(!view.search_focused);
    }

    #[test]
    fn test_search_input_clipboard_selection_and_filters() {
        let mut view = ExtensionsSidebarView::new();
        let clipboard = Arc::new(parking_lot::Mutex::new(String::from("prettier")));
        let cb_r = Arc::clone(&clipboard);
        let cb_w = Arc::clone(&clipboard);
        view.set_clipboard_callbacks(
            Arc::new(move || Some(cb_r.lock().clone())),
            Arc::new(move |s| *cb_w.lock() = s.to_string()),
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        view.render(bounds, &theme, &font, &mut Scene::new());
        view.search_focused = true;

        let ctrl = Modifiers {
            ctrl: true,
            shift: false,
            alt: false,
            meta: false,
        };
        let shift = Modifiers {
            ctrl: false,
            shift: true,
            alt: false,
            meta: false,
        };

        // Ctrl+V pastes "prettier"
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('v'), ctrl)),
            bounds,
        );
        assert_eq!(view.search_query, "prettier");
        assert_eq!(view.search_input.caret, 8);

        // Ctrl+A selects all, Ctrl+C copies, typing replaces selection
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('a'), ctrl)),
            bounds,
        );
        assert_eq!(view.search_input.selection_range(&view.search_query), Some((0, 8)));
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl)),
            bounds,
        );
        assert_eq!(*clipboard.lock(), "prettier");

        // Replace selection by typing "rust"
        for ch in "rust".chars() {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        assert_eq!(view.search_query, "rust");

        // Shift+Left selects "st" and Ctrl+X cuts it
        view.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, shift)), bounds);
        view.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, shift)), bounds);
        assert_eq!(view.search_input.selected_text(&view.search_query), Some("st"));
        view.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('x'), ctrl)), bounds);
        assert_eq!(view.search_query, "ru");
        assert_eq!(*clipboard.lock(), "st");

        // Mouse drag selection inside search box
        view.apply_search_query("hello world");
        view.render(bounds, &theme, &font, &mut Scene::new());
        let text_rect = view.last_search_text_rect.read().unwrap();
        let down_pt = Point::new(text_rect.min_x() + 1.0, text_rect.min_y() + 6.0);
        let drag_pt = Point::new(text_rect.min_x() + 80.0, text_rect.min_y() + 6.0);
        view.handle_event(&InputEvent::MouseDown(MouseEvent::new(down_pt, MouseButton::Left)), bounds);
        assert!(view.is_search_dragging());
        view.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: drag_pt }), bounds);
        view.handle_event(&InputEvent::MouseUp(MouseEvent::new(drag_pt, MouseButton::Left)), bounds);
        assert!(!view.is_search_dragging());
        assert!(view.search_input.selection_range(&view.search_query).is_some());

        // Special filters (@installed, @popular, @category:"Themes")
        view.apply_search_query("@installed");
        assert!(view.filtered_marketplace().is_empty());
        view.apply_search_query("@category:\"Themes\"");
        assert!(!view.filtered_marketplace().is_empty());
        assert!(view
            .filtered_marketplace()
            .iter()
            .all(|e| e.categories.iter().any(|c| c.eq_ignore_ascii_case("Themes"))));
        view.apply_search_query("@popular");
        assert!(view.filtered_installed().is_empty());
        assert!(!view.filtered_marketplace().is_empty());
    }

    #[test]
    fn test_clicking_row_emits_open_detail_and_debounced_search_fires() {
        let mut view = ExtensionsSidebarView::new();
        view.async_mode = true;
        view.debounce_duration = Duration::from_millis(0);

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        view.render(bounds, &theme, &font, &mut Scene::new());

        // Typing schedules debounced search
        view.search_focused = true;
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('r'), Modifiers::none())),
            bounds,
        );
        assert_eq!(view.take_due_debounced_search(), Some("r".to_string()));
        assert_eq!(view.take_due_debounced_search(), None);

        // Clicking a marketplace row emits OpenDetail
        view.apply_search_query("");
        view.render(bounds, &theme, &font, &mut Scene::new());
        let row_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::SelectRow(id) if id == "rust-lang.rust-analyzer" => Some(*r),
                _ => None,
            })
            .unwrap();
        // Click top-left of row (away from Install button)
        let pt = Point::new(row_rect.min_x() + 12.0, row_rect.min_y() + 10.0);
        view.handle_event(&InputEvent::MouseDown(MouseEvent::new(pt, MouseButton::Left)), bounds);
        assert_eq!(
            view.last_action,
            Some(ExtensionsViewAction::OpenDetail(
                "rust-lang.rust-analyzer".to_string()
            ))
        );
    }

    #[tokio::test]
    async fn test_extensions_view_install_enable_disable_uninstall_with_mock_transport() {
        let temp_dir = unique_temp_dir("rustcode_ext_view_lifecycle");
        let transport = Arc::new(MockHttpTransport::new());

        let vsix_bytes = create_test_vsix(
            r#"{
                "name": "mock-tool",
                "publisher": "mockpub",
                "version": "1.2.3",
                "displayName": "Mock Tool",
                "description": "A mocked extension"
            }"#,
        );
        let dl_url = "https://open-vsx.org/api/mockpub/mock-tool/1.2.3/file/mock-tool.vsix";
        transport.set_response(
            "https://open-vsx.org/api/-/search?query=mock&size=20&offset=0",
            serde_json::to_vec(&json!({
                "totalSize": 1,
                "extensions": [{
                    "namespace": "mockpub",
                    "name": "mock-tool",
                    "version": "1.2.3",
                    "displayName": "Mock Tool",
                    "description": "A mocked extension",
                    "downloadUrl": dl_url
                }]
            }))
            .unwrap(),
        );
        transport.set_response(
            "https://open-vsx.org/api/mockpub/mock-tool/1.2.3",
            serde_json::to_vec(&json!({
                "namespace": "mockpub",
                "name": "mock-tool",
                "version": "1.2.3",
                "displayName": "Mock Tool",
                "downloadUrl": dl_url
            }))
            .unwrap(),
        );
        transport.set_response(dl_url, vsix_bytes);

        let client = Arc::new(MarketplaceClient::new(
            "https://open-vsx.org/api",
            transport,
        ));
        let installer = Arc::new(ExtensionInstaller::new(client.clone(), &temp_dir));

        let mut view = ExtensionsSidebarView::new().with_installer(installer.clone());
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        view.render(bounds, &theme, &font, &mut Scene::new());
        let search_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::SearchInput => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(center(search_rect), MouseButton::Left)),
            bounds,
        );
        for ch in "mock".chars() {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            view.last_action,
            Some(ExtensionsViewAction::Search("mock".to_string()))
        );

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Mock Tool"));
        assert!(scene.contains_text("Install"));

        let install_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::InstallBtn { name, .. } if name == "mock-tool" => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(center(install_rect), MouseButton::Left)),
            bounds,
        );
        assert_eq!(view.installed.len(), 1);
        assert_eq!(view.installed[0].id, "mockpub.mock-tool");
        assert!(view.installed[0].enabled);
        assert!(matches!(
            view.last_action,
            Some(ExtensionsViewAction::Install { .. })
        ));

        let mut scene_inst = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_inst);
        assert!(scene_inst.contains_text("INSTALLED (1)"));
        assert!(scene_inst.contains_text("Installed"));
        assert!(scene_inst.contains_text("Disable"));

        let disable_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::DisableBtn(id) if id == "mockpub.mock-tool" => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(center(disable_rect), MouseButton::Left)),
            bounds,
        );
        assert!(!view.installed[0].enabled);
        assert!(!installer.is_enabled("mockpub.mock-tool"));
        assert_eq!(
            view.last_action,
            Some(ExtensionsViewAction::Disable {
                id: "mockpub.mock-tool".to_string()
            })
        );

        let mut scene_dis = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_dis);
        assert!(scene_dis.contains_text("Enable"));
        let enable_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::EnableBtn(id) if id == "mockpub.mock-tool" => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(center(enable_rect), MouseButton::Left)),
            bounds,
        );
        assert!(view.installed[0].enabled);
        assert!(installer.is_enabled("mockpub.mock-tool"));
        assert_eq!(
            view.last_action,
            Some(ExtensionsViewAction::Enable {
                id: "mockpub.mock-tool".to_string()
            })
        );

        view.render(bounds, &theme, &font, &mut Scene::new());
        let uninstall_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::UninstallBtn(id) if id == "mockpub.mock-tool" => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(center(uninstall_rect), MouseButton::Left)),
            bounds,
        );
        assert!(view.installed.is_empty());
        assert!(installer.list_installed().is_empty());
        assert!(!view.marketplace_results[0].is_installed);
        assert_eq!(
            view.last_action,
            Some(ExtensionsViewAction::Uninstall {
                id: "mockpub.mock-tool".to_string()
            })
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_extensions_view_collapse_and_scroll_clamping() {
        let mut view = ExtensionsSidebarView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 220.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        view.render(bounds, &theme, &font, &mut Scene::new());
        assert!(view.scroll_top == 0.0);

        let res = view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 120.0), 0.0, -120.0)),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(view.scroll_top > 0.0);

        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 120.0), 0.0, 5000.0)),
            bounds,
        );
        assert_eq!(view.scroll_top, 0.0);

        view.render(bounds, &theme, &font, &mut Scene::new());
        let mkt_toggle = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::ToggleMarketplaceSection => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(center(mkt_toggle), MouseButton::Left)),
            bounds,
        );
        assert!(view.marketplace_collapsed);

        view.scroll_top = 80.0;
        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 120.0), 0.0, -20.0)),
            bounds,
        );
        assert_eq!(view.scroll_top, 0.0);
    }

    #[tokio::test]
    async fn test_failed_install_does_not_emit_install_action() {
        let temp_dir = unique_temp_dir("rustcode_ext_failed_install");
        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new(
            "https://open-vsx.org/api",
            transport,
        ));
        let installer = Arc::new(ExtensionInstaller::new(client, &temp_dir));

        let mut view = ExtensionsSidebarView::new().with_installer(installer);
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        view.render(bounds, &theme, &font, &mut Scene::new());
        let install_rect = view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::InstallBtn { .. } => Some(*r),
                _ => None,
            })
            .unwrap();

        view.last_action = Some(ExtensionsViewAction::Search("prior".to_string()));
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(center(install_rect), MouseButton::Left)),
            bounds,
        );

        assert!(view
            .status_message
            .as_deref()
            .is_some_and(|s| s.starts_with("Install failed:")));
        assert_eq!(view.last_action, None);
        assert!(view.installing_ids.is_empty());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_extensions_view_non_finite_bounds_and_nan_scrollwheel_no_panic_no_poison() {
        use rustcode_platform::render::{SceneNode, Size};

        let mut view = ExtensionsSidebarView::new();
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let bad_bounds = [
            Rect::new(Point::new(f32::NAN, f32::NAN), Size::new(1024.0, 768.0)),
            Rect::new(Point::zero(), Size::new(280.0, f32::NAN)),
            Rect::from_xywh(f32::INFINITY, 0.0, 280.0, 600.0),
            Rect::from_xywh(0.0, 0.0, f32::INFINITY, 600.0),
        ];

        for &b in &bad_bounds {
            let layout = view.compute_layout(b);
            assert!(layout.search_rect.is_finite());
            assert!(layout.body_rect.is_finite());
            assert!(layout.installed_list_rect.is_finite());
            assert!(layout.marketplace_list_rect.is_finite());

            let mut scene = Scene::new();
            view.render(b, &theme, &font, &mut scene);
            assert!(scene.nodes().is_empty());
        }

        let valid_bounds = Rect::from_xywh(0.0, 0.0, 280.0, 200.0);
        view.scroll_top = 10.0;
        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 120.0), 0.0, f32::NAN)),
            valid_bounds,
        );
        assert!(view.scroll_top.is_finite());

        let mut scene = Scene::new();
        view.render(valid_bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("MARKETPLACE"));
        for node in scene.nodes() {
            if let SceneNode::Quad(q) = node {
                assert!(q.bounds.is_finite());
            }
        }
    }

    #[test]
    fn test_popup_menu_blocks_click_through_and_local_filter_clears_loading() {
        let mut view = ExtensionsSidebarView::new();
        view.async_mode = true;
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 620.0);

        // 1. Local-only filter (@installed / @recommended) clears in-flight loading state
        view.is_loading = true;
        view.is_offline_fallback = true;
        view.status_message = Some("Searching marketplace...".to_string());
        view.apply_search_query("@installed");
        assert!(!view.is_loading);
        assert!(!view.is_offline_fallback);
        assert_eq!(view.status_message, None);

        view.is_loading = true;
        view.status_message = Some("Refreshing extensions...".to_string());
        view.apply_search_query("@recommended");
        assert!(!view.is_loading);
        assert_eq!(view.status_message, None);

        // 2. While Filter popup is open, clicking an underlying Install button OUTSIDE
        //    the popup (and clicking the popup's 4px top padding) must only close the
        //    popup without triggering Install or OpenDetail.
        view.apply_search_query("");
        view.filter_menu_open = true;
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let filter_option_rects: Vec<Rect> = view
            .click_targets
            .read()
            .iter()
            .filter(|(_, t)| matches!(t, ExtensionsClickTarget::FilterOption(_)))
            .map(|(r, _)| *r)
            .collect();
        let install_rect = view
            .click_targets
            .read()
            .iter()
            .rev()
            .find(|(r, t)| {
                matches!(t, ExtensionsClickTarget::InstallBtn { .. })
                    && !filter_option_rects.iter().any(|fr| fr.contains(center(*r)))
            })
            .map(|(r, _)| *r)
            .expect("underlying Install button outside filter popup should exist");
        view.last_action = None;
        let res = view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(center(install_rect), MouseButton::Left)),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(!view.filter_menu_open);
        assert_eq!(
            view.last_action, None,
            "popup click-through must NOT trigger underlying InstallBtn"
        );
        assert!(view.installing_ids.is_empty());

        // Also test clicking the 4px top padding of the filter popup
        view.filter_menu_open = true;
        let mut scene_pad = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_pad);
        let first_opt = *filter_option_rects.first().expect("filter options");
        let pad_pt = Point::new(first_opt.min_x() + 10.0, first_opt.min_y() - 2.0);
        view.last_action = None;
        let res_pad = view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(pad_pt, MouseButton::Left)),
            bounds,
        );
        assert_eq!(res_pad, EventResult::Consumed);
        assert!(!view.filter_menu_open);
        assert_eq!(
            view.last_action, None,
            "clicking popup padding must NOT fall through to underlying targets"
        );

        // 3. Same guarantee for More Actions popup (clicking underlying row outside popup only closes menu).
        view.more_menu_open = true;
        let mut scene2 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene2);
        let more_option_rects: Vec<Rect> = view
            .click_targets
            .read()
            .iter()
            .filter(|(_, t)| matches!(t, ExtensionsClickTarget::MoreMenuAction(_)))
            .map(|(r, _)| *r)
            .collect();
        let row_rect = view
            .click_targets
            .read()
            .iter()
            .rev()
            .find(|(r, t)| {
                matches!(t, ExtensionsClickTarget::SelectRow(_))
                    && !more_option_rects.iter().any(|mr| mr.contains(center(*r)))
            })
            .map(|(r, _)| *r)
            .expect("underlying row outside more menu should exist");
        view.last_action = None;
        let res2 = view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(center(row_rect), MouseButton::Left)),
            bounds,
        );
        assert_eq!(res2, EventResult::Consumed);
        assert!(!view.more_menu_open);
        assert_eq!(
            view.last_action, None,
            "popup click-through must NOT open underlying row"
        );
    }

    #[test]
    fn test_at_filter_tags_pagination_recommended_icons_bisect_and_profiler_ui() {
        let q = ParsedExtensionQuery::parse(
            "@INSTALLED @outdated @builtin @workspaceUnsupported @category:\"Programming Languages\" @tag:lsp @id:rust-lang.rust-analyzer @ext:.RS @sort:publishedDate \"rust analyzer\"",
        );
        assert!(q.only_installed);
        assert!(q.only_updates);
        assert!(q.only_builtin);
        assert!(q.only_workspace_unsupported);
        assert_eq!(q.category.as_deref(), Some("Programming Languages"));
        assert_eq!(q.tags, vec!["lsp"]);
        assert_eq!(q.ids, vec!["rust-lang.rust-analyzer"]);
        assert_eq!(q.file_extensions, vec!["rs"]);
        assert_eq!(q.sort_key.as_deref(), Some("publishedDate"));
        assert_eq!(q.sort_by.as_deref(), Some("timestamp"));
        assert_eq!(q.keywords, "rust analyzer");

        let q_feat = ParsedExtensionQuery::parse("@featured @recentlyPublished @sort:name");
        assert!(q_feat.featured);
        assert!(q_feat.recently_published);
        assert_eq!(q_feat.sort_key.as_deref(), Some("name"));

        // Pagination append deduplicates & updates has_more_results
        let mut view = ExtensionsSidebarView::new();
        view.async_mode = true;
        view.search_query = "rust".to_string();
        view.set_marketplace_results(SearchResponse {
            total_size: 3,
            extensions: vec![ExtensionMetadata {
                namespace: "pub".into(),
                name: "one".into(),
                version: "1.0.0".into(),
                ..Default::default()
            }],
        });
        assert!(view.has_more_results);
        assert_eq!(view.current_offset, 1);
        view.append_marketplace_page(
            "rust",
            SearchResponse {
                total_size: 3,
                extensions: vec![
                    ExtensionMetadata {
                        namespace: "pub".into(),
                        name: "one".into(),
                        version: "1.0.0".into(),
                        ..Default::default()
                    },
                    ExtensionMetadata {
                        namespace: "pub".into(),
                        name: "two".into(),
                        version: "1.0.0".into(),
                        ..Default::default()
                    },
                ],
            },
        );
        assert_eq!(view.marketplace_results.len(), 2);
        assert!(!view.has_more_results);

        // RECOMMENDED section & real SVG icon rendering
        view.search_query.clear();
        let ws = unique_temp_dir("rustcode_ext_view_recs");
        std::fs::create_dir_all(ws.join(".vscode")).unwrap();
        std::fs::write(
            ws.join(".vscode/extensions.json"),
            r#"{"recommendations":["rust-lang.rust-analyzer"]}"#,
        )
        .unwrap();
        let recs = view.load_workspace_recommendations(Some(&ws), &HashSet::new(), false, 0);
        assert_eq!(recs[0].id, "rust-lang.rust-analyzer");
        assert_eq!(recs[0].source, RecommendationSource::WorkspaceConfig);
        assert!(recs.iter().any(|r| r.id == "esbenp.prettier-vscode"));
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><circle cx="12" cy="12" r="10" fill="red"/></svg>"#;
        view.set_extension_icon_bytes("rust-lang.rust-analyzer", svg, Some("image/svg+xml"))
            .unwrap();

        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 680.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("RECOMMENDED"));
        assert!(!scene.images().is_empty());

        // Workspace enable/disable + Bisect banner + Running Extensions CPU profiler view
        view.installed.push(InstalledExtensionItem {
            id: "pub.alpha".into(),
            publisher: "pub".into(),
            name: "alpha".into(),
            version: "1.0.0".into(),
            display_name: "Alpha".into(),
            description: "First".into(),
            enabled: true,
            root_dir: ws.clone(),
        });
        view.installed.push(InstalledExtensionItem {
            id: "pub.beta".into(),
            publisher: "pub".into(),
            name: "beta".into(),
            version: "1.0.0".into(),
            display_name: "Beta".into(),
            description: "Second".into(),
            enabled: true,
            root_dir: ws.clone(),
        });
        view.set_active_workspace(Some("/ws/demo".into()));
        view.disable_extension_for_workspace("pub.alpha").unwrap();
        assert_eq!(
            view.extension_enablement_state("pub.alpha"),
            ExtensionEnablementState::DisabledWorkspace
        );
        view.enable_extension_for_workspace("pub.alpha").unwrap();

        let bisect = view.start_extension_bisect().unwrap();
        assert!(bisect.is_running());
        let mut scene_bisect = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_bisect);
        assert!(scene_bisect.contains_text("Bisect step 1"));
        view.stop_extension_bisect().unwrap();

        let profiler = Arc::new(ExtHostProfiler::new());
        profiler.record_activation_duration(
            "pub.alpha",
            "*",
            Duration::from_millis(33),
            true,
            None,
        );
        view.set_profiler(profiler.clone());
        view.start_cpu_profile().unwrap();
        profiler.record_cpu_sample(
            Some("pub.alpha"),
            "hotFn",
            "ext://pub.alpha/a.js",
            1,
            1,
            9000,
        );
        let _ = view.stop_cpu_profile().unwrap();
        assert!(view.export_cpu_profile_json().unwrap().contains("hotFn"));
        let mut scene_prof = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_prof);
        assert!(scene_prof.contains_text("RUNNING EXTENSIONS"));
        assert!(scene_prof.contains_text("TOP CPU SAMPLES"));

        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn test_extensions_sidebar_count_badges_and_buttons_are_centered() {
        let mut view = ExtensionsSidebarView::new();
        view.set_recommended_extensions(vec![
            "ms-python.python".to_string(),
            "esbenp.prettier-vscode".to_string(),
        ]);
        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 720.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Recommended count badge ("2") is centered vertically & horizontally inside its 16px pill.
        let rec_badge = scene
            .glyph_runs()
            .into_iter()
            .find(|g| g.text == "2" && (g.bounds.height() - 16.0).abs() < 0.1)
            .expect("expected RECOMMENDED count badge run");
        let badge_w = font.measure_styled_text("2", &font.font_family, rec_badge.font_size, false, false);
        assert_eq!(rec_badge.line_height, Some(rec_badge.bounds.height()));
        assert!((rec_badge.origin.y - rec_badge.bounds.min_y()).abs() < 0.01);
        let expected_bx = rec_badge.bounds.min_x() + (rec_badge.bounds.width() - badge_w) * 0.5;
        assert!(
            (rec_badge.origin.x - expected_bx).abs() < 0.1,
            "badge x={} expected centered x={}",
            rec_badge.origin.x,
            expected_bx
        );

        // Every visible "Install" button (recommended + marketplace) is centered on both axes.
        let install_runs: Vec<_> = scene
            .glyph_runs()
            .into_iter()
            .filter(|g| g.text == "Install")
            .collect();
        assert!(
            install_runs.len() >= 3,
            "expected recommended and marketplace Install buttons, found {}",
            install_runs.len()
        );
        for run in install_runs {
            let tw = font.measure_styled_text("Install", &font.font_family, run.font_size, false, false);
            let expected_x = run.bounds.min_x() + (run.bounds.width() - tw) * 0.5;
            assert!(
                (run.origin.x - expected_x).abs() < 0.1,
                "Install x={} expected centered x={} in {:?}",
                run.origin.x,
                expected_x,
                run.bounds
            );
            assert!((run.origin.y - run.bounds.min_y()).abs() < 0.01);
            assert_eq!(run.line_height, Some(run.bounds.height()));
        }
    }
}
