//! Background threads for Marketplace search, detail metadata/README/CHANGELOG fetches,
//! VSIX downloads/installations, and update checks.
//!
//! Mirrors `git_jobs.rs`: every network or archive call runs off the UI thread and is
//! collected on a subsequent `poll_runtime_events()` tick so the desktop window never blocks
//! and never gets stuck in an infinite "Installing..." state.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

use rustcode_ext_host::manifest::{ExtensionLoader, ExtensionManifest, LoadedExtension};
use rustcode_ext_host::marketplace::{
    ExtensionAutoUpdater, ExtensionInstaller, ExtensionMetadata, ExtensionUpdateAvailable,
    MarketplaceClient, SearchResponse,
};
use rustcode_platform::configuration::ConfigurationService;

use super::WorkbenchWindow;
use crate::extensions_view::{
    ExtensionDetailAction, ExtensionDetailView, ParsedExtensionQuery,
};
use crate::workbench_view::FocusedRegion;
use rustcode_ext_host::window::NotificationSeverity;

pub(super) struct SearchJobOutcome {
    pub seq: u64,
    pub query: String,
    pub result: Result<SearchResponse, String>,
}

pub(super) struct DetailFetchOutcome {
    pub extension_id: String,
    pub metadata: Option<ExtensionMetadata>,
    pub readme_md: Option<String>,
    pub changelog_md: Option<String>,
    pub manifest: Option<ExtensionManifest>,
}

pub(super) struct InstallJobOutcome {
    pub extension_id: String,
    pub result: Result<LoadedExtension, String>,
}

struct PendingJob<T> {
    rx: Receiver<T>,
}

impl<T: Send + 'static> PendingJob<T> {
    fn spawn_with_wake(
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let value = work();
            let _ = tx.send(value);
            if let Some(cb) = wake {
                cb();
            }
        });
        Self { rx }
    }

    fn try_take(&self) -> Option<Option<T>> {
        match self.rx.try_recv() {
            Ok(v) => Some(Some(v)),
            Err(TryRecvError::Disconnected) => Some(None),
            Err(TryRecvError::Empty) => None,
        }
    }
}

fn run_async_on_worker<F, T>(fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = T>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Failed to initialize async runtime: {}", e))?;
    Ok(rt.block_on(fut))
}

/// Read an extension's local documentation file (e.g. `README.md` or `CHANGELOG.md`),
/// checking common case variants safely inside `root_dir`.
pub(super) fn read_local_extension_doc(root_dir: &Path, candidates: &[&str]) -> Option<String> {
    for name in candidates {
        let path = root_dir.join(name);
        if path.is_file() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if !content.trim().is_empty() {
                    return Some(content);
                }
            }
        }
    }
    None
}

pub(super) const README_CANDIDATES: &[&str] =
    &["README.md", "readme.md", "Readme.md", "README.txt", "README"];
pub(super) const CHANGELOG_CANDIDATES: &[&str] = &[
    "CHANGELOG.md",
    "changelog.md",
    "Changelog.md",
    "CHANGELOG.txt",
    "HISTORY.md",
];

