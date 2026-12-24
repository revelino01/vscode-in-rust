//! RustCode application service container and GPUI window bootstrap.

pub mod cli;
pub mod crash_recovery;
pub mod migration;
#[cfg(feature = "desktop")]
pub mod desktop;
pub mod multi_window;
pub mod native_menu;
pub mod remote;
pub mod runtime;
pub mod test_driver;
pub mod updater;

use parking_lot::Mutex;
use rustcode_base::context_key::ContextKeyService;
use rustcode_base::disposable::DisposableStore;
use rustcode_ext_host::{
    ExtWorkspaceFolder, ExtensionLoader, LanguageFeatureBridge, ProviderRegistry, RpcBridge,
};
use rustcode_platform::{
    CommandRegistry, ConfigurationService, FileSystemService, KeybindingService, Localizer,
    ThemeService,
};
use rustcode_protocols::lsp::LspClientManager;
use rustcode_workbench::layout::{LayoutHandle, SharedWorkbenchLayout};
use rustcode_workbench::window::WindowCommandSink;
pub use rustcode_workbench::WorkbenchWindow;
use rustcode_workbench::FileExplorer;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

pub struct RustCodeContext {
    pub config: ConfigurationService,
    pub commands: CommandRegistry,
    pub keybindings: KeybindingService,
    pub context_keys: ContextKeyService,
    pub theme: ThemeService,
    pub layout: SharedWorkbenchLayout,
    pub explorer: FileExplorer,
    pub ext_loader: ExtensionLoader,
    pub language_configs: rustcode_editor::LanguageConfigurationRegistry,
    pub snippets: rustcode_editor::SnippetRegistry,
    pub context_menus: rustcode_workbench::context_menu::ContextMenuRegistry,
    pub profile_manager: Arc<Mutex<rustcode_platform::profiles::ProfileManager>>,
    pub json_validation: rustcode_ext_host::manifest::JsonValidationRegistry,
    pub problem_matchers: rustcode_ext_host::tasks::ProblemMatcherRegistry,
    pub recommended_extensions: Vec<String>,
    pub extension_installer: Option<Arc<rustcode_ext_host::marketplace::ExtensionInstaller>>,
    pub background_marketplace: bool,
    pub file_system: Arc<FileSystemService>,
    pub language_bridge: Arc<LanguageFeatureBridge>,
    pub localizer: Localizer,
    pub disposables: Arc<Mutex<DisposableStore>>,
    window_sinks: Arc<Mutex<Vec<Weak<WindowCommandSink>>>>,
    active_window_sink: Arc<Mutex<Option<Weak<WindowCommandSink>>>>,
    /// Tracks whether `self.language_bridge` has already been claimed by the primary window;
    /// subsequent windows automatically receive their own isolated `LanguageFeatureBridge`.
    primary_bridge_claimed: Arc<AtomicBool>,
    /// Shared live `ExtensionLoader` attached by `bootstrap_app` so secondary windows see
    /// hot-installed extensions and share the same manifest index while keeping isolated hosts.
    shared_ext_loader: Arc<parking_lot::RwLock<Option<Arc<parking_lot::RwLock<ExtensionLoader>>>>>,
    /// Environment configuration propagated to isolated per-window bridges created after bootstrap.
    window_bridge_env: Arc<Mutex<Option<WindowBridgeEnv>>>,
}

#[derive(Clone)]
struct WindowBridgeEnv {
    app_paths: rustcode_platform::os_ux::AppPaths,
    storage_backend: Arc<dyn rustcode_platform::storage::StorageBackend>,
    clipboard_backend: Arc<dyn rustcode_platform::os_ux::ClipboardBackend>,
    use_os_backends: bool,
}

impl Default for RustCodeContext {
    fn default() -> Self {
        Self::new()
    }
}

fn dispatch_to_sinks(
    sinks: &Arc<Mutex<Vec<Weak<WindowCommandSink>>>>,
    active_sink: &Arc<Mutex<Option<Weak<WindowCommandSink>>>>,
    cmd_id: &str,
    mut f: impl FnMut(&WindowCommandSink),
) {
    let active: Vec<Arc<WindowCommandSink>> = {
        let mut guard = sinks.lock();
        guard.retain(|w| w.strong_count() > 0);
        guard.iter().filter_map(Weak::upgrade).collect()
    };
    // When a window executes a command directly through `execute_command_from_dispatch`,
    // its sink has `suppress_command == Some(cmd_id)` and that window immediately applies
    // `handle_builtin_command_effects` itself. Never broadcast the command to other windows.
    let invoked_by_window = active.iter().any(|sink| {
        sink.suppress_command
            .lock()
            .as_deref()
            .is_some_and(|s| s == cmd_id)
    });
    if invoked_by_window {
        return;
    }

    // Direct/programmatic/extension `commands.execute`: target ONLY the currently active
    // window sink (falling back to the most recently created live window).
    let target = {
        let mut guard = active_sink.lock();
        match guard.as_ref().and_then(Weak::upgrade) {
            Some(sink) => Some(sink),
            None => {
                *guard = None;
                active.last().cloned()
            }
        }
    };
    if let Some(sink) = target {
        f(&sink);
    }
}

