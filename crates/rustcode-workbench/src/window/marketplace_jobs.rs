//! Background threads for Marketplace search, detail metadata/README/CHANGELOG fetches,
//! VSIX downloads/installations, and update checks.
//!
//! Mirrors `git_jobs.rs`: every network or archive call runs off the UI thread and is
//! collected on a subsequent `poll_runtime_events()` tick so the desktop window never blocks
//! and never gets stuck in an infinite "Installing..." state.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

use rustcode_ext_host::manifest::{ExtensionLoader, ExtensionManifest, LoadedExtension};
use rustcode_ext_host::marketplace::{
    ExtensionAutoUpdater, ExtensionIconCache, ExtensionInstaller, ExtensionMetadata,
    ExtensionUpdateAvailable, ExtensionUpdateScheduler, MarketplaceClient, SearchResponse,
    UpdateNotification, UpdateRunReport,
};
use rustcode_ext_host::marketplace::updater::UpdateSchedulerConfig;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::os_ux::FileDialogOptions;

use super::WorkbenchWindow;
use crate::extensions_view::{
    ExtensionDetailAction, ExtensionDetailExtendedAction, ExtensionDetailExtendedMessage,
    ExtensionDetailView, ExtensionsExtendedAction, ParsedExtensionQuery,
};
use crate::workbench_view::FocusedRegion;
use rustcode_ext_host::window::NotificationSeverity;

pub(super) struct SearchJobOutcome {
    pub seq: u64,
    pub query: String,
    pub append: bool,
    pub result: Result<SearchResponse, String>,
}

pub(super) struct DetailFetchOutcome {
    pub extension_id: String,
    pub metadata: Option<ExtensionMetadata>,
    pub readme_md: Option<String>,
    pub changelog_md: Option<String>,
    pub manifest: Option<ExtensionManifest>,
    pub icon: Option<(Vec<u8>, String)>,
}

pub(super) struct InstallJobOutcome {
    pub extension_id: String,
    pub result: Result<LoadedExtension, String>,
}

pub(super) struct PackInstallJobOutcome {
    pub root_id: String,
    pub result: Result<Vec<LoadedExtension>, String>,
}

pub(super) struct IconFetchOutcome {
    pub extension_id: String,
    pub metadata: Option<ExtensionMetadata>,
    pub result: Result<(Vec<u8>, String), String>,
}

/// A README or changelog image download. `image` is `None` when it failed or can't be drawn.
pub(super) struct ReadmeImageOutcome {
    pub url: String,
    pub image: Option<rustcode_platform::render::RemoteImage>,
}

/// Cap parallel README image downloads.
const MAX_CONCURRENT_README_IMAGE_FETCHES: usize = 4;
/// Downloaded README images kept for pages opened again.
const MAX_CACHED_README_IMAGES: usize = 200;

/// Cap parallel sidebar icon fetch threads so opening the Extensions view stays lightweight.
const MAX_CONCURRENT_ICON_FETCHES: usize = 6;