#[derive(Default)]
pub(super) struct MarketplaceJobs {
    search_seq: u64,
    active_search: Option<PendingJob<SearchJobOutcome>>,
    detail_fetches: HashMap<String, PendingJob<DetailFetchOutcome>>,
    installs: HashMap<String, PendingJob<InstallJobOutcome>>,
    update_check: Option<PendingJob<Result<Vec<ExtensionUpdateAvailable>, String>>>,
    wake_callback: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl MarketplaceJobs {
    pub fn set_wake_callback(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.wake_callback = Some(cb);
    }

    pub fn has_pending(&self) -> bool {
        self.active_search.is_some()
            || !self.detail_fetches.is_empty()
            || !self.installs.is_empty()
            || self.update_check.is_some()
    }

    pub fn has_active_search(&self) -> bool {
        self.active_search.is_some()
    }

    pub fn cancel_active_search(&mut self) {
        self.search_seq = self.search_seq.wrapping_add(1);
        self.active_search = None;
    }

    pub fn spawn_search(
        &mut self,
        client: Arc<MarketplaceClient>,
        raw_query: String,
        parsed: ParsedExtensionQuery,
    ) -> u64 {
        self.search_seq = self.search_seq.wrapping_add(1);
        let seq = self.search_seq;
        let query_owned = raw_query.clone();
        let wake = self.wake_callback.clone();
        self.active_search = Some(PendingJob::spawn_with_wake(wake, move || {
            let (sort_by, sort_order) = if parsed.keywords.trim().is_empty()
                && parsed.sort_by.is_none()
            {
                (Some("downloadCount".to_string()), Some("desc".to_string()))
            } else {
                (parsed.sort_by.clone(), parsed.sort_order.clone())
            };
            let res = run_async_on_worker(async move {
                client
                    .search_with_options(
                        &parsed.keywords,
                        parsed.category.as_deref(),
                        sort_by.as_deref(),
                        sort_order.as_deref(),
                        Some(25),
                        Some(0),
                    )
                    .await
                    .map_err(|e| e.to_string())
            })
            .and_then(|inner| inner);

            SearchJobOutcome {
                seq,
                query: query_owned,
                result: res,
            }
        }));
        seq
    }

    pub fn poll_search(&mut self) -> Option<SearchJobOutcome> {
        let taken = self.active_search.as_ref()?.try_take()?;
        self.active_search = None;
        let outcome = taken?;
        if outcome.seq == self.search_seq {
            Some(outcome)
        } else {
            None
        }
    }

    pub fn spawn_detail_fetch(
        &mut self,
        client: Option<Arc<MarketplaceClient>>,
        extension_id: String,
        local_root: Option<PathBuf>,
    ) {
        let key = extension_id.trim().to_ascii_lowercase();
        if key.is_empty() || self.detail_fetches.contains_key(&key) {
            return;
        }
        let id_owned = extension_id.clone();
        let wake = self.wake_callback.clone();
        self.detail_fetches.insert(
            key,
            PendingJob::spawn_with_wake(wake, move || {
                let mut readme_md = local_root
                    .as_deref()
                    .and_then(|r| read_local_extension_doc(r, README_CANDIDATES));
                let mut changelog_md = local_root
                    .as_deref()
                    .and_then(|r| read_local_extension_doc(r, CHANGELOG_CANDIDATES));
                let mut manifest = local_root.as_deref().and_then(|r| {
                    let raw = std::fs::read_to_string(r.join("package.json")).ok()?;
                    ExtensionLoader::parse_manifest(&raw).ok()
                });
                let mut metadata = None;

                if let (Some(cli), Some((ns, name))) = (client, id_owned.split_once('.')) {
                    let ns_s = ns.to_string();
                    let nm_s = name.to_string();
                    let need_readme = readme_md.is_none();
                    let need_changelog = changelog_md.is_none();
                    let need_manifest = manifest.is_none();
                    if let Ok((m_opt, r_opt, c_opt, man_opt)) = run_async_on_worker(async move {
                        let meta = cli.get_extension_metadata(&ns_s, &nm_s).await.ok();
                        let (r, c, man) = if let Some(ref m) = meta {
                            let r = if need_readme {
                                cli.get_extension_readme(m).await.ok()
                            } else {
                                None
                            };
                            let c = if need_changelog {
                                cli.get_extension_changelog(m).await.ok()
                            } else {
                                None
                            };
                            let man = if need_manifest {
                                cli.get_extension_manifest(m).await.ok()
                            } else {
                                None
                            };
                            (r, c, man)
                        } else {
                            (None, None, None)
                        };
                        (meta, r, c, man)
                    }) {
                        metadata = m_opt;
                        if readme_md.is_none() {
                            readme_md = r_opt;
                        }
                        if changelog_md.is_none() {
                            changelog_md = c_opt;
                        }
                        if manifest.is_none() {
                            manifest = man_opt;
                        }
                    }
                }

                DetailFetchOutcome {
                    extension_id: id_owned,
                    metadata,
                    readme_md,
                    changelog_md,
                    manifest,
                }
            }),
        );
    }

    pub fn poll_detail_fetches(&mut self) -> Vec<DetailFetchOutcome> {
        let mut completed = Vec::new();
        let mut finished_keys = Vec::new();
        for (key, job) in &self.detail_fetches {
            if let Some(maybe_val) = job.try_take() {
                finished_keys.push(key.clone());
                if let Some(outcome) = maybe_val {
                    completed.push(outcome);
                }
            }
        }
        for key in finished_keys {
            self.detail_fetches.remove(&key);
        }
        completed
    }

    pub fn spawn_install(
        &mut self,
        installer: Arc<ExtensionInstaller>,
        namespace: String,
        name: String,
        version: Option<String>,
        pre_release: bool,
    ) -> bool {
        let ext_id = ExtensionInstaller::extension_id(&namespace, &name);
        let key = ext_id.to_ascii_lowercase();
        if self.installs.contains_key(&key) {
            return false;
        }
        let wake = self.wake_callback.clone();
        self.installs.insert(
            key,
            PendingJob::spawn_with_wake(wake, move || {
                let res = run_async_on_worker(async move {
                    installer
                        .install_from_marketplace_with_options(
                            &namespace,
                            &name,
                            version.as_deref(),
                            pre_release,
                        )
                        .await
                        .map_err(|e| e.to_string())
                })
                .and_then(|inner| inner);
                InstallJobOutcome {
                    extension_id: ext_id,
                    result: res,
                }
            }),
        );
        true
    }

    pub fn poll_installs(&mut self) -> Vec<InstallJobOutcome> {
        let mut completed = Vec::new();
        let mut finished_keys = Vec::new();
        for (key, job) in &self.installs {
            if let Some(maybe_val) = job.try_take() {
                finished_keys.push(key.clone());
                match maybe_val {
                    Some(outcome) => completed.push(outcome),
                    None => completed.push(InstallJobOutcome {
                        extension_id: key.clone(),
                        result: Err("Extension installation worker terminated unexpectedly".to_string()),
                    }),
                }
            }
        }
        for key in finished_keys {
            self.installs.remove(&key);
        }
        completed
    }

    pub fn spawn_update_check(
        &mut self,
        installer: Arc<ExtensionInstaller>,
        config: ConfigurationService,
    ) {
        if self.update_check.is_some() {
            return;
        }
        let wake = self.wake_callback.clone();
        self.update_check = Some(PendingJob::spawn_with_wake(wake, move || {
            run_async_on_worker(async move {
                ExtensionAutoUpdater::check_for_updates(&installer, Some(&config))
                    .await
                    .map_err(|e| e.to_string())
            })
            .and_then(|inner| inner)
        }));
    }

    pub fn poll_update_check(&mut self) -> Option<Result<Vec<ExtensionUpdateAvailable>, String>> {
        let taken = self.update_check.as_ref()?.try_take()?;
        self.update_check = None;
        Some(taken.unwrap_or_else(|| Err("Update check worker terminated unexpectedly".to_string())))
    }
}

impl WorkbenchWindow {
    /// Enable or disable off-thread marketplace network jobs (set `true` on desktop).
    pub fn set_background_marketplace(&mut self, enabled: bool) {
        self.background_marketplace = enabled;
        self.view.extensions_view.async_mode = enabled;
    }

    /// Whether any background marketplace search/install/detail job or debounce timer is pending.
    pub fn has_pending_marketplace_work(&self) -> bool {
        self.marketplace_jobs.has_pending()
            || self.view.extensions_view.next_debounce_deadline().is_some()
    }

    /// Next debounce wake deadline for background marketplace search, if scheduled.
    pub fn next_marketplace_wake_deadline(&self) -> Option<std::time::Instant> {
        self.view.extensions_view.next_debounce_deadline()
    }