impl RustCodeContext {
    pub fn new() -> Self {
        let config = ConfigurationService::new();
        let commands = CommandRegistry::new();
        let keybindings = KeybindingService::new();
        // VS Code's Windows and Linux defaults differ (e.g. Go Back, Format Document).
        #[cfg(windows)]
        let base_keymap = include_str!("../../../resources/default-keymaps/windows.json");
        #[cfg(not(windows))]
        let base_keymap = include_str!("../../../resources/default-keymaps/linux.json");
        let _ = keybindings.load_keybindings_json(base_keymap);
        // macOS adds VS Code's Cmd-based defaults on top of the Ctrl chords, so both work.
        #[cfg(target_os = "macos")]
        let _ = keybindings.load_keybindings_json(include_str!(
            "../../../resources/default-keymaps/macos.json"
        ));
        let context_keys = ContextKeyService::new();
        let theme = ThemeService::new();
        let layout = SharedWorkbenchLayout::new();
        let explorer = FileExplorer::new();
        let ext_loader = ExtensionLoader::new();
        let language_configs = rustcode_editor::LanguageConfigurationRegistry::new();
        let snippets = rustcode_editor::SnippetRegistry::with_builtins();
        let context_menus = rustcode_workbench::context_menu::ContextMenuRegistry::new();
        let profile_manager = Arc::new(Mutex::new(
            rustcode_platform::profiles::ProfileManager::new(
                rustcode_platform::AppPaths::default().profiles_dir(),
            ),
        ));
        let json_validation = rustcode_ext_host::manifest::JsonValidationRegistry::new();
        let problem_matchers = rustcode_ext_host::tasks::ProblemMatcherRegistry::new();
        let recommended_extensions = Vec::new();
        let file_system = Arc::new(FileSystemService::new());
        let language_bridge = Arc::new(
            LanguageFeatureBridge::new(
                Arc::new(ProviderRegistry::new()),
                Arc::new(RpcBridge::new()),
                Arc::new(LspClientManager::new()),
            )
            .with_configuration_service(config.clone())
            .with_command_registry(commands.clone())
            .with_file_system_service(Arc::clone(&file_system))
            .with_os_env_backends(),
        );
        let localizer = Localizer::default();
        let disposables = Arc::new(Mutex::new(DisposableStore::new()));
        let window_sinks = Arc::new(Mutex::new(Vec::new()));
        let active_window_sink = Arc::new(Mutex::new(None));

        let ctx = Self {
            config,
            commands,
            keybindings,
            context_keys,
            theme,
            layout,
            explorer,
            ext_loader,
            language_configs,
            snippets,
            context_menus,
            profile_manager,
            json_validation,
            problem_matchers,
            recommended_extensions,
            extension_installer: None,
            background_marketplace: false,
            file_system,
            language_bridge,
            localizer,
            disposables,
            window_sinks,
            active_window_sink,
            primary_bridge_claimed: Arc::new(AtomicBool::new(false)),
            shared_ext_loader: Arc::new(parking_lot::RwLock::new(None)),
            window_bridge_env: Arc::new(Mutex::new(None)),
        };
        ctx.register_builtin_commands();
        ctx
    }

    /// Share the live `ExtensionLoader` with newly constructed per-window bridges.
    pub fn set_shared_extension_loader(
        &self,
        loader: Arc<parking_lot::RwLock<ExtensionLoader>>,
    ) {
        *self.shared_ext_loader.write() = Some(loader);
    }

    /// Record bootstrap OS/storage/clipboard settings so secondary windows automatically receive
    /// isolated storage roots, SQLite Memento persistence, OS keyring secrets, and interactive
    /// `await_responses` handling on their own `LanguageFeatureBridge`.
    pub fn configure_window_bridge_env(
        &self,
        app_paths: rustcode_platform::os_ux::AppPaths,
        storage_backend: Arc<dyn rustcode_platform::storage::StorageBackend>,
        clipboard_backend: Arc<dyn rustcode_platform::os_ux::ClipboardBackend>,
        use_os_backends: bool,
    ) {
        *self.window_bridge_env.lock() = Some(WindowBridgeEnv {
            app_paths,
            storage_backend,
            clipboard_backend,
            use_os_backends,
        });
    }

    /// Construct a fresh, window-isolated `LanguageFeatureBridge` with its own `RpcBridge`,
    /// `ProviderRegistry`, `LspClientManager`, and extension-host managers.
    pub fn build_isolated_language_bridge(&self) -> Arc<LanguageFeatureBridge> {
        let bridge = Arc::new(
            LanguageFeatureBridge::new(
                Arc::new(ProviderRegistry::new()),
                Arc::new(RpcBridge::new()),
                Arc::new(LspClientManager::new()),
            )
            .with_configuration_service(self.config.clone())
            .with_command_registry(self.commands.clone())
            .with_file_system_service(Arc::clone(&self.file_system))
            .with_os_env_backends(),
        );
        // Each isolated window gets its own `ExtensionLoader` clone with clean `is_activated = false`
        // flags so activation in Window A never prevents activation in Window B's own extension host.
        let mut isolated_loader = if let Some(shared_loader) = self.shared_ext_loader.read().clone()
        {
            shared_loader.read().clone()
        } else {
            self.ext_loader.clone()
        };
        let loaded_ids: Vec<String> = isolated_loader
            .loaded_extensions()
            .iter()
            .map(|e| e.id())
            .collect();
        for id in loaded_ids {
            isolated_loader.deactivate(&id);
        }
        bridge.set_extension_loader(Arc::new(parking_lot::RwLock::new(isolated_loader)));
        if let Some(env) = self.window_bridge_env.lock().clone() {
            crate::runtime::configure_window_ext_host_bridge(
                &bridge,
                &env.app_paths,
                None,
                &env.storage_backend,
                &env.clipboard_backend,
                env.use_os_backends,
            );
        }
        bridge
    }

    /// Record which window should receive direct/programmatic `CommandRegistry::execute`
    /// invocations (e.g. from extensions or IPC) without leaking to unfocused windows.
    pub fn set_active_window_sink(&self, sink: &Arc<WindowCommandSink>) {
        *self.active_window_sink.lock() = Some(Arc::downgrade(sink));
    }

    /// Mark `window` as the active window target for `CommandRegistry::execute`.
    pub fn set_active_window(&self, window: &WorkbenchWindow) {
        self.set_active_window_sink(&window.command_sink);
    }

