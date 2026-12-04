//! Disk file watching and hot-reload hook for `settings.json`, `.code-workspace`,
//! and enterprise policy JSON files.

#![forbid(unsafe_code)]

use super::ConfigurationService;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::RwLock;
use rustcode_base::disposable::Disposable;
use rustcode_base::event::Emitter;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Configuration layer targeted by a watched file on disk.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WatchedConfigTarget {
    User,
    Workspace,
    CodeWorkspace,
    WorkspaceFolder(PathBuf),
    Policy,
}

/// Event emitted whenever a watched configuration file is reloaded from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigReloadEvent {
    pub target: WatchedConfigTarget,
    pub path: PathBuf,
    pub succeeded: bool,
    pub error: Option<String>,
}

type ReloadHook = Arc<dyn Fn(&ConfigReloadEvent) + Send + Sync>;

/// Watches one or more configuration files on disk (including atomic rename writes via
/// parent-directory watching), debounces rapid edits, reloads them into [`ConfigurationService`],
/// and fires hot-reload callbacks.
pub struct ConfigurationFileWatcher {
    watcher: Option<RecommendedWatcher>,
    watched_files: Arc<RwLock<HashMap<PathBuf, WatchedConfigTarget>>>,
    watched_dirs: HashSet<PathBuf>,
    reload_hook: Arc<RwLock<Option<ReloadHook>>>,
    stop_flag: Arc<AtomicBool>,
    pub on_did_reload: Emitter<ConfigReloadEvent>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl ConfigurationFileWatcher {
    /// Create a hot-reload file watcher linked to `config` with the given debounce duration.
    pub fn new(config: ConfigurationService, debounce: Duration) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let watcher = RecommendedWatcher::new(
            move |res| {
                let _ = tx.send(res);
            },
            notify::Config::default(),
        )
        .map_err(|e| format!("Failed to create configuration file watcher: {e}"))?;

        let watched_files: Arc<RwLock<HashMap<PathBuf, WatchedConfigTarget>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let reload_hook: Arc<RwLock<Option<ReloadHook>>> = Arc::new(RwLock::new(None));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let on_did_reload = Emitter::new();

        let files_bg = Arc::clone(&watched_files);
        let hook_bg = Arc::clone(&reload_hook);
        let stop_bg = Arc::clone(&stop_flag);
        let emitter_bg = on_did_reload.clone();

        let worker = std::thread::Builder::new()
            .name("rustcode-config-watcher".to_string())
            .spawn(move || {
                let mut pending: HashMap<PathBuf, (WatchedConfigTarget, Instant)> = HashMap::new();
                let poll_tick = debounce.min(Duration::from_millis(25)).max(Duration::from_millis(5));

                loop {
                    if stop_bg.load(Ordering::SeqCst) {
                        break;
                    }
                    match rx.recv_timeout(poll_tick) {
                        Ok(Ok(event)) => {
                            if !matches!(
                                event.kind,
                                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                            ) {
                                continue;
                            }
                            let registered = files_bg.read();
                            for ev_path in event.paths {
                                for (target_path, target_kind) in registered.iter() {
                                    if crate::fs::paths_equivalent(&ev_path, target_path) {
                                        pending.insert(
                                            target_path.clone(),
                                            (target_kind.clone(), Instant::now()),
                                        );
                                    }
                                }
                            }
                        }
                        Ok(Err(_)) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }

                    let now = Instant::now();
                    let ready: Vec<(PathBuf, WatchedConfigTarget)> = pending
                        .iter()
                        .filter(|(_, (_, ts))| now.duration_since(*ts) >= debounce)
                        .map(|(path, (target, _))| (path.clone(), target.clone()))
                        .collect();

                    for (path, target) in ready {
                        pending.remove(&path);
                        let reload_res = reload_target_from_disk(&config, &path, &target);
                        let ev = match reload_res {
                            Ok(()) => ConfigReloadEvent {
                                target,
                                path,
                                succeeded: true,
                                error: None,
                            },
                            Err(err) => ConfigReloadEvent {
                                target,
                                path,
                                succeeded: false,
                                error: Some(err),
                            },
                        };
                        emitter_bg.fire(ev.clone());
                        if let Some(ref hook) = *hook_bg.read() {
                            hook(&ev);
                        }
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn configuration watcher thread: {e}"))?;

        Ok(Self {
            watcher: Some(watcher),
            watched_files,
            watched_dirs: HashSet::new(),
            reload_hook,
            stop_flag,
            on_did_reload,
            worker: Some(worker),
        })
    }

    /// Install a hot-reload callback invoked whenever a watched config file reloads.
    pub fn set_reload_hook<F>(&self, callback: F)
    where
        F: Fn(&ConfigReloadEvent) + Send + Sync + 'static,
    {
        *self.reload_hook.write() = Some(Arc::new(callback));
    }

    /// Watch `path` on disk and reload it into `target` whenever it changes.
    /// Watches the parent directory non-recursively so atomic temp-file + rename writes
    /// are detected reliably across platforms.
    pub fn watch_file(&mut self, path: &Path, target: WatchedConfigTarget) -> Result<(), String> {
        let canonical_parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();

        if !canonical_parent.exists() {
            std::fs::create_dir_all(&canonical_parent).map_err(|e| {
                format!(
                    "Failed to create config watch directory '{}': {e}",
                    canonical_parent.display()
                )
            })?;
        }

        if !self
            .watched_dirs
            .iter()
            .any(|d| crate::fs::paths_equivalent(d, &canonical_parent))
        {
            if let Some(ref mut w) = self.watcher {
                w.watch(&canonical_parent, RecursiveMode::NonRecursive)
                    .map_err(|e| {
                        format!(
                            "Failed to watch config directory '{}': {e}",
                            canonical_parent.display()
                        )
                    })?;
            }
            self.watched_dirs.insert(canonical_parent);
        }

        self.watched_files.write().insert(path.to_path_buf(), target);
        Ok(())
    }

    /// Stop watching a specific configuration file.
    pub fn unwatch_file(&mut self, path: &Path) {
        self.watched_files
            .write()
            .retain(|p, _| !crate::fs::paths_equivalent(p, path));
    }
}

fn reload_target_from_disk(
    config: &ConfigurationService,
    path: &Path,
    target: &WatchedConfigTarget,
) -> Result<(), String> {
    match target {
        WatchedConfigTarget::User => {
            if !config.load_user_settings_from_disk(path)? {
                config.load_user_settings("{}")?;
            }
            Ok(())
        }
        WatchedConfigTarget::Workspace => {
            if !config.load_workspace_settings_from_disk(path)? {
                config.load_workspace_settings("{}")?;
            }
            Ok(())
        }
        WatchedConfigTarget::CodeWorkspace => {
            if path.is_file() {
                config.load_code_workspace_from_disk(path)?;
            }
            Ok(())
        }
        WatchedConfigTarget::WorkspaceFolder(folder) => {
            match std::fs::read_to_string(path) {
                Ok(content) => config.load_folder_settings(folder, &content),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    config.remove_folder_settings(folder);
                    Ok(())
                }
                Err(err) => Err(format!(
                    "Failed to read folder settings '{}': {}",
                    path.display(),
                    err
                )),
            }
        }
        WatchedConfigTarget::Policy => {
            if !config.load_policy_from_disk(path)? {
                config.clear_policy_settings();
            }
            Ok(())
        }
    }
}

impl Disposable for ConfigurationFileWatcher {
    fn dispose(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.watcher.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ConfigurationFileWatcher {
    fn drop(&mut self) {
        self.dispose();
    }
}