pub(super) struct ScheduledUpdateOutcome {
    pub scheduler: ExtensionUpdateScheduler,
    pub report: UpdateRunReport,
    pub notifications: Vec<UpdateNotification>,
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
    next_page: Option<PendingJob<SearchJobOutcome>>,
    detail_fetches: HashMap<String, PendingJob<DetailFetchOutcome>>,
    installs: HashMap<String, PendingJob<InstallJobOutcome>>,
    pack_installs: HashMap<String, PendingJob<PackInstallJobOutcome>>,
    icon_fetches: HashMap<String, PendingJob<IconFetchOutcome>>,
    attempted_icon_fetches: HashSet<String>,
    readme_image_fetches: HashMap<String, PendingJob<ReadmeImageOutcome>>,
    /// Addresses already downloaded or tried, so a failed image isn't fetched again.
    attempted_readme_images: HashSet<String>,
    /// Downloaded README images, for pages opened again later.
    readme_image_cache: HashMap<String, rustcode_platform::render::RemoteImage>,
    update_check: Option<PendingJob<Result<Vec<ExtensionUpdateAvailable>, String>>>,
    scheduled_update: Option<PendingJob<ScheduledUpdateOutcome>>,
    update_scheduler: Option<ExtensionUpdateScheduler>,
    wake_callback: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl MarketplaceJobs {
    pub fn set_wake_callback(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.wake_callback = Some(cb);
    }

    pub fn has_pending(&self) -> bool {
        self.active_search.is_some()
            || self.next_page.is_some()
            || !self.detail_fetches.is_empty()
            || !self.installs.is_empty()
            || !self.pack_installs.is_empty()
            || !self.icon_fetches.is_empty()
            || !self.readme_image_fetches.is_empty()
            || self.update_check.is_some()
            || self.scheduled_update.is_some()
    }

    pub fn has_active_search(&self) -> bool {
        self.active_search.is_some()
    }

    pub fn cancel_active_search(&mut self) {
        self.search_seq = self.search_seq.wrapping_add(1);
        self.active_search = None;
        self.next_page = None;
    }

    pub fn spawn_search(
        &mut self,
        client: Arc<MarketplaceClient>,
        raw_query: String,
        parsed: ParsedExtensionQuery,
    ) -> u64 {
        self.search_seq = self.search_seq.wrapping_add(1);
        self.next_page = None;
        let seq = self.search_seq;
        let query_owned = raw_query.clone();
        let wake = self.wake_callback.clone();
        self.active_search = Some(PendingJob::spawn_with_wake(wake, move || {
            let res = if raw_query.contains('@') {
                run_async_on_worker(async move {
                    client
                        .search_query(&raw_query, Some(25), Some(0))
                        .await
                        .map(|page| SearchResponse {
                            total_size: page.total_size,
                            extensions: page.items,
                        })
                        .map_err(|e| e.to_string())
                })
                .and_then(|inner| inner)
            } else {
                let (sort_by, sort_order) = if parsed.keywords.trim().is_empty()
                    && parsed.sort_by.is_none()
                {
                    (Some("downloadCount".to_string()), Some("desc".to_string()))
                } else {
                    (parsed.sort_by.clone(), parsed.sort_order.clone())
                };
                run_async_on_worker(async move {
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
                .and_then(|inner| inner)
            };

            SearchJobOutcome {
                seq,
                query: query_owned,
                append: false,
                result: res,
            }
        }));
        seq
    }

    pub fn spawn_next_page(
        &mut self,
        client: Arc<MarketplaceClient>,
        raw_query: String,
        offset: usize,
        page_size: usize,
    ) {
        if self.next_page.is_some() {
            return;
        }
        let seq = self.search_seq;
        let query_owned = raw_query.clone();
        let wake = self.wake_callback.clone();
        self.next_page = Some(PendingJob::spawn_with_wake(wake, move || {
            let res = run_async_on_worker(async move {
                client
                    .search_query(&raw_query, Some(page_size.max(1)), Some(offset))
                    .await
                    .map(|page| SearchResponse {
                        total_size: page.total_size,
                        extensions: page.items,
                    })
                    .map_err(|e| e.to_string())
            })
            .and_then(|inner| inner);
            SearchJobOutcome {
                seq,
                query: query_owned,
                append: true,
                result: res,
            }
        }));
    }

    pub fn poll_next_page(&mut self) -> Option<SearchJobOutcome> {
        let taken = self.next_page.as_ref()?.try_take()?;
        self.next_page = None;
        let outcome = taken?;
        if outcome.seq == self.search_seq {
            Some(outcome)
        } else {
            None
        }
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
        icon_cache_dir: Option<PathBuf>,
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
                let mut icon = local_root
                    .as_deref()
                    .zip(manifest.as_ref().and_then(|m| m.icon.as_deref()))
                    .and_then(|(root, rel)| {
                        ExtensionIconCache::load_local_extension_icon(root, rel)
                            .ok()
                            .map(|c| (c.bytes, c.format.mime_type().to_string()))
                    });
                let mut metadata = None;

                if let (Some(cli), Some((ns, name))) = (client, id_owned.split_once('.')) {
                    let ns_s = ns.to_string();
                    let nm_s = name.to_string();
                    let need_readme = readme_md.is_none();
                    let need_changelog = changelog_md.is_none();
                    let need_manifest = manifest.is_none();
                    let need_icon = icon.is_none();
                    if let Ok((m_opt, r_opt, c_opt, man_opt, icon_opt)) =
                        run_async_on_worker(async move {
                            let meta = cli.get_extension_metadata(&ns_s, &nm_s).await.ok();
                            let (r, c, man, ic) = if let Some(ref m) = meta {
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
                                let ic = if need_icon && m.icon_url().is_some() {
                                    if let Some(cache_dir) = icon_cache_dir {
                                        ExtensionIconCache::new(cache_dir)
                                            .get_or_fetch(&cli, m)
                                            .await
                                            .ok()
                                            .map(|ci| (ci.bytes, ci.format.mime_type().to_string()))
                                    } else {
                                        cli.download_extension_icon(m)
                                            .await
                                            .ok()
                                            .map(|(b, ct)| (b, ct.unwrap_or_default()))
                                    }
                                } else {
                                    None
                                };
                                (r, c, man, ic)
                            } else {
                                (None, None, None, None)
                            };
                            (meta, r, c, man, ic)
                        })
                    {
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
                        if icon.is_none() {
                            icon = icon_opt;
                        }
                    }
                }

                DetailFetchOutcome {
                    extension_id: id_owned,
                    metadata,
                    readme_md,
                    changelog_md,
                    manifest,
                    icon,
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

    pub fn spawn_install_with_pack(
        &mut self,
        installer: Arc<ExtensionInstaller>,
        namespace: String,
        name: String,
        pre_release: bool,
    ) -> bool {
        let root_id = ExtensionInstaller::extension_id(&namespace, &name);
        let key = root_id.to_ascii_lowercase();
        if self.pack_installs.contains_key(&key) {
            return false;
        }
        let wake = self.wake_callback.clone();
        self.pack_installs.insert(
            key,
            PendingJob::spawn_with_wake(wake, move || {
                let res = run_async_on_worker(async move {
                    installer
                        .install_with_pack(&namespace, &name, pre_release)
                        .await
                        .map_err(|e| e.to_string())
                })
                .and_then(|inner| inner);
                PackInstallJobOutcome {
                    root_id,
                    result: res,
                }
            }),
        );
        true
    }

    pub fn poll_pack_installs(&mut self) -> Vec<PackInstallJobOutcome> {
        let mut completed = Vec::new();
        let mut finished = Vec::new();
        for (key, job) in &self.pack_installs {
            if let Some(maybe_val) = job.try_take() {
                finished.push(key.clone());
                match maybe_val {
                    Some(outcome) => completed.push(outcome),
                    None => completed.push(PackInstallJobOutcome {
                        root_id: key.clone(),
                        result: Err("Pack installation worker terminated unexpectedly".to_string()),
                    }),
                }
            }
        }
        for key in finished {
            self.pack_installs.remove(&key);
        }
        completed
    }

    pub fn spawn_install_specific_version(
        &mut self,
        installer: Arc<ExtensionInstaller>,
        namespace: String,
        name: String,
        version: String,
        pin: bool,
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
                        .install_specific_version(&namespace, &name, &version, pin)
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

    pub fn spawn_rollback_version(
        &mut self,
        installer: Arc<ExtensionInstaller>,
        namespace: String,
        name: String,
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
                        .rollback_to_previous_version(&namespace, &name)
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

    pub fn clear_attempted_icon_fetches(&mut self) {
        self.attempted_icon_fetches.clear();
    }

    pub fn active_icon_fetch_count(&self) -> usize {
        self.icon_fetches.len()
    }

    pub fn icon_fetch_in_flight_or_attempted(&self, id: &str) -> bool {
        let key = id.trim().to_ascii_lowercase();
        self.icon_fetches.contains_key(&key) || self.attempted_icon_fetches.contains(&key)
    }

    pub fn spawn_icon_fetch(
        &mut self,
        client: Arc<MarketplaceClient>,
        cache_dir: Option<PathBuf>,
        meta: ExtensionMetadata,
    ) {
        let ext_id = meta.id();
        let key = ext_id.trim().to_ascii_lowercase();
        if key.is_empty() || self.icon_fetches.contains_key(&key) {
            return;
        }
        self.attempted_icon_fetches.insert(key.clone());
        let wake = self.wake_callback.clone();
        self.icon_fetches.insert(
            key,
            PendingJob::spawn_with_wake(wake, move || {
                async fn fetch_with_optional_cache(
                    client: &MarketplaceClient,
                    cache_dir: Option<&Path>,
                    meta: &ExtensionMetadata,
                ) -> Result<(Vec<u8>, String), String> {
                    if let Some(dir) = cache_dir {
                        ExtensionIconCache::new(dir.to_path_buf())
                            .get_or_fetch(client, meta)
                            .await
                            .map(|ci| (ci.bytes, ci.format.mime_type().to_string()))
                            .map_err(|e| e.to_string())
                    } else {
                        client
                            .download_extension_icon(meta)
                            .await
                            .map(|(b, ct)| (b, ct.unwrap_or_default()))
                            .map_err(|e| e.to_string())
                    }
                }

                let (fresh_meta, res) = match run_async_on_worker(async move {
                    let has_usable_direct = meta.icon_url().is_some()
                        && !meta.version.is_empty()
                        && meta.version != "0.0.0";
                    let initial = if has_usable_direct {
                        Some(fetch_with_optional_cache(&client, cache_dir.as_deref(), &meta).await)
                    } else {
                        None
                    };
                    if let Some(Ok(ok)) = initial {
                        return (None, Ok(ok));
                    }
                    // Curated offline entries or stubs may have a missing or stale icon URL (e.g. 404);
                    // resolve current metadata from Open VSX once, matching `spawn_detail_fetch`.
                    if !meta.namespace.is_empty() && !meta.name.is_empty() {
                        if let Ok(fresh) = client
                            .get_extension_metadata(&meta.namespace, &meta.name)
                            .await
                        {
                            if fresh.icon_url().is_some() {
                                let fetched =
                                    fetch_with_optional_cache(&client, cache_dir.as_deref(), &fresh)
                                        .await;
                                return (Some(fresh), fetched);
                            }
                            return (
                                Some(fresh),
                                Err(format!("No icon URL for extension '{}'", meta.id())),
                            );
                        }
                    }
                    (
                        None,
                        initial.unwrap_or_else(|| {
                            Err(format!("No icon URL for extension '{}'", meta.id()))
                        }),
                    )
                }) {
                    Ok(pair) => pair,
                    Err(e) => (None, Err(e)),
                };
                IconFetchOutcome {
                    extension_id: ext_id,
                    metadata: fresh_meta,
                    result: res,
                }
            }),
        );
    }

    /// Start downloading a README image unless it is in flight, done or failed already.
    /// Returns whether a download started.
    pub fn spawn_readme_image_fetch(&mut self, client: Arc<MarketplaceClient>, url: &str) -> bool {
        if self.readme_image_fetches.len() >= MAX_CONCURRENT_README_IMAGE_FETCHES
            || !self.attempted_readme_images.insert(url.to_string())
        {
            return false;
        }
        let wake = self.wake_callback.clone();
        let owned = url.to_string();
        self.readme_image_fetches.insert(
            owned.clone(),
            PendingJob::spawn_with_wake(wake, move || {
                let fetched =
                    run_async_on_worker(async { client.download_readme_image(&owned).await });
                let image = match fetched {
                    Ok(Ok((bytes, content_type))) => rustcode_platform::render::decode_remote_image(
                        &bytes,
                        content_type.as_deref(),
                    ),
                    _ => None,
                };
                ReadmeImageOutcome { url: owned, image }
            }),
        );
        true
    }

    /// A README image downloaded earlier in this session.
    pub fn cached_readme_image(&self, url: &str) -> Option<&rustcode_platform::render::RemoteImage> {
        self.readme_image_cache.get(url)
    }

    pub fn poll_readme_image_fetches(&mut self) -> Vec<ReadmeImageOutcome> {
        let mut completed = Vec::new();
        let mut finished = Vec::new();
        for (key, job) in &self.readme_image_fetches {
            if let Some(maybe_val) = job.try_take() {
                finished.push(key.clone());
                if let Some(outcome) = maybe_val {
                    completed.push(outcome);
                }
            }
        }
        for key in finished {
            self.readme_image_fetches.remove(&key);
        }
        for outcome in &completed {
            if let Some(image) = &outcome.image {
                if self.readme_image_cache.len() >= MAX_CACHED_README_IMAGES {
                    self.readme_image_cache.clear();
                }
                self.readme_image_cache
                    .insert(outcome.url.clone(), image.clone());
            }
        }
        completed
    }

    pub fn poll_icon_fetches(&mut self) -> Vec<IconFetchOutcome> {
        let mut completed = Vec::new();
        let mut finished = Vec::new();
        for (key, job) in &self.icon_fetches {
            if let Some(maybe_val) = job.try_take() {
                finished.push(key.clone());
                if let Some(outcome) = maybe_val {
                    completed.push(outcome);
                }
            }
        }
        for key in finished {
            self.icon_fetches.remove(&key);
        }
        completed
    }

    pub fn spawn_scheduled_update_tick(
        &mut self,
        installer: Arc<ExtensionInstaller>,
        config: ConfigurationService,
        force_now: bool,
    ) -> bool {
        if self.scheduled_update.is_some() {
            return false;
        }
        let scheduler = self.update_scheduler.get_or_insert_with(|| {
            let sched_cfg = UpdateSchedulerConfig::from_configuration(&config);
            let initial_delay = sched_cfg.check_interval;
            ExtensionUpdateScheduler::with_initial_delay(sched_cfg, initial_delay)
        });
        if !force_now && !scheduler.is_due(Instant::now()) {
            return false;
        }
        let mut owned_scheduler = self.update_scheduler.take().unwrap_or_else(|| {
            let sched_cfg = UpdateSchedulerConfig::from_configuration(&config);
            let initial_delay = sched_cfg.check_interval;
            ExtensionUpdateScheduler::with_initial_delay(sched_cfg, initial_delay)
        });
        let wake = self.wake_callback.clone();
        self.scheduled_update = Some(PendingJob::spawn_with_wake(wake, move || {
            let report = run_async_on_worker(async {
                owned_scheduler.tick(&installer, &config).await
            })
            .unwrap_or_default();
            let notifications = owned_scheduler.drain_notifications();
            ScheduledUpdateOutcome {
                scheduler: owned_scheduler,
                report,
                notifications,
            }
        }));
        true
    }

    pub fn poll_scheduled_update(&mut self) -> Option<ScheduledUpdateOutcome> {
        let taken = self.scheduled_update.as_ref()?.try_take()?;
        self.scheduled_update = None;
        let outcome = taken?;
        self.update_scheduler = Some(outcome.scheduler);
        Some(ScheduledUpdateOutcome {
            scheduler: ExtensionUpdateScheduler::new(UpdateSchedulerConfig::default()),
            report: outcome.report,
            notifications: outcome.notifications,
        })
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
            if let Some(icon_rel) = ext.manifest.icon.as_deref() {
                if let Ok(icon) =
                    ExtensionIconCache::load_local_extension_icon(&ext.root_dir, icon_rel)
                {
                    let mime = Some(icon.format.mime_type());
                    let _ = detail_view.set_icon_bytes(&icon.bytes, mime);
                    let _ = self
                        .view
                        .extensions_view
                        .set_extension_icon_bytes(id, &icon.bytes, mime);
                }
            }
            if readme_md.is_none() {
                detail_view.readme_md = read_local_extension_doc(&ext.root_dir, README_CANDIDATES);
            }
            if changelog_md.is_none() {
                detail_view.changelog_md =
                    read_local_extension_doc(&ext.root_dir, CHANGELOG_CANDIDATES);
            }
        }
        if detail_view.icon_image.is_none() {
            if let Some(img) = self
                .view
                .extensions_view
                .icon_images
                .get(&id.trim().to_ascii_lowercase())
                .cloned()
            {
                detail_view.icon_image = Some(img);
            }
        }
        if detail_view.icon_image.is_none() {
            if let (Some(inst), Some(meta)) = (installer_opt.as_ref(), cached_meta.as_ref()) {
                let cache = ExtensionIconCache::new(inst.icon_cache_dir());
                if let Some(cached) = cache.get_cached(&meta.id(), &meta.version) {
                    let mime = Some(cached.format.mime_type());
                    let _ = detail_view.set_icon_bytes(&cached.bytes, mime);
                }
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
                || detail_view.last_updated.is_none()
                || detail_view.icon_image.is_none());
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
            let icon_cache_dir = installer_opt.map(|i| i.icon_cache_dir());
            self.marketplace_jobs.spawn_detail_fetch(
                client,
                id.to_string(),
                local_root,
                icon_cache_dir,
            );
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

    /// Synchronize active workspace scope, workspace recommendations, and local extension icons.
    pub fn sync_extensions_workspace_context(&mut self) {
        let ws_root = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.clone());
        let ws_id = ws_root
            .as_deref()
            .map(rustcode_platform::path_to_file_uri);
        self.view.extensions_view.set_active_workspace(ws_id);
        let dismissed: HashSet<String> = self
            .config
            .get::<Vec<String>>("extensions.dismissedRecommendations")
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
        self.view.extensions_view.load_workspace_recommendations(
            ws_root.as_deref(),
            &dismissed,
            true,
            5,
        );
        self.hydrate_installed_extension_icons();
    }

    /// Load validated PNG/SVG local icons from installed extension manifests into the sidebar cache.
    pub fn hydrate_installed_extension_icons(&mut self) {
        let Some(installer) = self.view.extensions_view.installer.clone() else {
            return;
        };
        for ext in installer.list_installed() {
            let ext_id = ext.id();
            let key = ext_id.to_ascii_lowercase();
            if self.view.extensions_view.icon_images.contains_key(&key) {
                continue;
            }
            if let Some(icon_rel) = ext.manifest.icon.as_deref() {
                if let Ok(cached) =
                    ExtensionIconCache::load_local_extension_icon(&ext.root_dir, icon_rel)
                {
                    let _ = self.view.extensions_view.set_extension_icon_bytes(
                        &ext_id,
                        &cached.bytes,
                        Some(cached.format.mime_type()),
                    );
                }
            }
        }
    }

    /// Forward raw Node/V8 `.cpuprofile` JSON into the attached `ExtHostProfiler`.
    pub fn ingest_node_cpu_profile_json(&mut self, raw_json: &str) -> Result<usize, String> {
        let profiler = self
            .language_bridge
            .as_ref()
            .map(|b| Arc::clone(b.profiler()))
            .or_else(|| self.view.extensions_view.profiler.clone())
            .ok_or_else(|| "No Extension Host profiler attached".to_string())?;
        let profile = profiler.ingest_v8_cpu_profile_json(raw_json)?;
        Ok(profile.samples.len())
    }

    /// Drive one due tick of `ExtensionUpdateScheduler` honoring `extensions.autoCheckUpdates`
    /// and `extensions.autoUpdate`.
    pub fn tick_extension_update_scheduler(&mut self, force_now: bool) -> bool {
        if !self.background_marketplace && !force_now {
            return false;
        }
        let Some(installer) = self.view.extensions_view.installer.clone() else {
            return false;
        };
        if !ExtensionAutoUpdater::should_auto_check(&self.config) && !force_now {
            return false;
        }
        if !self.background_marketplace {
            let mut scheduler = self.marketplace_jobs.update_scheduler.take().unwrap_or_else(|| {
                let sched_cfg = UpdateSchedulerConfig::from_configuration(&self.config);
                let initial_delay = sched_cfg.check_interval;
                ExtensionUpdateScheduler::with_initial_delay(sched_cfg, initial_delay)
            });
            if !force_now && !scheduler.is_due(Instant::now()) {
                self.marketplace_jobs.update_scheduler = Some(scheduler);
                return false;
            }
            let report = run_async_on_worker(async {
                scheduler.tick(&installer, &self.config).await
            })
            .unwrap_or_default();
            let notifications = scheduler.drain_notifications();
            self.marketplace_jobs.update_scheduler = Some(scheduler);
            self.apply_scheduled_update_report(report, notifications);
            return true;
        }
        self.marketplace_jobs
            .spawn_scheduled_update_tick(installer, self.config.clone(), force_now)
    }

    fn apply_scheduled_update_report(
        &mut self,
        report: UpdateRunReport,
        notifications: Vec<UpdateNotification>,
    ) {
        let applied_ids: HashSet<String> = report
            .updates_applied
            .iter()
            .map(|u| u.id.to_ascii_lowercase())
            .collect();
        let remaining: Vec<ExtensionUpdateAvailable> = report
            .updates_found
            .into_iter()
            .filter(|u| !applied_ids.contains(&u.id.to_ascii_lowercase()))
            .collect();
        let remaining_count = remaining.len();
        self.view.extensions_view.set_available_updates(remaining);
        if !applied_ids.is_empty() {
            self.view.extensions_view.refresh_installed();
            for applied in &report.updates_applied {
                self.register_extension_contributions_by_id(&applied.id);
                self.sync_open_extension_detail_state(&applied.id);
            }
            self.hydrate_installed_extension_icons();
        }
        for notif in notifications {
            let tag = format!("builtin:extUpdate:{}", notif.id.to_ascii_lowercase());
            if let Some(err) = notif.error {
                self.view.notifications.push_builtin_toast(
                    &tag,
                    NotificationSeverity::Warning,
                    &format!(
                        "Failed to update {} ({} -> {}): {}",
                        notif.id, notif.from_version, notif.to_version, err
                    ),
                    None,
                    &[],
                );
            } else if notif.applied {
                self.view.notifications.push_builtin_info(
                    &tag,
                    &format!(
                        "Updated extension '{}' ({} -> {}).",
                        notif.id, notif.from_version, notif.to_version
                    ),
                    &[],
                );
            } else if notif.skipped_pinned {
                self.view.notifications.push_builtin_info(
                    &tag,
                    &format!(
                        "Skipped update for pinned extension '{}' (pinned at {}, latest {}).",
                        notif.id, notif.from_version, notif.to_version
                    ),
                    &[],
                );
            }
        }
        if !report.updates_applied.is_empty() {
            self.view.extensions_view.status_message = Some(format!(
                "Updated {} extension(s); {} update(s) remaining",
                report.updates_applied.len(),
                remaining_count
            ));
        } else if remaining_count > 0 {
            self.view.extensions_view.status_message =
                Some(format!("{} extension update(s) available", remaining_count));
        }
    }

    fn apply_loaded_extension_install(&mut self, loaded: LoadedExtension) {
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
        self.hydrate_installed_extension_icons();
        self.view.extensions_view.selected_id = Some(ext_id.clone());
        self.view.extensions_view.status_message =
            Some(format!("Installed {} v{}", display_name, version));
        self.register_extension_contributions_by_id(&ext_id);
        self.pending_installed_extensions.push(loaded);
        self.set_detail_status_message(&ext_id, Some(format!("Installed v{}", version)));
        self.sync_open_extension_detail_state(&ext_id);
        self.view.notifications.push_builtin_info(
            &format!("builtin:extInstalled:{}", ext_id.to_ascii_lowercase()),
            &format!("Installed extension '{}' (v{}).", display_name, version),
            &[],
        );
    }

    fn active_workspace_enablement_id(&self) -> Option<String> {
        self.view
            .extensions_view
            .active_workspace_id
            .clone()
            .or_else(|| {
                self.view
                    .workspace
                    .folders()
                    .first()
                    .map(|f| rustcode_platform::path_to_file_uri(&f.path))
            })
    }

    fn sync_bisect_contributions(&mut self) {
        let Some(installer) = self.view.extensions_view.installer.clone() else {
            return;
        };
        let ws_id = self.active_workspace_enablement_id();
        for ext in installer.list_installed() {
            let id = ext.id();
            if installer.is_enabled_in_workspace(&id, ws_id.as_deref()) {
                self.register_extension_contributions_by_id(&id);
            } else {
                self.extension_disposables.remove(&id.to_ascii_lowercase());
                self.queue_extension_deactivation(id);
            }
        }
    }

    fn request_install_with_pack(&mut self, namespace: &str, name: &str, pre_release: bool) {
        let root_id = ExtensionInstaller::extension_id(namespace, name);
        let Some(installer) = self.view.extensions_view.installer.clone() else {
            self.view.extensions_view.mark_installing(&root_id, false);
            return;
        };
        if !self.background_marketplace {
            match self
                .view
                .extensions_view
                .install_with_pack_sync(namespace, name, pre_release)
            {
                Ok(items) => {
                    for item in &items {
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
                    self.hydrate_installed_extension_icons();
                }
                Err(err) => {
                    let msg = format!("Failed to install pack {}: {}", root_id, err);
                    self.view.extensions_view.status_message = Some(msg.clone());
                    self.set_detail_status_message(&root_id, Some(msg));
                }
            }
            return;
        }
        self.view.extensions_view.mark_installing(&root_id, true);
        self.view.extensions_view.status_message = Some(format!("Installing pack {}...", root_id));
        self.sync_open_extension_detail_state(&root_id);
        self.marketplace_jobs.spawn_install_with_pack(
            installer,
            namespace.to_string(),
            name.to_string(),
            pre_release,
        );
    }

    fn request_install_specific_version(&mut self, id: &str, version: &str, pin: bool) {
        let Some((ns, name)) = id.split_once('.') else {
            return;
        };
        let Some(installer) = self.view.extensions_view.installer.clone() else {
            return;
        };
        if !self.background_marketplace {
            match self
                .view
                .extensions_view
                .install_specific_version_sync(ns, name, version, pin)
            {
                Ok(item) => {
                    self.register_extension_contributions_by_id(&item.id);
                    if let Some(loaded) = installer
                        .list_installed()
                        .into_iter()
                        .find(|e| e.id().eq_ignore_ascii_case(&item.id))
                    {
                        self.pending_installed_extensions.push(loaded);
                    }
                    self.hydrate_installed_extension_icons();
                    self.sync_open_extension_detail_state(&item.id);
                }
                Err(err) => {
                    let msg = format!("Failed to install {}@{}: {}", id, version, err);
                    self.view.extensions_view.status_message = Some(msg.clone());
                    self.set_detail_status_message(id, Some(msg));
                }
            }
            return;
        }
        self.view.extensions_view.mark_installing(id, true);
        self.view.extensions_view.status_message = Some(format!("Installing {} v{}...", id, version));
        self.sync_open_extension_detail_state(id);
        self.marketplace_jobs.spawn_install_specific_version(
            installer,
            ns.to_string(),
            name.to_string(),
            version.to_string(),
            pin,
        );
    }

    fn request_rollback_version(&mut self, id: &str) {
        let Some((ns, name)) = id.split_once('.') else {
            return;
        };
        let Some(installer) = self.view.extensions_view.installer.clone() else {
            return;
        };
        if !self.background_marketplace {
            let ns_s = ns.to_string();
            let nm_s = name.to_string();
            let res = run_async_on_worker(async move {
                installer
                    .rollback_to_previous_version(&ns_s, &nm_s)
                    .await
                    .map_err(|e| e.to_string())
            })
            .and_then(|inner| inner);
            match res {
                Ok(loaded) => self.apply_loaded_extension_install(loaded),
                Err(err) => {
                    let msg = format!("Failed to roll back {}: {}", id, err);
                    self.view.extensions_view.status_message = Some(msg.clone());
                    self.set_detail_status_message(id, Some(msg));
                }
            }
            return;
        }
        self.view.extensions_view.mark_installing(id, true);
        self.view.extensions_view.status_message = Some(format!("Rolling back {}...", id));
        self.sync_open_extension_detail_state(id);
        self.marketplace_jobs
            .spawn_rollback_version(installer, ns.to_string(), name.to_string());
    }

    /// Handle one extended sidebar action drained via `extensions_view.drain_extended_actions()`.
    pub fn handle_extensions_extended_action(&mut self, action: ExtensionsExtendedAction) {
        match action {
            ExtensionsExtendedAction::LoadNextPage {
                query,
                offset,
                page_size,
            } => {
                let Some(client) = self.view.extensions_view.effective_client() else {
                    self.view.extensions_view.is_loading_more = false;
                    return;
                };
                if !self.background_marketplace {
                    let q_clone = query.clone();
                    let res = run_async_on_worker(async move {
                        client
                            .search_query(&q_clone, Some(page_size.max(1)), Some(offset))
                            .await
                            .map(|page| SearchResponse {
                                total_size: page.total_size,
                                extensions: page.items,
                            })
                            .map_err(|e| e.to_string())
                    })
                    .and_then(|inner| inner);
                    match res {
                        Ok(resp) => self
                            .view
                            .extensions_view
                            .append_marketplace_page(&query, resp),
                        Err(err) => {
                            self.view.extensions_view.is_loading_more = false;
                            self.view.extensions_view.status_message =
                                Some(format!("Failed to load next page: {}", err));
                        }
                    }
                } else {
                    self.view.extensions_view.is_loading_more = true;
                    self.marketplace_jobs
                        .spawn_next_page(client, query, offset, page_size);
                }
            }
            ExtensionsExtendedAction::InstallWithPack {
                namespace,
                name,
                pre_release,
            } => self.request_install_with_pack(&namespace, &name, pre_release),
            ExtensionsExtendedAction::InstallSpecificVersion { id, version, pin } => {
                self.request_install_specific_version(&id, &version, pin);
            }
            ExtensionsExtendedAction::RollbackVersion { id } => {
                self.request_rollback_version(&id);
            }
            ExtensionsExtendedAction::EnableForWorkspace { id, workspace_id } => {
                if let Some(installer) = self.view.extensions_view.installer.clone() {
                    let _ = installer.enable_for_workspace(&id, &workspace_id);
                    self.view.extensions_view.refresh_installed();
                }
                self.register_extension_contributions_by_id(&id);
                self.sync_open_extension_detail_state(&id);
            }
            ExtensionsExtendedAction::DisableForWorkspace { id, workspace_id } => {
                if let Some(installer) = self.view.extensions_view.installer.clone() {
                    let _ = installer.disable_for_workspace(&id, &workspace_id);
                    self.view.extensions_view.refresh_installed();
                }
                self.extension_disposables.remove(&id.to_ascii_lowercase());
                self.queue_extension_deactivation(id.clone());
                self.sync_open_extension_detail_state(&id);
            }
            ExtensionsExtendedAction::BisectStart => {
                if self.view.extensions_view.bisect_session.is_none() {
                    let _ = self.view.extensions_view.start_extension_bisect();
                    let _ = self.view.extensions_view.drain_extended_actions();
                }
                self.sync_bisect_contributions();
                if let Some(msg) = self
                    .view
                    .extensions_view
                    .bisect_session
                    .as_ref()
                    .map(|s| s.summary_message())
                {
                    self.view
                        .notifications
                        .push_builtin_info("builtin:extBisect", &msg, &[]);
                }
            }
            ExtensionsExtendedAction::BisectRespond(_response) => {
                self.sync_bisect_contributions();
                if let Some(msg) = self
                    .view
                    .extensions_view
                    .bisect_session
                    .as_ref()
                    .map(|s| s.summary_message())
                {
                    self.view
                        .notifications
                        .push_builtin_info("builtin:extBisect", &msg, &[]);
                }
            }
            ExtensionsExtendedAction::BisectStop => {
                if self.view.extensions_view.bisect_session.is_some() {
                    let _ = self.view.extensions_view.stop_extension_bisect();
                    let _ = self.view.extensions_view.drain_extended_actions();
                }
                self.sync_bisect_contributions();
                self.view.notifications.push_builtin_info(
                    "builtin:extBisect",
                    "Extension Bisect stopped and original extension enablement restored.",
                    &[],
                );
            }
            ExtensionsExtendedAction::StartCpuProfile => {
                if let Some(bridge) = &self.language_bridge {
                    let profiler = Arc::clone(bridge.profiler());
                    self.view.extensions_view.set_profiler(Arc::clone(&profiler));
                    if !profiler.is_cpu_profiling() {
                        let _ = profiler.start_cpu_profile(1_000);
                    }
                }
                self.view.extensions_view.show_running_extensions = true;
                self.view.notifications.push_builtin_info(
                    "builtin:extCpuProfile",
                    "Recording Extension Host CPU profile...",
                    &[],
                );
            }
            ExtensionsExtendedAction::StopCpuProfile => {
                let summary = if let Some(profiler) = self
                    .view
                    .extensions_view
                    .profiler
                    .clone()
                    .or_else(|| self.language_bridge.as_ref().map(|b| Arc::clone(b.profiler())))
                {
                    if profiler.is_cpu_profiling() {
                        let _ = profiler.stop_cpu_profile();
                    }
                    profiler.format_cpu_profile_summary(5)
                } else {
                    "CPU profiling stopped.".to_string()
                };
                self.view.notifications.push_builtin_info(
                    "builtin:extCpuProfile",
                    &summary,
                    &[],
                );
            }
            ExtensionsExtendedAction::ExportCpuProfile => {
                let profiler = self
                    .view
                    .extensions_view
                    .profiler
                    .clone()
                    .or_else(|| self.language_bridge.as_ref().map(|b| Arc::clone(b.profiler())));
                let Some(profiler) = profiler else {
                    self.view.extensions_view.status_message =
                        Some("No Extension Host profiler attached".to_string());
                    return;
                };
                let dialog_opts = FileDialogOptions {
                    title: Some("Save Extension Host CPU Profile".to_string()),
                    default_directory: self
                        .view
                        .workspace
                        .folders()
                        .first()
                        .map(|f| f.path.clone()),
                    default_file_name: Some("rustcode-exthost.cpuprofile".to_string()),
                    filters: vec![("CPU Profile".to_string(), vec!["cpuprofile".to_string()])],
                };
                let target_path = self.file_dialog_backend.pick_save_file(&dialog_opts).or_else(
                    || {
                        self.user_settings_path
                            .as_deref()
                            .and_then(Path::parent)
                            .map(|dir| dir.join("rustcode-exthost.cpuprofile"))
                    },
                );
                if let Some(path) = target_path {
                    match profiler.save_cpuprofile_to_file(&path) {
                        Ok(()) => {
                            let msg = format!("Exported CPU profile to {}", path.display());
                            self.view.extensions_view.status_message = Some(msg.clone());
                            self.view.notifications.push_builtin_info(
                                "builtin:extCpuProfileExport",
                                &msg,
                                &[],
                            );
                        }
                        Err(err) => {
                            self.view.extensions_view.status_message =
                                Some(format!("Failed to export CPU profile: {}", err));
                        }
                    }
                } else if let Ok(json) = profiler.export_cpuprofile_json() {
                    self.open_file(
                        "untitled://rustcode-exthost.cpuprofile",
                        "rustcode-exthost.cpuprofile",
                        &json,
                        false,
                    );
                }
            }
            ExtensionsExtendedAction::ToggleRunningExtensions(show) => {
                self.view.extensions_view.show_running_extensions = show;
                if show {
                    if let Some(bridge) = &self.language_bridge {
                        self.view
                            .extensions_view
                            .set_profiler(Arc::clone(bridge.profiler()));
                    }
                }
            }
            ExtensionsExtendedAction::ApplyScheduledUpdates => {
                let _ = self.tick_extension_update_scheduler(true);
            }
            ExtensionsExtendedAction::RequestIcon { id, url } => {
                if let Some(installer) = self.view.extensions_view.installer.clone() {
                    if let Some(ext) = installer
                        .list_installed()
                        .into_iter()
                        .find(|e| e.id().eq_ignore_ascii_case(&id))
                    {
                        if let Some(icon_rel) = ext.manifest.icon.as_deref() {
                            if let Ok(cached) =
                                ExtensionIconCache::load_local_extension_icon(&ext.root_dir, icon_rel)
                            {
                                let mime = Some(cached.format.mime_type());
                                let _ = self.view.extensions_view.set_extension_icon_bytes(
                                    &id,
                                    &cached.bytes,
                                    mime,
                                );
                                let key = format!("extension-detail:{}", id.to_ascii_lowercase());
                                if let Some(detail) =
                                    self.view.editor_area.extension_detail_views.get_mut(&key)
                                {
                                    let _ = detail.set_icon_bytes(&cached.bytes, mime);
                                }
                                return;
                            }
                        }
                    }
                    if let Some(client) = self.view.extensions_view.effective_client() {
                        let meta = self
                            .view
                            .extensions_view
                            .cached_metadata(&id)
                            .cloned()
                            .unwrap_or_else(|| {
                                let (ns, name) = id.split_once('.').unwrap_or(("", id.as_str()));
                                ExtensionMetadata {
                                    namespace: ns.to_string(),
                                    name: name.to_string(),
                                    version: "0.0.0".to_string(),
                                    files: Some(rustcode_ext_host::marketplace::ExtensionFiles {
                                        download: None,
                                        icon: Some(url.clone()),
                                        manifest: None,
                                        readme: None,
                                        changelog: None,
                                        license: None,
                                        sha256: None,
                                        signature: None,
                                        public_key: None,
                                    }),
                                    ..Default::default()
                                }
                            });
                        let cache_dir = installer.icon_cache_dir();
                        if !self.background_marketplace {
                            let res = run_async_on_worker(async move {
                                ExtensionIconCache::new(cache_dir)
                                    .get_or_fetch(&client, &meta)
                                    .await
                            });
                            if let Ok(Ok(cached)) = res {
                                let mime = Some(cached.format.mime_type());
                                let _ = self.view.extensions_view.set_extension_icon_bytes(
                                    &id,
                                    &cached.bytes,
                                    mime,
                                );
                                let key = format!("extension-detail:{}", id.to_ascii_lowercase());
                                if let Some(detail) =
                                    self.view.editor_area.extension_detail_views.get_mut(&key)
                                {
                                    let _ = detail.set_icon_bytes(&cached.bytes, mime);
                                }
                            }
                        } else {
                            self.marketplace_jobs
                                .spawn_icon_fetch(client, Some(cache_dir), meta);
                        }
                    }
                }
            }
        }
    }

    /// Handle an extended action from a native `ExtensionDetailView`.
    pub fn handle_extension_detail_extended_action(
        &mut self,
        action: &ExtensionDetailExtendedAction,
    ) {
        match action {
            ExtensionDetailExtendedAction::InstallWithPack { extension_id } => {
                if let Some((ns, name)) = extension_id.split_once('.') {
                    self.request_install_with_pack(ns, name, false);
                }
            }
            ExtensionDetailExtendedAction::InstallSpecificVersion {
                extension_id,
                version,
                pin,
            } => self.request_install_specific_version(extension_id, version, *pin),
            ExtensionDetailExtendedAction::RollbackVersion {
                extension_id,
                target_version,
            } => {
                if target_version.trim().is_empty() {
                    self.request_rollback_version(extension_id);
                } else {
                    self.request_install_specific_version(extension_id, target_version, true);
                }
            }
            ExtensionDetailExtendedAction::EnableForWorkspace { extension_id } => {
                if let Some(ws_id) = self.active_workspace_enablement_id() {
                    self.handle_extensions_extended_action(
                        ExtensionsExtendedAction::EnableForWorkspace {
                            id: extension_id.clone(),
                            workspace_id: ws_id,
                        },
                    );
                }
            }
            ExtensionDetailExtendedAction::DisableForWorkspace { extension_id } => {
                if let Some(ws_id) = self.active_workspace_enablement_id() {
                    self.handle_extensions_extended_action(
                        ExtensionsExtendedAction::DisableForWorkspace {
                            id: extension_id.clone(),
                            workspace_id: ws_id,
                        },
                    );
                }
            }
            ExtensionDetailExtendedAction::UnpinVersion { extension_id } => {
                if let Some(installer) = self.view.extensions_view.installer.clone() {
                    let _ = installer.unpin_version(extension_id);
                    self.view.extensions_view.refresh_installed();
                    self.set_detail_status_message(
                        extension_id,
                        Some(format!("Unpinned {}", extension_id)),
                    );
                    self.sync_open_extension_detail_state(extension_id);
                }
            }
        }
    }

    /// Handle an extended `postMessage` emitted by a detail webview tab.
    pub(super) fn handle_extension_detail_extended_message(
        &mut self,
        msg: ExtensionDetailExtendedMessage,
    ) {
        match msg {
            ExtensionDetailExtendedMessage::InstallWithPack { extension_id } => {
                self.handle_extension_detail_extended_action(
                    &ExtensionDetailExtendedAction::InstallWithPack { extension_id },
                );
            }
            ExtensionDetailExtendedMessage::InstallSpecificVersion {
                extension_id,
                version,
                pin,
            } => {
                self.handle_extension_detail_extended_action(
                    &ExtensionDetailExtendedAction::InstallSpecificVersion {
                        extension_id,
                        version,
                        pin,
                    },
                );
            }
            ExtensionDetailExtendedMessage::RollbackVersion { extension_id } => {
                self.request_rollback_version(&extension_id);
            }
            ExtensionDetailExtendedMessage::EnableForWorkspace { extension_id } => {
                self.handle_extension_detail_extended_action(
                    &ExtensionDetailExtendedAction::EnableForWorkspace { extension_id },
                );
            }
            ExtensionDetailExtendedMessage::DisableForWorkspace { extension_id } => {
                self.handle_extension_detail_extended_action(
                    &ExtensionDetailExtendedAction::DisableForWorkspace { extension_id },
                );
            }
            ExtensionDetailExtendedMessage::UnpinVersion { extension_id } => {
                self.handle_extension_detail_extended_action(
                    &ExtensionDetailExtendedAction::UnpinVersion { extension_id },
                );
            }
        }
    }

    /// Drain queued extended actions from `extensions_view` and all open `ExtensionDetailView` tabs.
    pub fn drain_marketplace_extended_actions(&mut self) -> bool {
        let mut changed = false;
        let sidebar_actions = self.view.extensions_view.drain_extended_actions();
        for action in sidebar_actions {
            changed = true;
            self.handle_extensions_extended_action(action);
        }
        let mut detail_actions = Vec::new();
        for detail in self.view.editor_area.extension_detail_views.values_mut() {
            while let Some(act) = detail.take_extended_action() {
                detail_actions.push(act);
            }
        }
        for action in detail_actions {
            changed = true;
            self.handle_extension_detail_extended_action(&action);
        }
        changed
    }

    /// Poll debounced search timers, initial live marketplace load, and completed background jobs.
    /// Returns `true` when any visible state changed (or a new job started) so the desktop loop repaints.
    pub fn poll_marketplace_jobs(&mut self) -> bool {
        let mut changed = self.drain_marketplace_extended_actions();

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

        // 3b. Collect paginated next-page marketplace search results
        if let Some(outcome) = self.marketplace_jobs.poll_next_page() {
            if outcome.append && self.view.extensions_view.search_query == outcome.query {
                match outcome.result {
                    Ok(resp) => {
                        self.view
                            .extensions_view
                            .append_marketplace_page(&outcome.query, resp);
                    }
                    Err(err) => {
                        self.view.extensions_view.is_loading_more = false;
                        self.view.extensions_view.status_message =
                            Some(format!("Failed to load more extensions: {}", err));
                    }
                }
                changed = true;
            } else {
                self.view.extensions_view.is_loading_more = false;
            }
        }

        // 4. Collect completed detail metadata/README/CHANGELOG/manifest/icon fetches
        for detail_res in self.marketplace_jobs.poll_detail_fetches() {
            changed = true;
            let id_lower = detail_res.extension_id.to_ascii_lowercase();
            if let Some(ref meta) = detail_res.metadata {
                self.view.extensions_view.cache_metadata(meta.clone());
            }
            if let Some((ref bytes, ref mime)) = detail_res.icon {
                let ct = if mime.is_empty() { None } else { Some(mime.as_str()) };
                let _ = self.view.extensions_view.set_extension_icon_bytes(
                    &detail_res.extension_id,
                    bytes,
                    ct,
                );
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
                if let Some((bytes, mime)) = detail_res.icon {
                    let ct = if mime.is_empty() { None } else { Some(mime.as_str()) };
                    let _ = detail.set_icon_bytes(&bytes, ct);
                }
            }
        }

        // 4a. Web images of open README and changelog pages: keep finished downloads, then
        // start the next ones, as VS Code's extension page loads them.
        for outcome in self.marketplace_jobs.poll_readme_image_fetches() {
            if let Some(image) = outcome.image {
                for detail in self.view.editor_area.extension_detail_views.values_mut() {
                    if detail.accept_remote_image(&outcome.url, &image) {
                        changed = true;
                    }
                }
            }
        }
        if let Some(client) = self.view.extensions_view.effective_client() {
            let wanted: Vec<String> = self
                .view
                .editor_area
                .extension_detail_views
                .values_mut()
                .flat_map(|detail| {
                    let have = detail.remote_images.keys().cloned().collect::<HashSet<_>>();
                    detail
                        .remote_image_urls()
                        .iter()
                        .filter(|url| !have.contains(*url))
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .collect();
            for url in wanted {
                if let Some(image) = self.marketplace_jobs.cached_readme_image(&url).cloned() {
                    for detail in self.view.editor_area.extension_detail_views.values_mut() {
                        if detail.accept_remote_image(&url, &image) {
                            changed = true;
                        }
                    }
                } else {
                    self.marketplace_jobs
                        .spawn_readme_image_fetch(Arc::clone(&client), &url);
                }
            }
        }

        // 4b. Collect completed icon cache fetches
        for icon_res in self.marketplace_jobs.poll_icon_fetches() {
            if let Some(meta) = icon_res.metadata {
                self.view.extensions_view.cache_metadata(meta);
            }
            if let Ok((bytes, mime)) = icon_res.result {
                let ct = if mime.is_empty() { None } else { Some(mime.as_str()) };
                if self
                    .view
                    .extensions_view
                    .set_extension_icon_bytes(&icon_res.extension_id, &bytes, ct)
                    .is_ok()
                {
                    changed = true;
                }
                let tab_uri = format!(
                    "extension-detail:{}",
                    icon_res.extension_id.to_ascii_lowercase()
                );
                if let Some(detail) = self.view.editor_area.extension_detail_views.get_mut(&tab_uri) {
                    if detail.set_icon_bytes(&bytes, ct).is_ok() {
                        changed = true;
                    }
                }
            }
        }

        // 5. Collect completed VSIX downloads / installs / updates / rollbacks
        for inst_res in self.marketplace_jobs.poll_installs() {
            changed = true;
            self.view
                .extensions_view
                .mark_installing(&inst_res.extension_id, false);
            match inst_res.result {
                Ok(loaded) => self.apply_loaded_extension_install(loaded),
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

        // 5b. Collect completed extension pack / dependency installs
        for pack_res in self.marketplace_jobs.poll_pack_installs() {
            changed = true;
            self.view
                .extensions_view
                .mark_installing(&pack_res.root_id, false);
            match pack_res.result {
                Ok(installed) => {
                    let count = installed.len();
                    for loaded in installed {
                        self.apply_loaded_extension_install(loaded);
                    }
                    self.view.extensions_view.status_message = Some(format!(
                        "Installed {} ({} extension(s) in pack)",
                        pack_res.root_id, count
                    ));
                }
                Err(err) => {
                    let msg = format!("Failed to install pack {}: {}", pack_res.root_id, err);
                    self.view.extensions_view.status_message = Some(msg.clone());
                    self.set_detail_status_message(&pack_res.root_id, Some(msg.clone()));
                    self.sync_open_extension_detail_state(&pack_res.root_id);
                    self.view.notifications.push_builtin_toast(
                        &format!(
                            "builtin:extInstallErr:{}",
                            pack_res.root_id.to_ascii_lowercase()
                        ),
                        NotificationSeverity::Error,
                        &msg,
                        None,
                        &[],
                    );
                }
            }
        }

        // 6. Collect completed update checks & scheduled auto-update ticks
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
        if let Some(sched_res) = self.marketplace_jobs.poll_scheduled_update() {
            changed = true;
            self.apply_scheduled_update_report(sched_res.report, sched_res.notifications);
        }

        // 7. Hydrate cached icons and enqueue bounded background icon fetches for sidebar rows
        if ext_sidebar_visible && self.prefetch_sidebar_extension_icons() {
            changed = true;
        }

        changed
    }

    /// Hydrate disk-cached extension icons synchronously and enqueue up to
    /// `MAX_CONCURRENT_ICON_FETCHES` background fetches for visible `RECOMMENDED` and
    /// `MARKETPLACE` sidebar rows that don't have icons loaded yet.
    pub(super) fn prefetch_sidebar_extension_icons(&mut self) -> bool {
        let mut changed = false;
        let cache_dir = self
            .view
            .extensions_view
            .installer
            .as_ref()
            .map(|inst| inst.icon_cache_dir());
        let allow_remote = self.background_marketplace
            && !self.view.extensions_view.is_offline_fallback
            && !self.marketplace_jobs.has_active_search()
            && self.view.extensions_view.next_debounce_deadline().is_none();
        let client_opt = if allow_remote {
            self.view.extensions_view.effective_client()
        } else {
            None
        };

        let mut candidates: Vec<(String, String, String, String)> = Vec::new();
        let mut seen = HashSet::new();
        // Installed rows without a local icon fetch their marketplace logo too.
        if !self.view.extensions_view.installed_collapsed {
            for item in self.view.extensions_view.filtered_installed() {
                let key = item.id.trim().to_ascii_lowercase();
                if !key.is_empty() && seen.insert(key) {
                    candidates.push((
                        item.id.clone(),
                        item.publisher.clone(),
                        item.name.clone(),
                        item.version.clone(),
                    ));
                }
            }
        }
        if !self.view.extensions_view.recommended_collapsed {
            for item in self.view.extensions_view.filtered_recommended() {
                let key = item.id.trim().to_ascii_lowercase();
                if !key.is_empty() && seen.insert(key) {
                    candidates.push((item.id, item.namespace, item.name, item.version));
                }
            }
        }
        if !self.view.extensions_view.marketplace_collapsed {
            for item in self.view.extensions_view.filtered_marketplace() {
                let key = item.id.trim().to_ascii_lowercase();
                if !key.is_empty() && seen.insert(key) {
                    candidates.push((
                        item.id.clone(),
                        item.namespace.clone(),
                        item.name.clone(),
                        item.version.clone(),
                    ));
                }
            }
        }

        for (id, namespace, name, version) in candidates {
            let key = id.trim().to_ascii_lowercase();
            if self.view.extensions_view.icon_images.contains_key(&key) {
                continue;
            }
            let meta = self
                .view
                .extensions_view
                .cached_metadata(&id)
                .cloned()
                .unwrap_or_else(|| ExtensionMetadata {
                    namespace,
                    name,
                    version,
                    ..Default::default()
                });
            if let Some(dir) = cache_dir.as_ref() {
                if !meta.version.is_empty() && meta.version != "0.0.0" {
                    if let Some(cached) =
                        ExtensionIconCache::new(dir.clone()).get_cached(&meta.id(), &meta.version)
                    {
                        if self
                            .view
                            .extensions_view
                            .set_extension_icon_bytes(
                                &id,
                                &cached.bytes,
                                Some(cached.format.mime_type()),
                            )
                            .is_ok()
                        {
                            changed = true;
                            continue;
                        }
                    }
                }
            }
            let Some(client) = client_opt.as_ref() else {
                continue;
            };
            if self.marketplace_jobs.icon_fetch_in_flight_or_attempted(&key) {
                continue;
            }
            if self.marketplace_jobs.active_icon_fetch_count() >= MAX_CONCURRENT_ICON_FETCHES {
                break;
            }
            if meta.icon_url().is_none() && (meta.namespace.is_empty() || meta.name.is_empty()) {
                continue;
            }
            self.marketplace_jobs
                .spawn_icon_fetch(Arc::clone(client), cache_dir.clone(), meta);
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

    #[test]
    fn test_sidebar_prefetches_marketplace_and_recommended_icons_without_opening_detail() {
        let temp_dir = unique_temp_dir("rustcode_sidebar_icon_prefetch");
        let transport = Arc::new(MockHttpTransport::new());
        let svg_icon = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" fill="#3776ab"/></svg>"##;
        let search_icon_url = "https://open-vsx.org/api/demopub/demo-ext/1.0.0/file/logo.svg";
        let rec_icon_url = "https://open-vsx.org/api/ms-python/python/2026.2.0/file/images/python.svg";

        // 1. Live search result supplies its icon URL directly.
        transport.set_response(
            "https://open-vsx.org/api/-/search?query=&size=25&offset=0&sortBy=downloadCount&sortOrder=desc",
            serde_json::to_vec(&json!({
                "totalSize": 1,
                "extensions": [{
                    "namespace": "demopub",
                    "name": "demo-ext",
                    "version": "1.0.0",
                    "displayName": "Demo Ext",
                    "description": "Has direct icon URL",
                    "files": { "icon": search_icon_url }
                }]
            }))
            .unwrap(),
        );
        transport.set_response_with_content_type(
            search_icon_url,
            "image/svg+xml",
            svg_icon.to_vec(),
        );

        // 2. Recommended item's curated synthetic `/icon.png` URL is absent (404), so prefetcher
        //    resolves live metadata and downloads `files.icon`.
        transport.set_response(
            "https://open-vsx.org/api/ms-python/python",
            serde_json::to_vec(&json!({
                "namespace": "ms-python",
                "name": "python",
                "version": "2026.2.0",
                "displayName": "Python",
                "description": "Python extension",
                "files": { "icon": rec_icon_url }
            }))
            .unwrap(),
        );
        transport.set_response_with_content_type(
            rec_icon_url,
            "image/svg+xml",
            svg_icon.to_vec(),
        );

        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = Arc::new(ExtensionInstaller::new(client, &temp_dir));

        let mut window = WorkbenchWindow::default();
        window.view.extensions_view.set_installer(installer);
        window
            .view
            .extensions_view
            .set_recommended_extensions(vec![
                "ms-python.python".to_string(),
                "missingpub.no-icon".to_string(),
            ]);
        window.set_background_marketplace(true);
        window.handle_builtin_command_effects("workbench.view.extensions");

        poll_until(&mut window, |w| {
            w.view.extensions_view.icon_images.contains_key("demopub.demo-ext")
                && w.view.extensions_view.icon_images.contains_key("ms-python.python")
                && !w.marketplace_jobs.has_pending()
        });

        // No detail view was opened to populate sidebar icons.
        assert!(window.view.editor_area.extension_detail_views.is_empty());
        assert_eq!(
            window
                .view
                .extensions_view
                .cached_metadata("ms-python.python")
                .map(|m| m.version.as_str()),
            Some("2026.2.0")
        );
        // Failed extension is recorded so polling doesn't infinitely respawn fetches.
        assert!(window
            .marketplace_jobs
            .icon_fetch_in_flight_or_attempted("missingpub.no-icon"));
        assert!(!window.poll_marketplace_jobs());
        assert_eq!(window.marketplace_jobs.active_icon_fetch_count(), 0);

        // Opening the detail tab immediately reuses the already-loaded sidebar icon.
        window.open_extension_detail_tab("ms-python.python", None, None);
        let detail = window
            .view
            .editor_area
            .extension_detail_views
            .get("extension-detail:ms-python.python")
            .unwrap();
        assert!(detail.icon_image.is_some());

        // Manual refresh clears attempted_icon_fetches so retries are allowed.
        window.marketplace_jobs.clear_attempted_icon_fetches();
        assert!(!window
            .marketplace_jobs
            .icon_fetch_in_flight_or_attempted("missingpub.no-icon"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_sidebar_icon_prefetch_defers_remote_fetches_during_search_debounce() {
        let temp_dir = unique_temp_dir("rustcode_sidebar_icon_debounce");
        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = Arc::new(ExtensionInstaller::new(client, &temp_dir));

        let mut window = WorkbenchWindow::default();
        window.view.extensions_view.set_installer(installer);
        window.view.extensions_view.has_loaded_live_marketplace = true;
        window.set_background_marketplace(true);
        window.view.layout.mutate(|l| l.sidebar_visible = true);
        window.view.layout.set_sidebar_view("extensions");
        window.view.extensions_view.debounce_duration = Duration::from_secs(10);
        window.view.extensions_view.search_query = "rust".to_string();
        window.view.extensions_view.schedule_debounced_search();

        assert!(
            !window.view.extensions_view.filtered_marketplace().is_empty(),
            "curated catalog should supply candidate rows that would otherwise be prefetched"
        );
        assert!(window.view.extensions_view.next_debounce_deadline().is_some());
        assert!(!window.poll_marketplace_jobs());
        assert_eq!(window.marketplace_jobs.active_icon_fetch_count(), 0);
        assert!(!window.marketplace_jobs.has_pending());
        assert!(!window.has_active_background_work());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