    fn register_queue_command(
        &self,
        store: &mut DisposableStore,
        cmd_id: &'static str,
        payload: serde_json::Value,
    ) {
        let sinks = Arc::clone(&self.window_sinks);
        let active_sink = Arc::clone(&self.active_window_sink);
        store.add_boxed(self.commands.register(cmd_id, move |_| {
            dispatch_to_sinks(&sinks, &active_sink, cmd_id, |s| {
                s.pending_commands.lock().push(cmd_id.to_string());
            });
            Ok(payload.clone())
        }));
    }

    fn register_sidebar_view_command(
        &self,
        store: &mut DisposableStore,
        app_layout: &LayoutHandle,
        cmd_id: &'static str,
        view_id: &'static str,
        payload: serde_json::Value,
    ) {
        let sinks = Arc::clone(&self.window_sinks);
        let active_sink = Arc::clone(&self.active_window_sink);
        let layout_handle = app_layout.clone();
        store.add_boxed(self.commands.register(cmd_id, move |_| {
            layout_handle.update(|l| {
                l.active_sidebar_view = view_id.to_string();
                l.sidebar_visible = true;
            });
            dispatch_to_sinks(&sinks, &active_sink, cmd_id, |s| {
                s.layout.update(|l| {
                    l.active_sidebar_view = view_id.to_string();
                    l.sidebar_visible = true;
                });
                s.pending_commands.lock().push(cmd_id.to_string());
            });
            Ok(payload.clone())
        }));
    }