    /// Drain newly installed extensions so the app runtime can load and activate them in Node ext-host.
    pub fn take_pending_installed_extensions(&mut self) -> Vec<LoadedExtension> {
        std::mem::take(&mut self.pending_installed_extensions)
    }

    /// Start a live marketplace search for `query` (asynchronously when `background_marketplace` is enabled).
    pub fn request_marketplace_search(&mut self, query: &str) {
        let parsed = ParsedExtensionQuery::parse(query);
        if !parsed.should_query_remote_marketplace() {
            self.marketplace_jobs.cancel_active_search();
            self.view.extensions_view.is_loading = false;
            self.view.extensions_view.is_offline_fallback = false;
            self.view.extensions_view.status_message = None;
            return;
        }
        let Some(client) = self.view.extensions_view.effective_client() else {
            self.view
                .extensions_view
                .apply_offline_search_fallback(query, "no marketplace client configured");
            return;
        };
        if !self.background_marketplace {
            let _ = self.view.extensions_view.execute_search_sync();
            return;
        }
        self.view.extensions_view.is_loading = true;
        self.view.extensions_view.status_message = Some("Searching marketplace...".to_string());
        self.marketplace_jobs
            .spawn_search(client, query.to_string(), parsed);
    }

    /// Start installing (or updating) an extension from the marketplace.
    pub fn request_extension_install(
        &mut self,
        namespace: &str,
        name: &str,
        version: Option<&str>,
        pre_release: bool,
    ) {
        let ext_id = ExtensionInstaller::extension_id(namespace, name);
        let Some(installer) = self.view.extensions_view.installer.clone() else {
            self.view.extensions_view.mark_installing(&ext_id, false);
            let msg = format!(
                "Cannot install {}: extension installer is not configured",
                ext_id
            );
            self.view.extensions_view.status_message = Some(msg.clone());
            self.sync_open_extension_detail_state(&ext_id);
            self.view.notifications.push_builtin_toast(
                &format!("builtin:extInstallErr:{}", ext_id.to_ascii_lowercase()),
                NotificationSeverity::Error,
                &msg,
                None,
                &[],
            );
            return;
        };

        if !self.background_marketplace {
            self.view.extensions_view.mark_installing(&ext_id, true);
            self.sync_open_extension_detail_state(&ext_id);
            let res = self
                .view
                .extensions_view
                .execute_install_sync(namespace, name, version);
            self.view.extensions_view.mark_installing(&ext_id, false);
            match res {
                Ok(item) => {
                    self.register_extension_contributions_by_id(&item.id);
                    if let Some(loaded) = installer
                        .list_installed()
                        .into_iter()
                        .find(|e| e.id().eq_ignore_ascii_case(&item.id))
                    {
                        self.pending_installed_extensions.push(loaded);
                    }
                    self.sync_open_extension_detail_state(&item.id);
                }
                Err(err) => {
                    let msg = format!("Failed to install {}: {}", ext_id, err);
                    self.view.extensions_view.status_message = Some(msg.clone());
                    self.set_detail_status_message(&ext_id, Some(msg.clone()));
                    self.sync_open_extension_detail_state(&ext_id);
                    self.view.notifications.push_builtin_toast(
                        &format!("builtin:extInstallErr:{}", ext_id.to_ascii_lowercase()),
                        NotificationSeverity::Error,
                        &msg,
                        None,
                        &[],
                    );
                }
            }
            return;
        }

        self.view.extensions_view.mark_installing(&ext_id, true);
        self.view.extensions_view.status_message = Some(format!("Installing {}...", ext_id));
        self.set_detail_status_message(&ext_id, None);
        self.sync_open_extension_detail_state(&ext_id);
        self.marketplace_jobs.spawn_install(
            installer,
            namespace.to_string(),
            name.to_string(),
            version.map(str::to_string),
            pre_release,
        );
    }

    /// Start checking for extension updates asynchronously (or synchronously in headless tests).
    pub fn request_extension_update_check(&mut self) {
        let Some(installer) = self.view.extensions_view.installer.clone() else {
            return;
        };
        if !self.background_marketplace {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                if let Ok(updates) =
                    rt.block_on(ExtensionAutoUpdater::check_for_updates(&installer, Some(&self.config)))
                {
                    let count = updates.len();
                    self.view.extensions_view.set_available_updates(updates);
                    self.view.extensions_view.status_message = Some(if count == 0 {
                        "All extensions are up to date".to_string()
                    } else {
                        format!("{} extension update(s) available", count)
                    });
                }
            }
            return;
        }
        self.view.extensions_view.status_message = Some("Checking for extension updates...".to_string());
        self.marketplace_jobs
            .spawn_update_check(installer, self.config.clone());
    }

    pub(super) fn open_extension_detail_tab_native(
        &mut self,
        extension_id: &str,
        readme_md: Option<&str>,
        changelog_md: Option<&str>,
    ) {
        let id = extension_id.trim();
        if id.is_empty() {
            return;
        }
        let installer_opt = self.view.extensions_view.installer.clone();
        let installed_ext = installer_opt.as_ref().and_then(|inst| {
            inst.list_installed()
                .into_iter()
                .find(|e| e.id().eq_ignore_ascii_case(id))
        });
        let cached_meta = self.view.extensions_view.cached_metadata(id).cloned();

        let enabled = installer_opt
            .as_ref()
            .map(|inst| inst.is_enabled(id))
            .unwrap_or(true);
        let pre_release = installed_ext
            .as_ref()
            .and_then(|e| {
                installer_opt
                    .as_ref()
                    .and_then(|i| i.read_installed_meta(&e.root_dir))
            })
            .map(|m| m.pre_release)
            .unwrap_or_else(|| {
                self.view
                    .extensions_view
                    .pre_release_ids
                    .contains(&id.to_ascii_lowercase())
            });
        let available_update = self
            .view
            .extensions_view
            .available_updates
            .get(&id.to_ascii_lowercase())
            .cloned();

        let (display_name, publisher, version, description) = if let Some(ext) = &installed_ext {
            let dn = ext
                .manifest
                .display_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&ext.manifest.name)
                .to_string();
            (
                dn,
                ext.manifest.publisher.clone(),
                ext.manifest.version.clone(),
                ext.manifest.description.clone().unwrap_or_default(),
            )
        } else if let Some(meta) = &cached_meta {
            let dn = meta
                .display_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&meta.name)
                .to_string();
            (
                dn,
                meta.publisher_display_name().to_string(),
                meta.version.clone(),
                meta.description.clone().unwrap_or_default(),
            )
        } else {
            let (p, n) = id.split_once('.').unwrap_or(("", id));
            (n.to_string(), p.to_string(), "0.0.0".to_string(), String::new())
        };

        let mut detail_view =
            ExtensionDetailView::new(id, &display_name, &publisher, &version, &description);
        detail_view.installed = installed_ext.is_some();
        detail_view.enabled = enabled;
        detail_view.pre_release = pre_release;
        detail_view.installing = self.view.extensions_view.is_installing(id);
        detail_view.available_update = available_update;
        detail_view.color_theme = Some(self.theme.resolved_theme_for_config(&self.config));

        if let Some(meta) = &cached_meta {
            detail_view.apply_metadata(meta);
        }
        if let Some(ext) = &installed_ext {
            detail_view.base_dir = Some(ext.root_dir.clone());
            detail_view.apply_manifest(ext.manifest.clone());
            if readme_md.is_none() {
                detail_view.readme_md = read_local_extension_doc(&ext.root_dir, README_CANDIDATES);
            }
            if changelog_md.is_none() {
                detail_view.changelog_md =
                    read_local_extension_doc(&ext.root_dir, CHANGELOG_CANDIDATES);
            }
        }
        if let Some(rm) = readme_md {
            detail_view.readme_md = Some(rm.to_string());
        }
        if let Some(cl) = changelog_md {
            detail_view.changelog_md = Some(cl.to_string());
        }

        let need_remote_fetch = self.background_marketplace
            && self.view.extensions_view.effective_client().is_some()
            && (detail_view.readme_md.is_none()
                || detail_view.changelog_md.is_none()
                || detail_view.manifest.is_none()
                || detail_view.last_updated.is_none());
        if need_remote_fetch {
            detail_view.is_loading_details = true;
        }

        let tab_uri = format!("extension-detail:{}", id.to_ascii_lowercase());
        let tab_title = format!("Extension: {}", display_name);
        self.view
            .editor_area
            .open_extension_detail(&tab_uri, &tab_title, detail_view);
        self.view.focused_region = FocusedRegion::Editor;

        if need_remote_fetch {
            let client = self.view.extensions_view.effective_client();
            let local_root = installed_ext.map(|e| e.root_dir);
            self.marketplace_jobs
                .spawn_detail_fetch(client, id.to_string(), local_root);
        }
    }

    pub(super) fn sync_open_extension_detail_state(&mut self, extension_id: &str) {
        let key = format!("extension-detail:{}", extension_id.trim().to_ascii_lowercase());
        let Some(detail) = self.view.editor_area.extension_detail_views.get_mut(&key) else {
            return;
        };
        let installer_opt = self.view.extensions_view.installer.clone();
        let installed_ext = installer_opt.as_ref().and_then(|inst| {
            inst.list_installed()
                .into_iter()
                .find(|e| e.id().eq_ignore_ascii_case(extension_id))
        });
        let enabled = installer_opt
            .as_ref()
            .map(|inst| inst.is_enabled(extension_id))
            .unwrap_or(true);
        detail.installed = installed_ext.is_some();
        detail.enabled = enabled;
        detail.installing = self.view.extensions_view.is_installing(extension_id);
        detail.available_update = self
            .view
            .extensions_view
            .available_updates
            .get(&extension_id.trim().to_ascii_lowercase())
            .cloned();
        if let Some(ext) = installed_ext {
            detail.base_dir = Some(ext.root_dir.clone());
            detail.version = ext.manifest.version.clone();
            if detail.readme_md.is_none() {
                detail.readme_md = read_local_extension_doc(&ext.root_dir, README_CANDIDATES);
            }
            if detail.changelog_md.is_none() {
                detail.changelog_md =
                    read_local_extension_doc(&ext.root_dir, CHANGELOG_CANDIDATES);
            }
            detail.apply_manifest(ext.manifest);
        }
    }

    fn set_detail_status_message(&mut self, extension_id: &str, msg: Option<String>) {
        let key = format!("extension-detail:{}", extension_id.trim().to_ascii_lowercase());
        if let Some(detail) = self.view.editor_area.extension_detail_views.get_mut(&key) {
            detail.status_message = msg;
        }
    }

    pub(super) fn handle_extension_detail_action(&mut self, action: &ExtensionDetailAction) {
        match action {
            ExtensionDetailAction::Install { extension_id } => {
                if let Some((ns, name)) = extension_id.split_once('.') {
                    self.request_extension_install(ns, name, None, false);
                }
            }
            ExtensionDetailAction::Uninstall { extension_id } => {
                if self
                    .view
                    .extensions_view
                    .uninstall_extension(extension_id)
                    .is_ok()
                {
                    self.extension_disposables
                        .remove(&extension_id.to_ascii_lowercase());
                    self.set_detail_status_message(
                        extension_id,
                        Some(format!("Uninstalled {}", extension_id)),
                    );
                    self.sync_open_extension_detail_state(extension_id);
                }
            }
            ExtensionDetailAction::Enable { extension_id } => {
                if self
                    .view
                    .extensions_view
                    .set_extension_enabled(extension_id, true)
                    .is_ok()
                {
                    self.register_extension_contributions_by_id(extension_id);
                    self.set_detail_status_message(extension_id, None);
                    self.sync_open_extension_detail_state(extension_id);
                }
            }
            ExtensionDetailAction::Disable { extension_id } => {
                if self
                    .view
                    .extensions_view
                    .set_extension_enabled(extension_id, false)
                    .is_ok()
                {
                    self.extension_disposables
                        .remove(&extension_id.to_ascii_lowercase());
                    self.set_detail_status_message(extension_id, None);
                    self.sync_open_extension_detail_state(extension_id);
                }
            }
            ExtensionDetailAction::Update { extension_id } => {
                if let Some((ns, name)) = extension_id.split_once('.') {
                    let ver = self
                        .view
                        .extensions_view
                        .available_updates
                        .get(&extension_id.to_ascii_lowercase())
                        .cloned();
                    self.request_extension_install(ns, name, ver.as_deref(), false);
                }
            }
            ExtensionDetailAction::SwitchPreRelease {
                extension_id,
                pre_release,
            } => {
                self.view
                    .extensions_view
                    .mark_pre_release(extension_id, *pre_release);
                if let Some((ns, name)) = extension_id.split_once('.') {
                    self.request_extension_install(ns, name, None, *pre_release);
                }
            }
            ExtensionDetailAction::OpenExternalUrl(url) => {
                if let Some(bridge) = &self.language_bridge {
                    bridge.env_manager.open_external(url);
                }
            }
        }
    }

    /// Poll debounced search timers, initial live marketplace load, and completed background jobs.
    /// Returns `true` when any visible state changed (or a new job started) so the desktop loop repaints.
    pub fn poll_marketplace_jobs(&mut self) -> bool {
        let mut changed = false;

        // 1. Trigger initial live popular marketplace fetch when Extensions sidebar is first viewed
        let ext_sidebar_visible = self.view.layout.sidebar_visible
            && matches!(
                self.view.layout.active_sidebar_view.as_str(),
                "extensions" | "workbench.view.extensions"
            );
        if self.background_marketplace
            && ext_sidebar_visible
            && !self.view.extensions_view.has_loaded_live_marketplace
            && !self.view.extensions_view.is_loading
            && self.view.extensions_view.search_query.trim().is_empty()
            && self.view.extensions_view.effective_client().is_some()
        {
            self.view.extensions_view.has_loaded_live_marketplace = true;
            self.request_marketplace_search("");
            changed = true;
        }

        // 2. Fire debounced auto-search when interval has elapsed
        if let Some(due_query) = self.view.extensions_view.take_due_debounced_search() {
            if self.background_marketplace {
                self.request_marketplace_search(&due_query);
                changed = true;
            }
        }

        // 3. Collect completed search results
        let had_active_search = self.marketplace_jobs.has_active_search();
        if let Some(outcome) = self.marketplace_jobs.poll_search() {
            if self.view.extensions_view.search_query == outcome.query {
                match outcome.result {
                    Ok(resp) => {
                        self.view
                            .extensions_view
                            .apply_live_search_response(&outcome.query, resp);
                    }
                    Err(err) => {
                        self.view
                            .extensions_view
                            .apply_offline_search_fallback(&outcome.query, &err);
                    }
                }
                changed = true;
            } else if !self.marketplace_jobs.has_active_search()
                && self.view.extensions_view.next_debounce_deadline().is_none()
            {
                if self.view.extensions_view.is_loading {
                    self.view.extensions_view.is_loading = false;
                    changed = true;
                }
                if matches!(
                    self.view.extensions_view.status_message.as_deref(),
                    Some("Searching marketplace..." | "Refreshing extensions...")
                ) {
                    self.view.extensions_view.status_message = None;
                    changed = true;
                }
            }
        } else if had_active_search
            && !self.marketplace_jobs.has_active_search()
            && self.view.extensions_view.next_debounce_deadline().is_none()
        {
            if self.view.extensions_view.is_loading {
                self.view.extensions_view.is_loading = false;
                changed = true;
            }
            if matches!(
                self.view.extensions_view.status_message.as_deref(),
                Some("Searching marketplace..." | "Refreshing extensions...")
            ) {
                self.view.extensions_view.status_message = None;
                changed = true;
            }
        }

        // 4. Collect completed detail metadata/README/CHANGELOG/manifest fetches
        for detail_res in self.marketplace_jobs.poll_detail_fetches() {
            changed = true;
            let id_lower = detail_res.extension_id.to_ascii_lowercase();
            if let Some(ref meta) = detail_res.metadata {
                self.view.extensions_view.cache_metadata(meta.clone());
            }
            let tab_uri = format!("extension-detail:{}", id_lower);
            if let Some(detail) = self.view.editor_area.extension_detail_views.get_mut(&tab_uri) {
                detail.is_loading_details = false;
                if let Some(meta) = detail_res.metadata {
                    detail.apply_metadata(&meta);
                }
                if let Some(rm) = detail_res.readme_md {
                    detail.readme_md = Some(rm);
                }
                if let Some(cl) = detail_res.changelog_md {
                    detail.changelog_md = Some(cl);
                }
                if let Some(man) = detail_res.manifest {
                    detail.apply_manifest(man);
                }
            }
        }

        // 5. Collect completed VSIX downloads / installs / updates
        for inst_res in self.marketplace_jobs.poll_installs() {
            changed = true;
            self.view
                .extensions_view
                .mark_installing(&inst_res.extension_id, false);
            match inst_res.result {
                Ok(loaded) => {
                    let ext_id = loaded.id();
                    let display_name = loaded
                        .manifest
                        .display_name
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| loaded.manifest.name.clone());
                    let version = loaded.manifest.version.clone();
                    self.view
                        .extensions_view
                        .available_updates
                        .remove(&ext_id.to_ascii_lowercase());
                    self.view.extensions_view.refresh_installed();
                    self.view.extensions_view.selected_id = Some(ext_id.clone());
                    self.view.extensions_view.status_message =
                        Some(format!("Installed {} v{}", display_name, version));
                    self.register_extension_contributions_by_id(&ext_id);
                    self.pending_installed_extensions.push(loaded);
                    self.set_detail_status_message(
                        &ext_id,
                        Some(format!("Installed v{}", version)),
                    );
                    self.sync_open_extension_detail_state(&ext_id);
                    self.view.notifications.push_builtin_info(
                        &format!("builtin:extInstalled:{}", ext_id.to_ascii_lowercase()),
                        &format!("Installed extension '{}' (v{}).", display_name, version),
                        &[],
                    );
                }
                Err(err) => {
                    let msg = format!("Failed to install {}: {}", inst_res.extension_id, err);
                    self.view.extensions_view.status_message = Some(msg.clone());
                    self.set_detail_status_message(&inst_res.extension_id, Some(msg.clone()));
                    self.sync_open_extension_detail_state(&inst_res.extension_id);
                    self.view.notifications.push_builtin_toast(
                        &format!(
                            "builtin:extInstallErr:{}",
                            inst_res.extension_id.to_ascii_lowercase()
                        ),
                        NotificationSeverity::Error,
                        &msg,
                        None,
                        &[],
                    );
                }
            }
        }

        // 6. Collect completed update checks
        if let Some(upd_res) = self.marketplace_jobs.poll_update_check() {
            changed = true;
            match upd_res {
                Ok(updates) => {
                    let count = updates.len();
                    self.view.extensions_view.set_available_updates(updates);
                    self.view.extensions_view.status_message = Some(if count == 0 {
                        "All extensions are up to date".to_string()
                    } else {
                        format!("{} extension update(s) available", count)
                    });
                }
                Err(err) => {
                    self.view.extensions_view.status_message =
                        Some(format!("Update check failed: {}", err));
                }
            }
        }

        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions_view::ExtensionsClickTarget;
    use rustcode_ext_host::marketplace::MockHttpTransport;
    use rustcode_platform::os_ux::{ClipboardBackend, InMemoryClipboardBackend};
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{
        InputEvent, KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent, Point, Rect,
    };
    use serde_json::json;
    use std::time::{Duration, Instant};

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

    fn create_test_vsix_multi(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name_str, data) in files {
            let name = name_str.as_bytes();
            let crc = crc32(data);
            let len = data.len() as u32;
            let name_len = name.len() as u16;
            let local_offset = out.len() as u32;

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

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&name_len.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&local_offset.to_le_bytes());
            central.extend_from_slice(name);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);
        let count = files.len() as u16;
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn poll_until(window: &mut WorkbenchWindow, pred: impl Fn(&WorkbenchWindow) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            window.poll_runtime_events();
            if pred(window) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("Timed out waiting for async marketplace job to complete");
    }

    #[test]
    fn test_async_marketplace_search_detail_and_install_lifecycle() {
        let temp_dir = unique_temp_dir("rustcode_async_mkt_e2e");
        let transport = Arc::new(MockHttpTransport::new());

        let manifest_json = br#"{
            "name": "async-ext",
            "publisher": "asyncpub",
            "version": "3.1.0",
            "displayName": "Async Ext",
            "description": "Async marketplace E2E extension",
            "contributes": {
                "commands": [{ "command": "asyncExt.run", "title": "Run Async Ext" }]
            }
        }"#;
        let vsix = create_test_vsix_multi(&[
            ("extension/package.json", manifest_json),
            ("extension/README.md", b"# Async Ext\nInstalled README content.\n"),
        ]);
        let sha_hex = rustcode_ext_host::marketplace::downloader::sha256_hex(&vsix);

        let dl_url = "https://open-vsx.org/api/asyncpub/async-ext/3.1.0/file/async-ext.vsix";
        let sha_url = "https://open-vsx.org/api/asyncpub/async-ext/3.1.0/file/async-ext.sha256";
        let readme_url = "https://open-vsx.org/api/asyncpub/async-ext/3.1.0/file/README.md";
        let changelog_url = "https://open-vsx.org/api/asyncpub/async-ext/3.1.0/file/CHANGELOG.md";
        let manifest_url = "https://open-vsx.org/api/asyncpub/async-ext/3.1.0/file/package.json";

        transport.set_response(
            "https://open-vsx.org/api/-/search?query=async&size=25&offset=0",
            serde_json::to_vec(&json!({
                "totalSize": 1,
                "extensions": [{
                    "namespace": "asyncpub",
                    "namespaceDisplayName": "Async Publisher",
                    "name": "async-ext",
                    "version": "3.1.0",
                    "displayName": "Async Ext",
                    "description": "Async marketplace E2E extension",
                    "verified": true,
                    "downloadCount": 55000,
                    "averageRating": 4.9,
                    "reviewCount": 42,
                    "files": {
                        "download": dl_url,
                        "sha256": sha_url,
                        "readme": readme_url,
                        "changelog": changelog_url,
                        "manifest": manifest_url
                    }
                }]
            }))
            .unwrap(),
        );
        transport.set_response(
            "https://open-vsx.org/api/asyncpub/async-ext",
            serde_json::to_vec(&json!({
                "namespace": "asyncpub",
                "namespaceDisplayName": "Async Publisher",
                "name": "async-ext",
                "version": "3.1.0",
                "displayName": "Async Ext",
                "description": "Async marketplace E2E extension",
                "verified": true,
                "downloadCount": 55000,
                "averageRating": 4.9,
                "reviewCount": 42,
                "categories": ["Other"],
                "files": {
                    "download": dl_url,
                    "sha256": sha_url,
                    "readme": readme_url,
                    "changelog": changelog_url,
                    "manifest": manifest_url
                }
            }))
            .unwrap(),
        );
        transport.set_response(
            "https://open-vsx.org/api/asyncpub/async-ext/3.1.0",
            serde_json::to_vec(&json!({
                "namespace": "asyncpub",
                "name": "async-ext",
                "version": "3.1.0",
                "files": { "download": dl_url, "sha256": sha_url }
            }))
            .unwrap(),
        );
        transport.set_response(dl_url, vsix);
        transport.set_response(sha_url, sha_hex.into_bytes());
        transport.set_response(readme_url, b"# Async Ext\nRemote README from Open VSX.\n".to_vec());
        transport.set_response(changelog_url, b"## 3.1.0\n- Initial async release\n".to_vec());
        transport.set_response(manifest_url, manifest_json.to_vec());

        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = Arc::new(ExtensionInstaller::new(client, &temp_dir));
        let clipboard = Arc::new(InMemoryClipboardBackend::new());
        let _ = clipboard.write_text("async");

        let mut window = WorkbenchWindow::default().with_clipboard_backend(clipboard);
        window.view.extensions_view.set_installer(installer);
        window.view.extensions_view.has_loaded_live_marketplace = true;
        window.view.extensions_view.debounce_duration = Duration::from_millis(0);
        window.set_background_marketplace(true);

        // Open Extensions sidebar
        window.handle_builtin_command_effects("workbench.view.extensions");
        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 760.0);
        let mut surface = MockRenderSurface::new(1200.0, 760.0);
        window.render(&mut surface);

        // Click search input & paste "async" with Ctrl+V
        let search_rect = window
            .view
            .extensions_view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::SearchInput => Some(*r),
                _ => None,
            })
            .unwrap();
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(search_rect.min_x() + 8.0, search_rect.min_y() + 8.0),
                MouseButton::Left,
            )),
            bounds,
        );
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('v'),
                Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );
        assert_eq!(window.view.extensions_view.search_query, "async");

        // Poll debounced async search until result arrives
        poll_until(&mut window, |w| {
            !w.view.extensions_view.is_loading
                && w.view
                    .extensions_view
                    .marketplace_results
                    .iter()
                    .any(|e| e.id == "asyncpub.async-ext")
        });

        // Click the marketplace extension row -> opens "Extension: Async Ext" detail tab
        window.render(&mut surface);
        let row_rect = window
            .view
            .extensions_view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::SelectRow(id) if id == "asyncpub.async-ext" => Some(*r),
                _ => None,
            })
            .unwrap();
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(row_rect.min_x() + 12.0, row_rect.min_y() + 10.0),
                MouseButton::Left,
            )),
            bounds,
        );
        let tab_uri = "extension-detail:asyncpub.async-ext";
        assert!(
            window
                .view
                .editor_area
                .extension_detail_views
                .contains_key(tab_uri),
            "clicking extension row must open native ExtensionDetailView tab"
        );
        let tab_title = window
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.title.clone());
        assert_eq!(tab_title.as_deref(), Some("Extension: Async Ext"));

        // Poll until remote README, CHANGELOG, and manifest hydrate into the open detail tab
        poll_until(&mut window, |w| {
            w.view
                .editor_area
                .extension_detail_views
                .get(tab_uri)
                .is_some_and(|d| {
                    !d.is_loading_details
                        && d.readme_md
                            .as_deref()
                            .is_some_and(|r| r.contains("Remote README from Open VSX"))
                        && d.changelog_md
                            .as_deref()
                            .is_some_and(|c| c.contains("Initial async release"))
                        && d.manifest.is_some()
                })
        });

        // Click Install button in sidebar -> starts async install without blocking UI
        window.render(&mut surface);
        let install_rect = window
            .view
            .extensions_view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::InstallBtn { name, .. } if name == "async-ext" => Some(*r),
                _ => None,
            })
            .unwrap();
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(install_rect.min_x() + 6.0, install_rect.min_y() + 6.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert!(window.view.extensions_view.is_installing("asyncpub.async-ext"));

        // Poll until install finishes cleanly
        poll_until(&mut window, |w| {
            !w.view.extensions_view.is_installing("asyncpub.async-ext")
        });
        assert_eq!(window.view.extensions_view.installed.len(), 1);
        assert_eq!(window.view.extensions_view.installed[0].id, "asyncpub.async-ext");
        assert!(window.commands.has_command("asyncExt.run"));
        assert_eq!(window.take_pending_installed_extensions().len(), 1);
        let detail = window
            .view
            .editor_area
            .extension_detail_views
            .get(tab_uri)
            .unwrap();
        assert!(detail.installed);
        assert!(!detail.installing);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_async_install_error_clears_installing_state_and_offline_search_fallback() {
        let temp_dir = unique_temp_dir("rustcode_async_mkt_err");
        let transport = Arc::new(MockHttpTransport::new());
        transport.set_error(
            "https://open-vsx.org/api/-/search?query=offlinequery&size=25&offset=0",
            "Unable to connect (offline)",
        );
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = Arc::new(ExtensionInstaller::new(client, &temp_dir));

        let mut window = WorkbenchWindow::default();
        window.view.extensions_view.set_installer(installer);
        window.view.extensions_view.has_loaded_live_marketplace = true;
        window.set_background_marketplace(true);

        // 1. Offline search falls back gracefully with clear message
        window.view.extensions_view.apply_search_query("offlinequery");
        window.request_marketplace_search("offlinequery");
        poll_until(&mut window, |w| !w.view.extensions_view.is_loading);
        assert!(window.view.extensions_view.is_offline_fallback);
        assert!(window
            .view
            .extensions_view
            .status_message
            .as_deref()
            .is_some_and(|s| s.contains("Offline")));

        // 2. Failing install NEVER hangs in "Installing..." and emits error notification
        window.open_extension_detail_tab("missingpub.missing-ext", None, None);
        window.request_extension_install("missingpub", "missing-ext", None, false);
        assert!(window
            .view
            .extensions_view
            .is_installing("missingpub.missing-ext"));
        poll_until(&mut window, |w| {
            !w.view
                .extensions_view
                .is_installing("missingpub.missing-ext")
        });
        assert!(window
            .view
            .extensions_view
            .status_message
            .as_deref()
            .is_some_and(|s| s.contains("Failed to install")));
        let detail = window
            .view
            .editor_area
            .extension_detail_views
            .get("extension-detail:missingpub.missing-ext")
            .unwrap();
        assert!(!detail.installing);
        assert!(!detail.installed);
        assert!(window
            .view
            .notifications
            .notifications()
            .iter()
            .any(|n| n.message.contains("Failed to install missingpub.missing-ext")));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_verifier_regressions_stale_search_keyboard_focus_install_vsix_and_wiring() {
        use rustcode_platform::os_ux::MockFileDialogBackend;
        use rustcode_platform::render::EventResult;

        let temp_dir = unique_temp_dir("rustcode_ext_verifier_reg");
        let transport = Arc::new(MockHttpTransport::new());
        transport.set_response(
            "https://open-vsx.org/api/-/search?query=stale&size=25&offset=0",
            br#"{"totalSize":0,"extensions":[]}"#.to_vec(),
        );
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = Arc::new(ExtensionInstaller::new(client, &temp_dir));

        let mut window = WorkbenchWindow::default();
        window.view.extensions_view.set_installer(installer);
        window.view.extensions_view.has_loaded_live_marketplace = true;
        window.set_background_marketplace(true);

        // 1. Stale in-flight search finishes after user switches query -> must NOT leave is_loading stuck
        window.view.extensions_view.search_query = "stale".to_string();
        window.request_marketplace_search("stale");
        assert!(window.view.extensions_view.is_loading);
        // Simulate query changing without a newer remote search/debounce pending
        window.view.extensions_view.search_query = "other".to_string();
        poll_until(&mut window, |w| !w.marketplace_jobs.has_active_search());
        assert!(!window.view.extensions_view.is_loading);
        assert_ne!(
            window.view.extensions_view.status_message.as_deref(),
            Some("Searching marketplace...")
        );

        // 2. Ctrl+Shift+X focuses search box; typing updates search_query;
        //    Ctrl+Shift+ArrowLeft selects word; F1 opens Command Palette (not swallowed).
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        window.handle_builtin_command_effects("workbench.view.extensions");
        assert!(window.view.is_extensions_search_focused());
        assert!(window.view.is_editable_focused());

        for ch in "hello world".chars() {
            let key = if ch == ' ' {
                KeyCode::Space
            } else {
                KeyCode::Char(ch)
            };
            let res = window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(key, Modifiers::default())),
                bounds,
            );
            assert_eq!(res, EventResult::Consumed);
        }
        assert_eq!(window.view.extensions_view.search_query, "hello world");

        // Ctrl+Shift+ArrowLeft word-selects "world" inside search input
        let ctrl_shift_left = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::ArrowLeft,
            Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
                meta: false,
            },
        ));
        assert_eq!(window.dispatch_event(&ctrl_shift_left, bounds), EventResult::Consumed);
        assert_eq!(
            window
                .view
                .extensions_view
                .search_input
                .selected_text(&window.view.extensions_view.search_query),
            Some("world")
        );

        // Register F1 -> workbench.action.showCommands and verify F1 is NOT swallowed
        window
            .keybindings
            .load_keybindings_json(r#"[{"key": "f1", "command": "workbench.action.showCommands"}]"#)
            .unwrap();
        let f1 = InputEvent::KeyDown(KeyEvent::new(KeyCode::F1, Modifiers::default()));
        assert_eq!(window.dispatch_event(&f1, bounds), EventResult::Consumed);
        assert!(
            window.view.is_command_palette_open,
            "F1 should open Command Palette even while Extensions search is focused"
        );
        window.view.close_command_palette();

        // 3. Switching sidebar view away from Extensions must NOT leak is_editable_focused()
        window.view.layout.set_sidebar_view("explorer");
        assert!(!window.view.is_extensions_search_focused());
        assert!(
            !window.view.is_editable_focused(),
            "stale extensions_view.search_focused must not leak is_editable_focused on Explorer"
        );

        // 4. Malformed UpdateExtension id clears installing_ids instead of staying stuck
        window.view.extensions_view.mark_installing("malformed-id", true);
        window.handle_extensions_action(&crate::extensions_view::ExtensionsViewAction::UpdateExtension(
            "malformed-id".to_string(),
        ));
        assert!(!window.view.extensions_view.is_installing("malformed-id"));

        // 5. workbench.extensions.action.installVSIX queues pending_installed_extensions
        //    and refreshes any open ExtensionDetailView
        std::fs::create_dir_all(&temp_dir).unwrap();
        let vsix_path = temp_dir.join("local-demo.vsix");
        let vsix_bytes = create_test_vsix_multi(&[(
            "extension/package.json",
            br##"{"name":"local-demo","publisher":"localpub","version":"1.2.3","displayName":"Local Demo","description":"From VSIX"}"##,
        )]);
        std::fs::write(&vsix_path, &vsix_bytes).unwrap();
        window.open_extension_detail_tab("localpub.local-demo", None, None);
        assert!(
            !window
                .view
                .editor_area
                .extension_detail_views
                .get("extension-detail:localpub.local-demo")
                .unwrap()
                .installed
        );

        let file_dialog = Arc::new(MockFileDialogBackend::new());
        file_dialog.push_open_file(Some(vsix_path));
        window.set_file_dialog_backend(file_dialog);
        window.handle_builtin_command_effects("workbench.extensions.action.installVSIX");

        let pending = window.take_pending_installed_extensions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id(), "localpub.local-demo");
        let detail = window
            .view
            .editor_area
            .extension_detail_views
            .get("extension-detail:localpub.local-demo")
            .unwrap();
        assert!(detail.installed);
        assert!(detail.color_theme.is_some());
        assert!(detail.base_dir.is_some());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