    fn register_builtin_commands(&self) {
        let mut store = self.disposables.lock();
        let app_layout = self.layout.handle();

        for cmd_id in [
            "workbench.action.toggleSidebar",
            "workbench.action.toggleSidebarVisibility",
        ] {
            let sinks = Arc::clone(&self.window_sinks);
            let active_sink = Arc::clone(&self.active_window_sink);
            let layout_handle = app_layout.clone();
            store.add_boxed(self.commands.register(cmd_id, move |_| {
                layout_handle.update(|l| l.toggle_sidebar());
                dispatch_to_sinks(&sinks, &active_sink, cmd_id, |s| {
                    s.layout.update(|l| l.toggle_sidebar());
                });
                Ok(json!({ "toggled": true }))
            }));
        }

        {
            let sinks = Arc::clone(&self.window_sinks);
            let active_sink = Arc::clone(&self.active_window_sink);
            let layout_handle = app_layout.clone();
            store.add_boxed(self.commands.register("workbench.action.focusSideBar", move |_| {
                layout_handle.update(|l| l.sidebar_visible = true);
                dispatch_to_sinks(&sinks, &active_sink, "workbench.action.focusSideBar", |s| {
                    s.layout.update(|l| l.sidebar_visible = true);
                    s.pending_commands
                        .lock()
                        .push("workbench.action.focusSideBar".to_string());
                });
                Ok(json!({ "focused": "sidebar" }))
            }));
        }

        {
            let sinks = Arc::clone(&self.window_sinks);
            let active_sink = Arc::clone(&self.active_window_sink);
            let layout_handle = app_layout.clone();
            store.add_boxed(self.commands.register("workbench.action.togglePanel", move |_| {
                layout_handle.update(|l| l.toggle_panel());
                dispatch_to_sinks(&sinks, &active_sink, "workbench.action.togglePanel", |s| {
                    s.layout.update(|l| l.toggle_panel());
                });
                Ok(json!({ "panel_toggled": true }))
            }));
        }

        {
            let sinks = Arc::clone(&self.window_sinks);
            let active_sink = Arc::clone(&self.active_window_sink);
            let layout_handle = app_layout.clone();
            store.add_boxed(self.commands.register("workbench.action.problems.focus", move |_| {
                layout_handle.update(|l| {
                    l.panel_visible = true;
                    l.set_panel_tab("problems");
                });
                dispatch_to_sinks(&sinks, &active_sink, "workbench.action.problems.focus", |s| {
                    s.layout.update(|l| {
                        l.panel_visible = true;
                        l.set_panel_tab("problems");
                    });
                    s.pending_commands
                        .lock()
                        .push("workbench.action.problems.focus".to_string());
                });
                Ok(json!({ "focused": "problems" }))
            }));
        }

        {
            let sinks = Arc::clone(&self.window_sinks);
            let active_sink = Arc::clone(&self.active_window_sink);
            let layout_handle = app_layout.clone();
            store.add_boxed(
                self.commands
                    .register("workbench.action.terminal.toggleTerminal", move |_| {
                        layout_handle.update(|l| {
                            if l.panel_visible && l.active_panel_tab == "terminal" {
                                l.panel_visible = false;
                            } else {
                                l.set_panel_tab("terminal");
                            }
                        });
                        dispatch_to_sinks(
                            &sinks,
                            &active_sink,
                            "workbench.action.terminal.toggleTerminal",
                            |s| {
                                let opened = s.layout.update(|l| {
                                    if l.panel_visible && l.active_panel_tab == "terminal" {
                                        l.panel_visible = false;
                                        false
                                    } else {
                                        l.set_panel_tab("terminal");
                                        true
                                    }
                                });
                                if opened {
                                    s.pending_commands
                                        .lock()
                                        .push("workbench.action.terminal.focus".to_string());
                                }
                            },
                        );
                        Ok(json!({ "terminal_toggled": true }))
                    }),
            );
        }

        self.register_queue_command(
            &mut store,
            "workbench.action.terminal.new",
            json!({ "terminal": "created" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.terminal.split",
            json!({ "terminal": "split" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.terminal.kill",
            json!({ "terminal": "killed" }),
        );
        {
            let sinks = Arc::clone(&self.window_sinks);
            let active_sink = Arc::clone(&self.active_window_sink);
            let layout_handle = app_layout.clone();
            store.add_boxed(
                self.commands
                    .register("workbench.action.terminal.focus", move |_| {
                        layout_handle.update(|l| l.set_panel_tab("terminal"));
                        dispatch_to_sinks(
                            &sinks,
                            &active_sink,
                            "workbench.action.terminal.focus",
                            |s| {
                                s.layout.update(|l| l.set_panel_tab("terminal"));
                                s.pending_commands
                                    .lock()
                                    .push("workbench.action.terminal.focus".to_string());
                            },
                        );
                        Ok(json!({ "focused": "terminal" }))
                    }),
            );
        }

        {
            let sinks = Arc::clone(&self.window_sinks);
            let active_sink = Arc::clone(&self.active_window_sink);
            let layout_handle = app_layout.clone();
            store.add_boxed(
                self.commands
                    .register("workbench.action.output.toggleOutput", move |_| {
                        layout_handle.update(|l| {
                            if l.panel_visible && l.active_panel_tab == "output" {
                                l.panel_visible = false;
                            } else {
                                l.set_panel_tab("output");
                            }
                        });
                        dispatch_to_sinks(
                            &sinks,
                            &active_sink,
                            "workbench.action.output.toggleOutput",
                            |s| {
                                s.layout.update(|l| {
                                    if l.panel_visible && l.active_panel_tab == "output" {
                                        l.panel_visible = false;
                                    } else {
                                        l.set_panel_tab("output");
                                    }
                                });
                            },
                        );
                        Ok(json!({ "output_toggled": true }))
                    }),
            );
        }

        self.register_queue_command(
            &mut store,
            "workbench.action.output.clearOutput",
            json!({ "output_cleared": true }),
        );

        {
            let sinks = Arc::clone(&self.window_sinks);
            let active_sink = Arc::clone(&self.active_window_sink);
            store.add_boxed(self.commands.register("workbench.action.openSettings", move |_| {
                dispatch_to_sinks(&sinks, &active_sink, "workbench.action.openSettings", |s| {
                    s.pending_settings_open.store(true, Ordering::SeqCst);
                    s.pending_commands
                        .lock()
                        .push("workbench.action.openSettings".to_string());
                });
                Ok(json!({ "opened": "settings.json" }))
            }));
        }

        self.register_queue_command(
            &mut store,
            "workbench.action.files.save",
            json!({ "saved": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.files.saveAs",
            json!({ "saved": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.files.newUntitledFile",
            json!({ "untitled": "created" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.files.revert",
            json!({ "reverted": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.closeActiveEditor",
            json!({ "closed": true }),
        );
        self.register_queue_command(&mut store, "undo", json!({ "undone": true }));
        self.register_queue_command(&mut store, "redo", json!({ "redone": true }));
        self.register_queue_command(
            &mut store,
            "workbench.action.showCommands",
            json!({ "palette": "opened" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.quickOpen",
            json!({ "quickOpen": "opened" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.showAllSymbols",
            json!({ "symbols": "opened" }),
        );
        self.register_queue_command(&mut store, "actions.find", json!({ "find": true }));
        self.register_queue_command(
            &mut store,
            "editor.action.startFindReplaceAction",
            json!({ "findReplace": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.gotoLine",
            json!({ "gotoLine": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.gotoSymbol",
            json!({ "gotoSymbol": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.triggerSuggest",
            json!({ "suggest": "triggered" }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.insertCursorAbove",
            json!({ "cursor": "above" }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.insertCursorBelow",
            json!({ "cursor": "below" }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.addSelectionToNextFindMatch",
            json!({ "nextFindMatch": true }),
        );
        self.register_queue_command(&mut store, "editor.fold", json!({ "folded": true }));
        self.register_queue_command(&mut store, "editor.unfold", json!({ "unfolded": true }));
        self.register_queue_command(&mut store, "editor.foldAll", json!({ "foldedAll": true }));
        self.register_queue_command(
            &mut store,
            "editor.unfoldAll",
            json!({ "unfoldedAll": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.formatDocument",
            json!({ "formatted": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.quickFix",
            json!({ "quickFix": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.files.newUntitledNotebook",
            json!({ "notebook": "created" }),
        );
        self.register_queue_command(
            &mut store,
            "notebook.execute",
            json!({ "notebookExecuted": true }),
        );
        self.register_queue_command(
            &mut store,
            "notebook.cell.execute",
            json!({ "cellExecuted": true }),
        );

        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.view.explorer",
            "workbench.view.explorer",
            json!({ "view": "explorer" }),
        );
        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.view.search",
            "search",
            json!({ "view": "search" }),
        );
        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.action.findInFiles",
            "search",
            json!({ "view": "search" }),
        );
        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.action.replaceInFiles",
            "search",
            json!({ "view": "search", "replace": true }),
        );
        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.view.scm",
            "scm",
            json!({ "view": "scm" }),
        );
        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.view.debug",
            "debug",
            json!({ "view": "debug" }),
        );
        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.view.extensions",
            "extensions",
            json!({ "view": "extensions" }),
        );
        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.extensions.action.showInstalledExtensions",
            "extensions",
            json!({ "view": "extensions", "filter": "installed" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.extensions.action.installVSIX",
            json!({ "installVsix": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.extensions.action.checkForUpdates",
            json!({ "checkForUpdates": true }),
        );
        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.extensions.action.showRecommendedExtensions",
            "extensions",
            json!({ "view": "extensions", "filter": "recommended" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.showRuntimeExtensions",
            json!({ "showRuntimeExtensions": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.restartExtensionHost",
            json!({ "restartExtensionHost": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.profiles.actions.exportProfile",
            json!({ "exportProfile": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.profiles.actions.switchProfile",
            json!({ "switchProfile": true }),
        );
        self.register_sidebar_view_command(
            &mut store,
            &app_layout,
            "workbench.view.testing",
            "workbench.view.testing",
            json!({ "view": "testing" }),
        );

        self.register_queue_command(
            &mut store,
            "workbench.action.splitEditor",
            json!({ "split": "horizontal" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.splitEditorDown",
            json!({ "split": "vertical" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.focusPreviousGroup",
            json!({ "focus": "previousGroup" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.focusNextGroup",
            json!({ "focus": "nextGroup" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.focusFirstEditorGroup",
            json!({ "focus": "firstGroup" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.focusSecondEditorGroup",
            json!({ "focus": "secondGroup" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.closeEditorsInGroup",
            json!({ "closedGroupEditors": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.triggerParameterHints",
            json!({ "signatureHelp": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.referenceSearch.trigger",
            json!({ "peekReferences": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.goToImplementation",
            json!({ "goToImplementation": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.goToTypeDefinition",
            json!({ "goToTypeDefinition": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.rename",
            json!({ "rename": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.showCallHierarchy",
            json!({ "callHierarchy": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.showTypeHierarchy",
            json!({ "typeHierarchy": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.undoWorkspaceEdit",
            json!({ "undoWorkspaceEdit": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.newWindow",
            json!({ "newWindow": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.quit",
            json!({ "quit": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.toggleFullScreen",
            json!({ "toggleFullScreen": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.closeOtherEditors",
            json!({ "closeOtherEditors": true }),
        );
        self.register_queue_command(
            &mut store,
            "editor.action.accessibilityHelp",
            json!({ "accessibilityHelp": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.toggleHighContrast",
            json!({ "toggleHighContrast": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.configureLocale",
            json!({ "configureLocale": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.trust.manage",
            json!({ "trustManage": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.trust.grant",
            json!({ "trustGrant": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.trust.revoke",
            json!({ "trustRevoke": true }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.importVSCodeSettings",
            json!({ "importVSCode": true }),
        );
        for cmd_id in [
            "editor.action.deleteLines",
            "editor.action.selectHighlights",
            "editor.action.smartSelect.expand",
            "editor.action.smartSelect.shrink",
            "cursorUndo",
            "editor.action.indentLines",
            "editor.action.outdentLines",
            "editor.action.marker.next",
            "editor.action.marker.prev",
            "editor.action.marker.nextInFiles",
            "editor.action.marker.prevInFiles",
            "workbench.action.navigateBack",
            "workbench.action.navigateForward",
            "workbench.action.reopenClosedEditor",
            "workbench.action.nextEditor",
            "workbench.action.previousEditor",
            "workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup",
            "workbench.action.openRecent",
            "workbench.action.selectTheme",
            "workbench.action.openGlobalKeybindings",
            "workbench.action.showWelcomePage",
            "search.action.openInEditor",
            "workbench.action.selectIconTheme",
            "workbench.action.debug.start",
            "workbench.action.debug.stop",
            // M1.3: previously unregistered handled commands (18 remaining; replaceInFiles above)
            "editor.action.commentLine",
            "editor.action.revealDefinition",
            "explorer.delete",
            "explorer.newFile",
            "explorer.newFolder",
            "explorer.rename",
            "explorer.view.toggleFolders",
            "explorer.view.toggleOpenEditors",
            "explorer.view.toggleTimeline",
            "workbench.action.closeUnmodifiedEditors",
            "workbench.action.configureEditors",
            "workbench.action.files.openFile",
            "workbench.action.files.openFolder",
            "workbench.action.openFile",
            "workbench.action.openFolder",
            "workbench.action.quickOpenWithModes",
            "workbench.action.saveAs",
            "workbench.action.toggleEnablePreview",
            // M1.3: newly handled Title Bar / native menu / canonical VS Code commands
            "editor.action.undo",
            "editor.action.redo",
            "editor.action.copyLinesDownAction",
            "editor.action.copyLinesUpAction",
            "editor.action.moveLinesUpAction",
            "editor.action.moveLinesDownAction",
            "editor.action.goToReferences",
            "editor.action.addCommentLine",
            "editor.action.removeCommentLine",
            "editor.action.peekDefinition",
            "workbench.action.debug.continue",
            "debug.continue",
            "workbench.action.debug.stepOver",
            "debug.stepOver",
            "workbench.action.debug.stepInto",
            "debug.stepInto",
            "workbench.action.debug.stepOut",
            "debug.stepOut",
            "workbench.action.debug.pause",
            "debug.pause",
            "workbench.action.debug.restart",
            "debug.restart",
            "renameFile",
            "deleteFile",
        ] {
            self.register_queue_command(&mut store, cmd_id, json!({ "command": cmd_id }));
        }
        for (cmd_id, payload) in [
            ("editor.action.toggleWordWrap", json!({ "toggleWordWrap": true })),
            ("editor.action.toggleMinimap", json!({ "toggleMinimap": true })),
            ("workbench.action.closeAllEditors", json!({ "closeAllEditors": true })),
        ] {
            self.register_queue_command(&mut store, cmd_id, payload);
        }
        for (cmd_id, payload) in [
            ("update.checkForUpdate", json!({ "updateCheck": true })),
            ("update.restartToUpdate", json!({ "updateRestart": true })),
            ("update.showReleaseNotes", json!({ "updateReleaseNotes": true })),
        ] {
            self.register_queue_command(&mut store, cmd_id, payload);
        }

        for (cmd_id, _title) in rustcode_workbench::remote::REMOTE_COMMANDS {
            self.register_queue_command(&mut store, cmd_id, json!({ "remoteCommand": cmd_id }));
        }

        for (cmd_id, key) in [
            ("workbench.action.tasks.runTask", "runTask"),
            ("workbench.action.tasks.build", "buildTask"),
            ("workbench.action.tasks.test", "testTask"),
            ("workbench.action.tasks.terminate", "terminateTask"),
            ("workbench.action.tasks.restartTask", "restartTask"),
            ("workbench.action.tasks.reRunTask", "reRunTask"),
            ("workbench.action.tasks.configureTaskRunner", "configureTaskRunner"),
            ("workbench.action.tasks.configureDefaultBuildTask", "configureDefaultBuildTask"),
            ("git.init", "gitInit"),
            ("git.refresh", "gitRefresh"),
            ("git.checkout", "gitCheckout"),
            ("git.branch", "gitBranch"),
            ("git.deleteBranch", "gitDeleteBranch"),
            ("git.createTag", "gitCreateTag"),
            ("git.deleteTag", "gitDeleteTag"),
            ("git.stash", "gitStash"),
            ("git.stashIncludeUntracked", "gitStashIncludeUntracked"),
            ("git.stashPop", "gitStashPop"),
            ("git.stashApply", "gitStashApply"),
            ("git.stashDrop", "gitStashDrop"),
            ("git.toggleInlineBlame", "gitToggleInlineBlame"),
            ("merge-conflict.accept.current", "mergeAcceptCurrent"),
            ("merge-conflict.accept.incoming", "mergeAcceptIncoming"),
            ("merge-conflict.accept.both", "mergeAcceptBoth"),
            ("merge-conflict.accept.all-current", "mergeAcceptAllCurrent"),
            ("merge-conflict.accept.all-incoming", "mergeAcceptAllIncoming"),
            ("merge-conflict.next", "mergeNextConflict"),
            ("merge-conflict.previous", "mergePrevConflict"),
            ("merge-conflict.compare", "mergeCompare"),
            ("merge.openMergeEditor", "openMergeEditor"),
            ("mergeEditor.acceptMerge", "acceptMerge"),
        ] {
            self.register_queue_command(&mut store, cmd_id, json!({ key: true }));
        }

        let register_layout_cmd = |store: &mut DisposableStore,
                                 cmd_id: &'static str,
                                 mutator: fn(&mut rustcode_workbench::layout::WorkbenchLayout),
                                 payload: serde_json::Value| {
            let sinks = Arc::clone(&self.window_sinks);
            let active_sink = Arc::clone(&self.active_window_sink);
            let layout_handle = app_layout.clone();
            store.add_boxed(self.commands.register(cmd_id, move |_| {
                layout_handle.update(mutator);
                dispatch_to_sinks(&sinks, &active_sink, cmd_id, |s| {
                    s.layout.update(mutator);
                });
                Ok(payload.clone())
            }));
        };
        register_layout_cmd(
            &mut store,
            "workbench.action.toggleAuxiliaryBar",
            |l| l.toggle_secondary_sidebar(),
            json!({ "auxiliaryBarToggled": true }),
        );
        register_layout_cmd(
            &mut store,
            "workbench.action.positionPanelBottom",
            |l| l.set_panel_position(rustcode_workbench::layout::PanelPosition::Bottom),
            json!({ "panelPosition": "bottom" }),
        );
        register_layout_cmd(
            &mut store,
            "workbench.action.positionPanelLeft",
            |l| l.set_panel_position(rustcode_workbench::layout::PanelPosition::Left),
            json!({ "panelPosition": "left" }),
        );
        register_layout_cmd(
            &mut store,
            "workbench.action.positionPanelRight",
            |l| l.set_panel_position(rustcode_workbench::layout::PanelPosition::Right),
            json!({ "panelPosition": "right" }),
        );
        self.register_queue_command(
            &mut store,
            "workbench.action.toggleZenMode",
            json!({ "zenModeToggled": true }),
        );
        register_layout_cmd(
            &mut store,
            "workbench.action.zoomIn",
            |l| l.zoom_in(),
            json!({ "zoomIn": true }),
        );
        register_layout_cmd(
            &mut store,
            "workbench.action.zoomOut",
            |l| l.zoom_out(),
            json!({ "zoomOut": true }),
        );
        register_layout_cmd(
            &mut store,
            "workbench.action.zoomReset",
            |l| l.zoom_reset(),
            json!({ "zoomReset": true }),
        );
        register_layout_cmd(
            &mut store,
            "workbench.action.toggleMenuBar",
            |l| l.toggle_title_bar(),
            json!({ "menuBarToggled": true }),
        );

        // Register ALL Phase 4–6 commands exposed by WorkbenchWindow so every command is
        // live in RustCodeContext's CommandRegistry (keybindings, palette, menus, extensions).
        for cmd_id in WorkbenchWindow::all_phase4_to_6_command_ids() {
            if !self.commands.has_command(cmd_id) {
                self.register_queue_command(&mut store, cmd_id, json!({ "command": cmd_id }));
            }
        }
    }

    /// Instantiate a GPUI WorkbenchWindow host wired to this service container.
    ///
    /// The primary window claims `self.language_bridge`; any additional window receives its own
    /// isolated `LanguageFeatureBridge` so separate desktop windows never share a single Node
    /// extension host or cross-contaminate RPC/provider state.
    pub fn create_window(&self) -> WorkbenchWindow {
        let bridge = if !self.primary_bridge_claimed.swap(true, Ordering::SeqCst) {
            Arc::clone(&self.language_bridge)
        } else {
            self.build_isolated_language_bridge()
        };
        self.create_window_with_bridge(bridge)
    }

    /// Instantiate a WorkbenchWindow guaranteed to have a brand-new isolated
    /// `LanguageFeatureBridge` (used for secondary desktop windows).
    pub fn create_isolated_window(&self) -> WorkbenchWindow {
        let bridge = self.build_isolated_language_bridge();
        self.create_window_with_bridge(bridge)
    }

    fn create_window_with_bridge(&self, bridge: Arc<LanguageFeatureBridge>) -> WorkbenchWindow {
        if let Some(shared_loader) = self.shared_ext_loader.read().clone() {
            bridge.env_manager.hydrate_from_loader(&shared_loader.read());
        } else {
            bridge.env_manager.hydrate_from_loader(&self.ext_loader);
        }

        let folders: Vec<ExtWorkspaceFolder> = self
            .explorer
            .roots
            .iter()
            .enumerate()
            .map(|(idx, root)| ExtWorkspaceFolder::from_path(idx, &root.path))
            .collect();
        if !folders.is_empty() && bridge.workspace_folders().is_empty() {
            bridge.set_workspace_folders(folders);
        }

        let mut window = WorkbenchWindow::new(
            self.theme.clone(),
            self.keybindings.clone(),
            self.commands.clone(),
            self.context_keys.clone(),
        )
        .with_config(self.config.clone())
        .with_file_system(Arc::clone(&self.file_system))
        .with_language_bridge(Arc::clone(&bridge))
        .with_localizer(self.localizer.clone());

        window.view.editor_area.language_configs = self.language_configs.clone();
        window.view.editor_area.snippet_registry = self.snippets.clone();
        window.view.context_menu_registry = self.context_menus.clone();
        window.profile_manager = self.profile_manager.lock().clone();
        window.json_validation = self.json_validation.clone();
        window.problem_matchers = self.problem_matchers.clone();
        if !self.recommended_extensions.is_empty() {
            window
                .view
                .extensions_view
                .set_recommended_extensions(self.recommended_extensions.clone());
        }
        if let Some(installer) = &self.extension_installer {
            window
                .view
                .extensions_view
                .set_installer(Arc::clone(installer));
        }
        if self.background_marketplace {
            window.set_background_marketplace(true);
        }

        // Apply ALL manifest contribution points live from ExtensionContributionRegistry
        // (grammars, keybindings, configuration/defaults, languages, debuggers, taskDefinitions,
        // problemMatchers/Patterns, authentication, jsonValidation, colors, semanticTokens,
        // breakpoints, notebooks, terminal.profiles, walkthroughs, resourceLabelFormatters,
        // commands, views/containers/welcome, customEditors, menus/submenus, themes).
        let shared_loader_opt = self.shared_ext_loader.read().clone();
        if let Some(shared_loader) = shared_loader_opt {
            let loader = shared_loader.read();
            let registry = loader.contribution_registry();
            window.apply_extension_contribution_registry(&registry);
            window.sync_extension_trust_state(&loader);
        } else {
            let registry = self.ext_loader.contribution_registry();
            window.apply_extension_contribution_registry(&registry);
            window.sync_extension_trust_state(&self.ext_loader);
        }

        let weak_sink = Arc::downgrade(&window.command_sink);
        self.window_sinks.lock().push(weak_sink.clone());
        *self.active_window_sink.lock() = Some(weak_sink);
        window
    }

    /// Return the number of active (undropped) window command sinks registered on this context.
    pub fn window_sink_count(&self) -> usize {
        self.window_sinks
            .lock()
            .iter()
            .filter(|sink| sink.strong_count() > 0)
            .count()
    }

    /// Return the number of context-level disposables currently retained.
    pub fn disposable_count(&self) -> usize {
        self.disposables.lock().item_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rustcode_bootstrap() {
        let app = RustCodeContext::new();
        assert!(app.commands.has_command("workbench.action.toggleSidebar"));
        assert!(app.commands.has_command("editor.action.triggerSuggest"));
        assert!(app.commands.has_command("editor.action.formatDocument"));
        assert!(app.commands.has_command("editor.action.quickFix"));
        assert!(app.commands.has_command("workbench.action.splitEditor"));
        assert!(app.commands.has_command("workbench.action.splitEditorDown"));
        assert!(app.commands.has_command("workbench.action.focusPreviousGroup"));
        assert!(app.commands.has_command("workbench.action.focusNextGroup"));
        assert!(app.commands.has_command("workbench.action.focusFirstEditorGroup"));
        assert!(app.commands.has_command("workbench.action.focusSecondEditorGroup"));
        assert!(app.commands.has_command("workbench.action.closeEditorsInGroup"));
        assert_eq!(app.config.get::<u32>("editor.fontSize"), Some(14));

        let initial_sinks = app.window_sink_count();
        assert_eq!(initial_sinks, 0);
        assert!(app.disposable_count() > 0);

        let window = app.create_window();
        assert_eq!(app.window_sink_count(), 1);
        assert!(window.view.layout.sidebar_visible);
        assert!(window.language_bridge.is_some());
        drop(window);
        assert_eq!(app.window_sink_count(), 0);
    }

    #[test]
    fn test_m1_3_commands_mutate_window_immediately_and_no_double_toggle() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{InputEvent, KeyCode, KeyEvent, MockRenderSurface, Rect};

        let app = RustCodeContext::new();
        for cmd in [
            "workbench.action.files.save",
            "workbench.view.testing",
            "actions.find",
            "editor.action.startFindReplaceAction",
            "workbench.action.gotoLine",
            "workbench.action.gotoSymbol",
            "undo",
            "redo",
            "workbench.action.quickOpen",
            "workbench.action.showAllSymbols",
            "workbench.action.findInFiles",
            "workbench.action.closeActiveEditor",
        ] {
            assert!(app.commands.has_command(cmd), "missing command: {cmd}");
        }

        let mut window = app.create_window();
        assert!(window.view.layout.sidebar_visible);
        assert!(!window.view.layout.panel_visible);

        // Immediate mutation via CommandRegistry::execute without render/dispatch_event
        app.commands
            .execute("workbench.action.toggleSidebar", None)
            .unwrap();
        assert!(!window.view.layout.sidebar_visible);

        app.commands
            .execute("workbench.action.togglePanel", None)
            .unwrap();
        assert!(window.view.layout.panel_visible);

        app.commands
            .execute("workbench.view.testing", None)
            .unwrap();
        assert!(window.view.layout.sidebar_visible);
        assert_eq!(
            window.view.layout.active_sidebar_view,
            "workbench.view.testing"
        );

        // openSettings via CommandRegistry::execute renders Settings without dispatch_event
        app.commands
            .execute("workbench.action.openSettings", None)
            .unwrap();
        let mut surface = MockRenderSurface::new(1024.0, 768.0);
        let scene = window.render(&mut surface);
        assert!(scene.contains_text("Settings"));

        // Ctrl+B via dispatch_event must toggle exactly once (no double-toggle)
        let before = window.view.layout.sidebar_visible;
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let ctrl_b = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('b'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        window.dispatch_event(&ctrl_b, bounds);
        assert_ne!(window.view.layout.sidebar_visible, before);
    }

    #[test]
    fn test_m4_create_window_wires_contributed_views() {
        use rustcode_platform::render::MockRenderSurface;

        let tmp = std::env::temp_dir().join(format!(
            "rustcode_app_m4_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ext_dir = tmp.join("ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            r#"{
                "name": "outline-demo",
                "publisher": "test",
                "version": "1.0.0",
                "contributes": {
                    "views": {
                        "explorer": [
                            { "id": "demoOutline", "name": "Demo Outline", "when": "hasOutline" }
                        ]
                    }
                }
            }"#,
        )
        .unwrap();

        let mut app = RustCodeContext::new();
        app.ext_loader.load_from_dir(&ext_dir).unwrap();
        let window = app.create_window();

        let mut surface = MockRenderSurface::new(1024.0, 768.0);
        assert!(!window.render(&mut surface).contains_text("Demo Outline"));

        app.context_keys.set_bool("hasOutline", true);
        assert!(window.render(&mut surface).contains_text("Demo Outline"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_m1_2_multi_window_command_dispatch_is_isolated_to_active_or_invoking_window() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{InputEvent, KeyCode, KeyEvent, Rect};

        let app = RustCodeContext::new();
        let mut win_a = app.create_window();
        let win_b = app.create_window();
        // Most recently created window (win_b) starts active; switch focus to win_a.
        app.set_active_window(&win_a);

        assert!(win_a.view.layout.sidebar_visible);
        assert!(win_b.view.layout.sidebar_visible);
        assert!(!win_a.view.layout.panel_visible);
        assert!(!win_b.view.layout.panel_visible);

        // 1. Direct `commands.execute` mutates ONLY the active window (win_a), NEVER win_b.
        app.commands
            .execute("workbench.action.togglePanel", None)
            .unwrap();
        assert!(win_a.view.layout.panel_visible);
        assert!(
            !win_b.view.layout.panel_visible,
            "unfocused window B must not receive commands executed for active window A"
        );

        // 2. Switching active window to win_b routes direct execution ONLY to win_b.
        app.set_active_window(&win_b);
        app.commands
            .execute("workbench.action.toggleSidebarVisibility", None)
            .unwrap();
        assert!(win_a.view.layout.sidebar_visible);
        assert!(!win_b.view.layout.sidebar_visible);

        // 3. Keybinding dispatch in win_a (`Ctrl+B` -> suppress_command on win_a) must NOT leak
        //    to win_b (even though win_b is marked active in RustCodeContext).
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let ctrl_b = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('b'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        let b_sidebar_before = win_b.view.layout.sidebar_visible;
        win_a.dispatch_event(&ctrl_b, bounds);
        assert!(!win_a.view.layout.sidebar_visible);
        assert_eq!(
            win_b.view.layout.sidebar_visible, b_sidebar_before,
            "keybinding command invoked in win_a must not leak to win_b"
        );
        assert!(
            win_b.command_sink.pending_commands.lock().is_empty(),
            "win_b must not receive queued commands from win_a"
        );

        // 4. Dropping the active window falls back cleanly to the remaining live window (win_a).
        drop(win_b);
        let a_panel_before = win_a.view.layout.panel_visible;
        app.commands
            .execute("workbench.action.togglePanel", None)
            .unwrap();
        assert_ne!(win_a.view.layout.panel_visible, a_panel_before);
    }

    #[test]
    fn test_m1_3_all_previously_unregistered_and_canonical_commands_registered() {
        let app = RustCodeContext::new();
        let required_commands = [
            // 19 previously unregistered handled commands
            "editor.action.commentLine",
            "editor.action.revealDefinition",
            "explorer.delete",
            "explorer.newFile",
            "explorer.newFolder",
            "explorer.rename",
            "explorer.view.toggleFolders",
            "explorer.view.toggleOpenEditors",
            "explorer.view.toggleTimeline",
            "workbench.action.closeUnmodifiedEditors",
            "workbench.action.configureEditors",
            "workbench.action.files.openFile",
            "workbench.action.files.openFolder",
            "workbench.action.openFile",
            "workbench.action.openFolder",
            "workbench.action.quickOpenWithModes",
            "workbench.action.replaceInFiles",
            "workbench.action.saveAs",
            "workbench.action.toggleEnablePreview",
            // Newly handled dead / canonical VS Code commands
            "editor.action.undo",
            "editor.action.redo",
            "editor.action.copyLinesDownAction",
            "editor.action.copyLinesUpAction",
            "editor.action.moveLinesUpAction",
            "editor.action.moveLinesDownAction",
            "editor.action.goToReferences",
            "editor.action.addCommentLine",
            "editor.action.removeCommentLine",
            "editor.action.peekDefinition",
            "workbench.action.debug.continue",
            "debug.continue",
            "workbench.action.debug.stepOver",
            "debug.stepOver",
            "workbench.action.debug.stepInto",
            "debug.stepInto",
            "workbench.action.debug.stepOut",
            "debug.stepOut",
            "workbench.action.debug.pause",
            "debug.pause",
            "workbench.action.debug.restart",
            "debug.restart",
            "workbench.action.toggleSidebarVisibility",
            "workbench.action.focusSideBar",
            "renameFile",
            "deleteFile",
            "editor.action.marker.nextInFiles",
            "editor.action.marker.prevInFiles",
        ];
        for cmd in required_commands {
            assert!(
                app.commands.has_command(cmd),
                "expected command '{cmd}' to be registered in CommandRegistry"
            );
        }
    }
}
