//! GPUI WorkbenchWindow host managing rendering surfaces, theme updates, and input routing.

#[path = "window_ext.rs"]
mod window_ext;

use crate::debug::{DebugToolbarAction, DebugViewAction};
#[cfg(test)]
use crate::editor_area::SplitDirection;
use crate::explorer::{ContributedViewDescriptor, ExplorerAction};
use crate::extensions_view::{
    parse_extension_detail_extended_message, parse_extension_detail_message,
    ExtensionDetailExtendedMessage, ExtensionDetailMessage, ExtensionsViewAction,
};
use crate::hierarchy::{HierarchyAction, HierarchyMode};
use crate::layout::LayoutHandle;
use crate::merge_editor::{
    resolve_all_conflicts_in_text, resolve_conflict_in_text, ConflictResolution,
    MergeEditorAction, MergeEditorModel, MergeEditorView,
};
use crate::notifications::{NotificationUiAction, PromptUiAction};
use crate::quickinput::{CommandPalette, CommandPaletteView, PaletteItem};
use crate::refactor_preview::{RefactorPreviewAction, WorkspaceEditUndoStack};
use crate::scm::ScmAction;
use crate::search::{
    collect_workspace_search_files, replace_in_file, replace_in_text_with_options,
    replace_in_workspace_with_options, replace_single_match_in_file, replace_single_match_in_text,
    ReplaceFileOutcome, SearchAction, SearchInputFocus, SearchJob, WorkspaceReplaceResult,
};
use crate::statusbar::{StatusBarAlignment, StatusBarItem};
use crate::tasks::{
    default_tasks_json_template, load_tasks_json, TaskOutputEvent, TaskRevealKind, TaskRunner,
    TaskVariableContext,
};
use crate::terminal_panel::TerminalAction;
use crate::testing::TestingAction;
use crate::titlebar::{TitleBarAction, TitleBarStyle};
use crate::trust_ui::TrustManagerAction;
use crate::workbench_view::{FocusedRegion, WorkbenchAction, WorkbenchView};
use parking_lot::Mutex;
use rustcode_base::context_key::ContextKeyService;
use rustcode_base::disposable::DisposableStore;
use rustcode_editor::{
    parse_merge_conflicts, CompletionItem, CompletionItemKind as EditorCompletionKind,
    EditorAction, EditorCodeLens, EditorDocumentLink, EditorInlayHint, LspHoverInfo, PeekKind,
    PeekLocationItem, Position, Range, RangeEdit, SemanticTokenSpan, SignatureEntry,
    SignatureParamInfo, TextDocument, TextEncoding, WordWrapMode, EndOfLine,
};
use rustcode_ext_host::manifest::{
    CustomEditorContribution, JsonValidationRegistry, LoadedExtension, ViewContribution,
    ViewWelcomeContribution,
};
use rustcode_ext_host::marketplace::{
    ExtensionInstaller, WorkspaceExtensionsRecommendations,
};
use rustcode_ext_host::output::OutputChannelEvent;
use rustcode_ext_host::provider::{LanguageFeatureBridge, ProviderType};
use rustcode_ext_host::tasks::ProblemMatcherRegistry;
use rustcode_ext_host::terminal::{ExtTerminalEvent, ExtTerminalLifecycleEvent};
use rustcode_ext_host::webview::{CustomEditorEvent, WebviewEvent, WebviewOptions};
use rustcode_platform::accessibility::{
    AccessibilityAction, AccessibilitySignal, AccessibilitySignalService, AccessibilitySupport,
    AccessibilityTree, AccessibleViewContent, AccessibleViewKind, AccessibleViewState,
    ExtendedAccessibilityAction, RecordingSignalSink, ScreenReaderModeController,
};
use rustcode_platform::backups::{BackupEntry, BackupService, HotExitMode};
use rustcode_platform::commands::CommandRegistry;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::fs::FileSystemService;
use rustcode_platform::keybindings::KeybindingService;
use rustcode_platform::os_ux::{
    AppPaths, ClipboardBackend, FileDialogBackend, FileDialogOptions, InMemoryClipboardBackend,
    MockFileDialogBackend,
};
use rustcode_platform::profiles::ProfileManager;
use rustcode_platform::render::{
    default_monospace_font_family, default_ui_font_family, headless_text_measurer,
    parse_font_ligatures_value, parse_font_weight_value, set_active_product_icon_theme,
    EventResult, FileIcons, FontLigatures, FontMetrics, IconThemeRenderer, InputEvent, Rect,
    RenderSurface, Scene, SharedTextMeasurer, Size, View, WorkbenchThemeStyles,
    EDITOR_FONT_SIZE_DEFAULT, UI_FONT_SIZE_DEFAULT,
};
use rustcode_platform::storage::{
    InMemoryStorageBackend, MementoScope, StorageBackend, WORKBENCH_LAYOUT_MEMENTO_EXT,
};
use rustcode_platform::theme::ThemeService;
use rustcode_platform::trust::{
    WorkspaceTrustBannerMode, WorkspaceTrustService, BANNER_RESTRICTED_MODE_DISMISSED_KEY,
};
use rustcode_platform::{write_argv_locale, Localizer};
use rustcode_protocols::dap::{
    DapClient, DapError, DapMessage, InitializeRequestArguments, LaunchRequestKind,
    LaunchVariableContext, Scope, StackFrame, StoppedEventBody, Thread, Variable,
};
use rustcode_protocols::lsp::{
    CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, CodeAction,
    CodeActionContext, CodeLens, CompletionItemKind as LspCompletionKind, DecodedSemanticToken,
    DocumentLink, FormattingOptions, Hover, InlayHint, InlayHintKind, LspCompletionItem,
    LspDiagnostic, LspLocation, LspPosition, LspRange, LspTextEdit, ParameterLabel,
    SignatureHelp, TypeHierarchyItem, WorkspaceEdit,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Default)]
pub struct WindowCommandSink {
    pub layout: LayoutHandle,
    pub pending_commands: Mutex<Vec<String>>,
    pub pending_settings_open: Arc<AtomicBool>,
    pub suppress_command: Mutex<Option<String>>,
}

struct SuppressCommandGuard<'a> {
    slot: &'a Mutex<Option<String>>,
}

impl Drop for SuppressCommandGuard<'_> {
    fn drop(&mut self) {
        *self.slot.lock() = None;
    }
}

enum PendingLspResult {
    /// A navigation request found nothing; show `message` at `position` in `uri`.
    NoResult {
        uri: String,
        position: Position,
        message: String,
    },
    Hover {
        uri: String,
        position: Position,
        hover: Option<Hover>,
    },
    Definition {
        locations: Vec<LspLocation>,
    },
    DefinitionAside {
        locations: Vec<LspLocation>,
    },
    Completions {
        uri: String,
        position: Position,
        trigger_char: Option<char>,
        items: Vec<LspCompletionItem>,
    },
    Formatting {
        uri: String,
        edits: Vec<LspTextEdit>,
        save_after: bool,
    },
    /// Format Document found no formatter for this language.
    NoFormatter {
        language_id: String,
    },
    SignatureHelp {
        uri: String,
        position: Position,
        help: Option<SignatureHelp>,
    },
    PeekLocations {
        uri: String,
        anchor_line: usize,
        kind: PeekKind,
        title: String,
        locations: Vec<LspLocation>,
    },
    PeekDefinition {
        uri: String,
        anchor_line: usize,
        locations: Vec<LspLocation>,
    },
    CodeActions {
        uri: String,
        actions: Vec<CodeAction>,
    },
    FilteredCodeActions {
        uri: String,
        kind_prefix: String,
        auto_apply_first: bool,
        empty_message: &'static str,
        actions: Vec<CodeAction>,
    },
    PrepareRename {
        uri: String,
        position: Position,
        prepared: rustcode_ext_host::provider::RenamePreparation,
    },
    RenameEdit {
        new_name: String,
        preview: bool,
        edit: Option<WorkspaceEdit>,
    },
    SemanticTokens {
        uri: String,
        tokens: Vec<DecodedSemanticToken>,
    },
    InlayHints {
        uri: String,
        hints: Vec<InlayHint>,
    },
    CodeLenses {
        uri: String,
        lenses: Vec<CodeLens>,
    },
    DocumentLinks {
        uri: String,
        links: Vec<DocumentLink>,
    },
    CallHierarchy {
        mode: HierarchyMode,
        root: Option<CallHierarchyItem>,
        incoming: Vec<CallHierarchyIncomingCall>,
        outgoing: Vec<CallHierarchyOutgoingCall>,
    },
    TypeHierarchy {
        mode: HierarchyMode,
        root: Option<TypeHierarchyItem>,
        relatives: Vec<TypeHierarchyItem>,
    },
}

struct PendingDapSnapshot {
    threads: Vec<Thread>,
    frames: Vec<StackFrame>,
    scopes: Vec<Scope>,
    variables: Vec<(u32, Vec<Variable>)>,
    stopped_thread_id: Option<i64>,
}

mod close_editors;
mod breakpoint_store;
mod commands;
mod debug_setup;
mod git_jobs;
mod marketplace_jobs;
mod menu_commands;
mod notebooks;
mod open_with;
mod palette_history;
mod parity_commands;
mod phase4_editor;
mod phase5_workbench;
mod phase6_dev_git;
mod remote_views;
mod save_encoding;
pub(crate) mod tasks_testing;
pub(crate) mod terminal_wiring;
pub(crate) mod webviews;
pub use menu_commands::NewWindowRequest;
pub use notebooks::{NotebookRun, PendingNotebookDebugCell};
pub use tasks_testing::DispatchedTestRequest;
pub use terminal_wiring::{
    editor_uri_for_terminal, is_default_command_to_skip_shell, terminal_id_from_editor_uri,
    DEFAULT_COMMANDS_TO_SKIP_SHELL, TERMINAL_EDITOR_URI_PREFIX,
};
use marketplace_jobs::MarketplaceJobs;
use crate::notifications::{CONFIRM_DIALOG_PREFIX, TRUST_PROMPT_ID};
use close_editors::{PendingCloses, SaveAllPrompt};
use git_jobs::{
    disk_stamp, load_blame, probe_workspace_git, refresh_repo_status, take_finished, BlameKey,
    CachedFileBlame, GitJob, GitJobs, GitStatusRefreshOutcome,
};

/// The button of the startup trust prompt that grants trust.
const TRUST_YES: &str = "Yes, I trust the authors";
const UNTRUSTED_FILE_PROMPT_ID: &str = "builtin:untrustedExternalFilePrompt";
const UNTRUSTED_FILE_OPEN: &str = "Open";
const UNTRUSTED_FILE_RESTRICTED: &str = "Open in Restricted Mode";

/// Default workspace storage key for folderless (empty) windows, matching `rustcode-app`.
const DEFAULT_EMPTY_WORKSPACE_STORAGE_KEY: &str = "__default_empty_workspace__";

/// Print UI-thread steps long enough to be felt, so a stall can be traced from the console.
pub fn report_slow(step: &str, started: std::time::Instant) {
    let millis = started.elapsed().as_millis();
    if millis >= 100 {
        eprintln!("slow: {step} took {millis} ms");
    }
}

pub struct WorkbenchWindow {
    pub view: WorkbenchView,
    pub config: ConfigurationService,
    pub theme: ThemeService,
    pub keybindings: KeybindingService,
    pub commands: CommandRegistry,
    pub context_keys: ContextKeyService,
    pub font_metrics: FontMetrics,
    pub ui_font_metrics: FontMetrics,
    pub terminal_font_metrics: FontMetrics,
    text_measurer: SharedTextMeasurer,
    synced_config_revision: u64,
    last_synced_zoom_config: f32,
    pub file_system: Arc<FileSystemService>,
    pub clipboard_backend: Arc<dyn ClipboardBackend>,
    pub file_dialog_backend: Arc<dyn FileDialogBackend>,
    pub storage_backend: Arc<dyn StorageBackend>,
    pub language_bridge: Option<Arc<LanguageFeatureBridge>>,
    pub dap_client: Option<Arc<DapClient>>,
    pub command_sink: Arc<WindowCommandSink>,
    pub pending_code_actions: Vec<CodeAction>,
    pub extension_disposables: HashMap<String, DisposableStore>,
    pub custom_editor_contributions: Vec<CustomEditorContribution>,
    pub registered_view_contributions: HashMap<String, Vec<ViewContribution>>,
    pub registered_view_welcome: Vec<ViewWelcomeContribution>,
    pub profile_manager: ProfileManager,
    navigation: crate::navigation::NavigationHistory,
    /// `settings.json` written by theme pickers; `None` keeps changes in memory.
    user_settings_path: Option<PathBuf>,
    /// `keybindings.json` written by the keyboard shortcuts list.
    user_keybindings_path: Option<PathBuf>,
    pending_keybinding_command: Option<String>,
    /// Set by F5; the runtime loop starts the debug session (it is async).
    pub pending_debug_start: bool,
    /// When set alongside `pending_debug_start`, launch with DAP `"noDebug": true` (`Ctrl+F5`).
    pub pending_debug_no_debug: bool,
    /// Configuration chosen in `Select debugger` (F5 with no launch.json entry); started once
    /// instead of a launch.json entry and not written to disk.
    pub pending_dynamic_debug_config: Option<rustcode_protocols::dap::LaunchConfiguration>,
    /// Workspace storage key and last saved breakpoints snapshot (`breakpoint_store`).
    persisted_breakpoints: Option<(String, serde_json::Value)>,
    /// Accessibility mode toggled by `editor.action.toggleTabFocusMode` (`Ctrl+M`).
    pub tab_focus_mode: bool,
    /// Most recent editor edit position for `workbench.action.navigateToLastEditLocation`.
    last_edit_location: Option<crate::navigation::NavLocation>,
    /// True when the MRU editor picker (`RECENT_EDITORS_PICK`) was opened/cycled with `Ctrl` held
    /// so releasing `Ctrl` automatically accepts the highlighted editor (VS Code quick-navigate).
    editor_picker_quick_navigate: bool,
    /// Right-clicked tab target captured during `ContextMenuCommand` dispatch.
    active_tab_context_target: Option<crate::context_menu::TabContextTarget>,
    /// Right-clicked resource path captured during `ContextMenuCommand` dispatch.
    active_context_path: Option<PathBuf>,
    /// Active context menu location id during `ContextMenuCommand` dispatch.
    active_context_menu_location: Option<String>,
    /// True while `workbench.action.closeFolder` is waiting on the unsaved-editors confirmation.
    pending_close_folder: bool,
    /// Captured SCM context target waiting on user confirmation for `git.cleanAll`.
    pending_git_clean_all_target: Option<Option<crate::scm::ScmContextHit>>,
    notebook_runs: notebooks::NotebookRunState,
    remote_views: remote_views::RemoteViewState,
    pub json_validation: JsonValidationRegistry,
    pub problem_matchers: ProblemMatcherRegistry,
    pub workspace_edit_undo: WorkspaceEditUndoStack,
    pub localizer: Localizer,
    pub argv_path: Option<PathBuf>,
    synced_output_revision: u64,
    synced_terminal_revision: u64,
    synced_webview_revision: u64,
    synced_webview_view_revision: u64,
    synced_custom_editor_revision: u64,
    synced_status_bar_revision: AtomicU64,
    render_status_bar_revision: AtomicU64,
    synced_window_revision: AtomicU64,
    render_window_revision: AtomicU64,
    synced_test_revision: AtomicU64,
    render_test_revision: AtomicU64,
    synced_tree_refresh_revision: AtomicU64,
    synced_scm_revision: u64,
    synced_debug_revision: u64,
    synced_task_revision: u64,
    synced_auth_revision: u64,
    synced_vfs_revision: u64,
    synced_comments_revision: u64,
    synced_ext_status_ids: HashSet<String>,
    synced_scm_status_ids: HashSet<String>,
    tracked_documents: HashMap<String, (String, u64)>,
    tracked_active_uri: Option<String>,
    ext_terminal_map: HashMap<String, String>,
    ext_task_exec_map: HashMap<String, String>,
    ext_task_exec_reverse: HashMap<String, String>,
    ext_task_custom_channels: HashMap<String, String>,
    pending_activation_events: Vec<String>,
    pending_deactivation_extension_ids: Vec<String>,
    pending_ext_debug_starts: Vec<rustcode_ext_host::debug::ExtDebugSessionState>,
    pending_ext_debug_stops: Vec<Option<String>>,
    synced_comment_threads: Vec<rustcode_ext_host::comments::CommentThreadState>,
    active_decoration_types: HashMap<String, serde_json::Value>,
    pending_editor_decorations: HashMap<String, HashMap<String, Vec<serde_json::Value>>>,
    readonly_vfs_uris: HashSet<String>,
    pub registered_textmate_grammars: HashMap<String, (PathBuf, Vec<String>)>,
    pub contributed_languages: Vec<rustcode_ext_host::manifest::LanguageContribution>,
    pub contributed_colors: HashMap<String, rustcode_ext_host::manifest::ColorContribution>,
    pub contributed_breakpoints_languages: HashSet<String>,
    pub contributed_notebooks: Vec<rustcode_ext_host::manifest::NotebookContribution>,
    pub contributed_notebook_renderers: Vec<rustcode_ext_host::manifest::NotebookRendererContribution>,
    pub contributed_notebook_preloads: Vec<rustcode_ext_host::manifest::NotebookPreloadContribution>,
    pub contributed_semantic_token_types: Vec<rustcode_ext_host::manifest::SemanticTokenTypeContribution>,
    pub contributed_semantic_token_modifiers: Vec<rustcode_ext_host::manifest::SemanticTokenModifierContribution>,
    pub contributed_semantic_token_scopes: Vec<rustcode_ext_host::manifest::SemanticTokenScopeContribution>,
    pub contributed_resource_label_formatters: Vec<rustcode_ext_host::manifest::ResourceLabelFormatterContribution>,
    pub contributed_command_meta: HashMap<String, rustcode_ext_host::manifest::ContributedCommand>,
    pub contributed_auth_providers: Vec<rustcode_ext_host::manifest::AuthenticationContribution>,
    pub contributed_problem_patterns: Vec<rustcode_ext_host::tasks::ProblemPattern>,
    pub contributed_keybinding_args: HashMap<String, serde_json::Value>,
    pub contributed_walkthroughs: Vec<crate::welcome::Walkthrough>,
    pub contributed_settings_items: Vec<crate::settings_ui::SettingsItem>,
    last_pushed_tab_groups_fingerprint: Option<String>,
    last_pushed_color_theme_kind: Option<u8>,
    last_pushed_window_focus: Option<(bool, bool)>,
    synced_diagnostics: HashMap<String, Vec<LspDiagnostic>>,
    lsp_spawn_attempted: HashSet<(String, PathBuf)>,
    pending_lsp_results: Arc<Mutex<Vec<PendingLspResult>>>,
    pending_dap_events: Arc<Mutex<Vec<DapMessage>>>,
    pending_dap_snapshots: Arc<Mutex<Vec<PendingDapSnapshot>>>,
    last_hover_request: Option<(String, Position)>,
    synced_debug_console_len: usize,
    last_synced_theme_key: Option<ThemeSyncKey>,
    pub task_runner: TaskRunner,
    pending_local_prompt: Option<PendingLocalPrompt>,
    /// Remote operations requested from the UI, drained by the app runtime.
    remote_requests: Vec<crate::remote::RemoteRequest>,
    /// Label of the active remote connection (e.g. `SSH: build-box`), set by the app.
    pub remote_label: Option<String>,
    blame_cache: HashMap<PathBuf, CachedFileBlame>,
    last_blame_cursor_line: Option<(String, usize)>,
    last_timeline_file: Option<PathBuf>,
    last_blame_disk_check: Option<(PathBuf, std::time::Instant, u64)>,
    git_jobs: GitJobs,
    /// Run `git` queries off the UI thread. The desktop app sets this; without a tick loop
    /// to collect the answers they run inline.
    pub background_git: bool,
    /// Active background workspace search job (cancelled automatically when superseded).
    search_job: Option<SearchJob>,
    /// Optional override for running workspace search off the UI thread; defaults to `background_git`.
    pub background_search: Option<bool>,
    /// Optional override for spawning real OS PTYs on terminal creation; defaults to `background_git`
    /// so desktop windows automatically spawn real PTYs while headless unit tests stay deterministic.
    pty_enabled_override: Option<bool>,
    marketplace_jobs: MarketplaceJobs,
    /// Run Marketplace searches, detail fetches, and VSIX installs off the UI thread.
    pub background_marketplace: bool,
    pending_installed_extensions: Vec<LoadedExtension>,
    /// Optional wake callback notified by background worker threads (Search, Git, Marketplace)
    /// so the desktop event loop wakes immediately upon job completion without polling.
    wake_callback: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Ask before closing an editor with unsaved changes. The desktop app sets this;
    /// headless runs have nobody to answer.
    pub confirm_dirty_close: bool,
    pending_closes: PendingCloses,
    save_all_prompt: Option<SaveAllPrompt>,
    /// Quit was confirmed in a prompt and has to be carried out again.
    pub pending_quit_request: bool,
    pub pending_open_folder_request: Option<PathBuf>,
    /// When each dirty notebook was last backed up, and at which revision.
    notebook_backed_up_at: Mutex<HashMap<String, (std::time::Instant, u64)>>,
    last_git_head_oid: Option<String>,
    pub inline_blame_enabled: bool,
    inline_blame_override: Option<bool>,
    pub blame_statusbar_enabled: bool,
    pub pending_new_window_request: bool,
    /// New windows to open on a workspace or with a profile (File > Duplicate Workspace,
    /// File > New Window with Profile).
    pub pending_new_window_requests: Vec<NewWindowRequest>,
    pub pending_window_close_request: bool,
    pub pending_window_minimize_request: bool,
    pub pending_window_maximize_toggle_request: bool,
    pub pending_window_fullscreen_toggle_request: bool,
    pub pending_window_drag_request: bool,
    pub is_fullscreen: bool,
    pub manage_title_bar_from_config: bool,
    last_title_bar_style: TitleBarStyle,
    pub os_is_dark: Option<bool>,
    pub pending_ext_host_restart_request: bool,
    /// `update.*` commands for the app-level updater (drained by `RuntimeLoop`).
    pub pending_update_requests: Vec<String>,
    /// VS Code import steps (`prompt`, `importAll`, `importSettings`, `dryRun`), drained by
    /// `RuntimeLoop`.
    pub pending_migration_requests: Vec<String>,
    pub trust_service: WorkspaceTrustService,
    pub remote_trust_uris: Vec<String>,
    pending_trust_action: Option<PendingTrustAction>,
    pub backup_service: Arc<BackupService>,
    pub last_crash_report_path: Option<PathBuf>,
    cached_theme_styles: Mutex<Option<(String, rustcode_platform::ThemeKind, u64, WorkbenchThemeStyles)>>,
    last_config_sync_fingerprint: Option<ConfigSyncFingerprint>,
    last_focus_context_key: Option<(FocusedRegion, bool, String, bool, bool)>,
    clipboard_wired_keys: HashSet<(usize, String)>,
    /// Disposables keeping built-in Phase 4/5/6 command registrations alive.
    #[allow(dead_code)]
    builtin_command_disposables: DisposableStore,
    /// Phase 4: Live AutoSave service (defaults to `files.autoSave = "off"`).
    pub auto_save: rustcode_editor::AutoSaveService,
    /// Files whose "can't be stored in this encoding" prompt was cancelled, so a failing
    /// auto-save does not ask again until the next save by hand.
    unencodable_save_declined: HashSet<String>,
    /// Paths of recently closed documents for `take_closed_document_paths()`.
    closed_document_paths: Vec<PathBuf>,
    /// Phase 4: Cross-file workspace undo/redo transaction stack.
    pub workspace_undo_stack: rustcode_editor::WorkspaceUndoStack,
    /// Mapping from editable diff tab URI -> backing disk path for save & hunk stage/revert.
    diff_backing_paths: HashMap<String, PathBuf>,
    /// Cached built-in `LanguageConfigurationRegistry` (avoid rebuilding per `open_file()`).
    builtin_language_configs: rustcode_editor::LanguageConfigurationRegistry,
    /// Phase 5: Floating / Auxiliary editor window manager.
    pub auxiliary_windows: crate::layout::AuxiliaryWindowManager,
    /// Phase 5: Unsaved/untitled text snapshots preserved when detaching an editor to an auxiliary window.
    auxiliary_editor_snapshots: HashMap<String, phase5_workbench::AuxiliaryEditorSnapshot>,
    /// Phase 5: `(uri, doc_version_id, lang_id, buf_len)` cache for `sync_active_editor_outline()`.
    outline_sync_cache: Option<(String, u64, String, usize)>,
    /// Phase 5: Double-`Esc` tracker to exit Zen Mode.
    zen_esc_tracker: crate::layout::ZenModeEscTracker,
    /// Saved Do-Not-Disturb notification state prior to entering Zen Mode.
    zen_prev_dnd: Option<bool>,
    /// Phase 5: Live disk hot-reload watcher for `settings.json` / `keybindings.json`.
    config_file_watcher: Option<rustcode_platform::configuration::watcher::ConfigurationFileWatcher>,
    /// Optional physical hardware scan code (e.g. `"KeyZ"`) attached by `dispatch_event_with_scan_code`.
    pending_hardware_scan_code: Option<String>,
    /// Phase 6: Offline built-in language intelligence service (TS/JS, HTML, CSS, JSON, Markdown, Emmet).
    pub builtin_languages: Arc<rustcode_protocols::lsp::BuiltinLanguageService>,
    /// Tracks LSP `LspClient` pointer identities that have had Server->Client handlers installed.
    wired_lsp_clients: HashSet<usize>,
    /// Phase 6: Server->Client LSP callback event queue drained on the UI thread.
    pending_lsp_server_events: Arc<Mutex<Vec<phase6_dev_git::PendingLspServerEvent>>>,
    /// Cached workspace symbols returned by LSP `workspace/symbol` for Quick Open `#`.
    cached_lsp_workspace_symbols: Vec<rustcode_protocols::lsp::SymbolInformation>,
    /// Phase 6: Async DAP evaluation / disassembly / memory / completion results.
    pending_dap_async_results: Arc<Mutex<Vec<phase6_dev_git::PendingDapAsyncResult>>>,
    /// Pending DAP launch waiting on interactive `${input:...}` QuickInput prompts.
    pending_dap_input_launch: Option<phase6_dev_git::PendingDapInputLaunch>,
    /// `postDebugTask` label queued to run when the active debug session terminates.
    active_post_debug_task: Option<String>,
    /// Pending Git network operation waiting on interactive `GIT_ASKPASS` credentials.
    pending_git_credential_op: Option<phase6_dev_git::PendingGitCredentialOp>,
    /// Session-cached Git `GIT_ASKPASS` credentials (memory-only).
    cached_git_askpass: Option<rustcode_protocols::git::GitAskPassCredentials>,
    /// Whether a Git sync/push/pull/fetch operation is currently running.
    git_sync_in_progress: bool,
    /// Phase 6: Cache key `(uri, frame_id, stop_line, vars_fingerprint, doc_version_key)` for inline debug values.
    inline_debug_values_cache: Option<(String, Option<u32>, u32, u64, u64)>,
    /// Phase 6: Editor URIs currently carrying `"debug.inlineValues"` decorations so they clear cleanly on resume/stop.
    inline_debug_value_uris: HashSet<String>,
    /// Live native child WebView Z-order occlusion coordinator.
    pub webview_occlusion: crate::webview::OverlayOcclusionCoordinator,
    terminal_wiring: terminal_wiring::TerminalWiringState,
    tasks_testing: tasks_testing::TasksTestingState,
    webview_wiring: webviews::WebviewWiringState,
    /// Per-window profile globalState snapshot mirrored across full profile switches.
    pub profile_global_state: std::collections::BTreeMap<String, serde_json::Value>,
    /// Stable window identifier used for per-window profile associations.
    pub window_profile_key: String,
    /// User-level task definitions loaded from `User/tasks.json` or active profile `tasks.json`.
    pub user_tasks: Vec<serde_json::Value>,
    /// Queued user answers (`Some(text)` or `None` for cancel) to `remote_explorer.pending_ssh_prompt`.
    pending_ssh_auth_responses: Vec<Option<String>>,
    /// Screen-reader Accessible View (`Alt+F2`) state exposed in `accessibility_tree`.
    pub accessible_view: AccessibleViewState,
    /// Live screen-reader mode controller (`editor.accessibilitySupport` + OS probe + AccessKit).
    pub screen_reader_mode: ScreenReaderModeController,
    /// Audio cues & accessibility announcement signal service.
    pub accessibility_signals: AccessibilitySignalService,
    /// Recording sink backing `accessibility_signals` for live status/inspection.
    pub accessibility_signal_sink: Arc<RecordingSignalSink>,
    /// Files outside the trusted workspace requesting a new restricted window (`untrustedFiles == "newWindow"`).
    pub pending_restricted_file_opens: Vec<PathBuf>,
    /// A file outside the trusted workspace waiting on the untrusted-files dialog.
    pending_untrusted_file_open: Option<(PathBuf, bool)>,
    /// Keep an empty (folderless) window in Restricted Mode even when `security.workspace.trust.emptyWindow` is `true`
    /// (used for windows spawned via `untrustedFiles == "newWindow"` so opening the untrusted file does not loop).
    pub force_restricted_empty_window: bool,
    /// Normalized workspace key last synced for Restricted Mode banner visibility/dismissal.
    trust_banner_workspace_key: Option<String>,
    /// Whether the Restricted Mode banner was dismissed during the current session for the active workspace.
    trust_banner_session_dismissed: bool,
    /// Last synced `security.workspace.trust.banner` mode (detects runtime setting changes).
    trust_banner_prev_mode: WorkspaceTrustBannerMode,
    /// Last value of `view.trust_banner_dismissed` written by `recompute_trust_banner_state`.
    last_synced_view_banner_dismissed: bool,
}

type ConfigSyncFingerprint = (u64, usize, Option<String>, Option<bool>, bool, bool, String);

#[derive(Debug, Clone)]
enum PendingTrustAction {
    RunTask(String),
    RunBuildTask,
    RunTestTask,
    RunDebugSession(Option<usize>),
    ReopenInContainer(PathBuf),
}

/// `(workbench.colorTheme, window.autoDetectHighContrast, preferred HC theme,
/// preferred HC light theme, window.autoDetectColorScheme, preferred dark, preferred light,
/// workbench.iconTheme, workbench.productIconTheme, tokenColorCustomizations, semanticTokenColorCustomizations)`
type ThemeSyncKey = (
    Option<String>,
    Option<bool>,
    Option<String>,
    Option<String>,
    Option<bool>,
    Option<String>,
    Option<String>,
    Option<serde_json::Value>,
    Option<String>,
    Option<serde_json::Value>,
    Option<serde_json::Value>,
);

/// Context values substituted into VS Code `window.title` templates.
#[derive(Debug, Clone, Default)]
pub struct WindowTitleContext<'a> {
    pub active_editor_short: &'a str,
    pub active_editor_medium: &'a str,
    pub active_editor_long: &'a str,
    pub active_folder_short: &'a str,
    pub root_name: &'a str,
    pub root_path: &'a str,
    pub app_name: &'a str,
    pub remote_name: &'a str,
    pub dirty: bool,
}

/// Formats a VS Code `window.title` template with `window.titleSeparator` collapsing around empty variables.
pub fn format_window_title(template: &str, separator: &str, ctx: &WindowTitleContext<'_>) -> String {
    let tpl = if template.trim().is_empty() {
        "${activeEditorShort}${separator}${rootName}"
    } else {
        template
    };
    let has_dirty_var = tpl.contains("${dirty}");
    let dirty_marker = if ctx.dirty { "\u{25CF} " } else { "" };

    let substitute = |segment: &str| -> String {
        let mut s = segment
            .replace("${dirty}", dirty_marker)
            .replace("${activeEditorShort}", ctx.active_editor_short)
            .replace("${activeEditorMedium}", ctx.active_editor_medium)
            .replace("${activeEditorLong}", ctx.active_editor_long)
            .replace("${activeFolderShort}", ctx.active_folder_short)
            .replace("${activeFolderMedium}", ctx.root_path)
            .replace("${activeFolderLong}", ctx.root_path)
            .replace("${folderName}", ctx.active_folder_short)
            .replace("${folderPath}", ctx.root_path)
            .replace("${rootName}", ctx.root_name)
            .replace("${rootPath}", ctx.root_path)
            .replace("${appName}", ctx.app_name)
            .replace("${remoteName}", ctx.remote_name);
        while s.contains("  ") {
            s = s.replace("  ", " ");
        }
        s.trim().to_string()
    };

    let parts: Vec<String> = tpl
        .split("${separator}")
        .map(substitute)
        .filter(|part| !part.is_empty())
        .collect();

    let mut joined = parts.join(separator);
    if joined.is_empty() {
        joined = if ctx.app_name.trim().is_empty() {
            "RustCode".to_string()
        } else {
            ctx.app_name.to_string()
        };
        if ctx.dirty && !has_dirty_var {
            return format!("\u{25CF} {}", joined);
        }
        return joined;
    }
    if ctx.dirty && !has_dirty_var {
        format!("\u{25CF} {}", joined)
    } else {
        joined
    }
}

#[derive(Debug, Clone)]
enum PendingLocalPrompt {
    TaskRunPick,
    TaskBuildPick,
    TaskTestPick,
    TaskTerminatePick,
    TaskRestartPick,
    GitCheckoutPick,
    GitCreateBranchInput,
    GitDeleteBranchPick,
    GitCreateTagNameInput,
    GitCreateTagMessageInput { tag_name: String },
    GitDeleteTagPick,
    GitStashMessageInput { include_untracked: bool },
    GitStashPopPick,
    GitStashApplyPick,
    GitStashDropPick,
    RemoteMenuPick,
    RemoteSshHostPick,
    RemoteSshHostInput,
    RemoteWslDistroPick,
    RemoteComposePick,
    RemoteSshAuthHostKeyPick,
    RemoteSshAuthInput,
    RemoteContainerPick,
    RemoteTunnelInput,
    RemoteInstallVsixInput,
    ForwardPortInput,
    GitAskPassUsername,
    GitAskPassPassword { username: String },
    GitCloneUrlInput,
    GitAddRemoteNameInput,
    GitAddRemoteUrlInput { name: String },
    GitRemoveRemotePick,
    GitMergeBranchPick,
    GitRebaseBranchPick,
    GitCherryPickInput,
    GitRevertCommitInput,
    GitResetTargetInput,
    GitAddWorktreePathInput,
    DapInputValue { input_id: String },
    TaskInputString { input_id: String },
    TaskInputPick { input_id: String },
    SimpleBrowserUrlInput,
    DebugConditionalBreakpointInput { uri: String, line: u32 },
    DebugLogpointInput { uri: String, line: u32 },
    DebugFunctionBreakpointInput,
    DebugSetVariablePick,
    DebugSetVariableInput { variables_reference: u32, name: String },
    DebugAddWatchInput,
    DebugRemoveWatchPick,
    DebugSelectDebuggerPick { goal: debug_setup::DebugSetupGoal },
    DebugSelectConfigPick { goal: debug_setup::DebugSetupGoal },
    DebugConfigInput {
        goal: debug_setup::DebugSetupGoal,
        config: Vec<(String, serde_json::Value)>,
        remaining: Vec<crate::debug::debugger_pick::ConfigInput>,
    },
    TaskShowRunningPick,
    NewFileEntriesPick,
    UserDataSyncPick,
    EditSessionsPick,
    ManageTrustedDomainsPick,
    AddTrustedDomainInput,
    TerminalRenameInput { terminal_id: String },
}

impl Default for WorkbenchWindow {
    fn default() -> Self {
        let mut win = Self::new(
            ThemeService::new(),
            KeybindingService::new(),
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        win.last_synced_theme_key = None;
        win.sync_configuration();
        win
    }
}

impl WorkbenchWindow {
    pub fn new(
        theme: ThemeService,
        keybindings: KeybindingService,
        commands: CommandRegistry,
        context_keys: ContextKeyService,
    ) -> Self {
        let text_measurer = headless_text_measurer();
        let font_metrics = FontMetrics::default_monospace().with_measurer(text_measurer.clone());
        let ui_font_metrics = FontMetrics::default_ui().with_measurer(text_measurer.clone());
        let terminal_font_metrics =
            FontMetrics::default_monospace().with_measurer(text_measurer.clone());
        let mut view = WorkbenchView::new();
        let command_sink = Arc::new(WindowCommandSink {
            layout: view.layout.handle(),
            pending_commands: Mutex::new(Vec::new()),
            pending_settings_open: Arc::clone(&view.pending_settings_open),
            suppress_command: Mutex::new(None),
        });
        let config = ConfigurationService::new();
        // The first sync is skipped while the theme settings are still the defaults
        // (`initial_theme_key`), so the editor area has to start with that theme already.
        view.editor_area
            .set_theme_on_all_views(&theme.resolved_theme_for_config(&config));
        let initial_theme_key = Some((
            config.get::<String>("workbench.colorTheme"),
            config.get::<bool>("window.autoDetectHighContrast"),
            config.get::<String>("workbench.preferredHighContrastColorTheme"),
            config.get::<String>("workbench.preferredHighContrastLightColorTheme"),
            config.get::<bool>("window.autoDetectColorScheme"),
            config.get::<String>("workbench.preferredDarkColorTheme"),
            config.get::<String>("workbench.preferredLightColorTheme"),
            config.get_value("workbench.iconTheme"),
            config.get::<String>("workbench.productIconTheme"),
            config.get_value("editor.tokenColorCustomizations"),
            config.get_value("editor.semanticTokenColorCustomizations"),
        ));

        let localizer = view.localizer.clone();
        let mut win = Self {
            view,
            config,
            theme,
            keybindings,
            commands,
            context_keys,
            font_metrics,
            ui_font_metrics,
            terminal_font_metrics,
            text_measurer,
            synced_config_revision: 0,
            last_synced_zoom_config: 0.0,
            file_system: Arc::new(FileSystemService::new()),
            clipboard_backend: Arc::new(InMemoryClipboardBackend::new()),
            file_dialog_backend: Arc::new(MockFileDialogBackend::new()),
            storage_backend: Arc::new(InMemoryStorageBackend::new()),
            language_bridge: None,
            dap_client: None,
            command_sink,
            pending_code_actions: Vec::new(),
            extension_disposables: HashMap::new(),
            custom_editor_contributions: Vec::new(),
            registered_view_contributions: HashMap::new(),
            registered_view_welcome: Vec::new(),
            profile_manager: ProfileManager::new(AppPaths::default().profiles_dir()),
            navigation: Default::default(),
            user_settings_path: None,
            user_keybindings_path: None,
            pending_keybinding_command: None,
            pending_debug_start: false,
            pending_debug_no_debug: false,
            pending_dynamic_debug_config: None,
            persisted_breakpoints: None,
            tab_focus_mode: false,
            last_edit_location: None,
            editor_picker_quick_navigate: false,
            active_tab_context_target: None,
            active_context_path: None,
            active_context_menu_location: None,
            pending_close_folder: false,
            pending_git_clean_all_target: None,
            notebook_runs: Default::default(),
            remote_views: Default::default(),
            json_validation: JsonValidationRegistry::new(),
            problem_matchers: ProblemMatcherRegistry::new(),
            workspace_edit_undo: WorkspaceEditUndoStack::new(),
            localizer,
            argv_path: Some(AppPaths::default().argv_file()),
            synced_output_revision: 0,
            synced_terminal_revision: 0,
            synced_webview_revision: 0,
            synced_webview_view_revision: 0,
            synced_custom_editor_revision: 0,
            synced_status_bar_revision: AtomicU64::new(0),
            render_status_bar_revision: AtomicU64::new(0),
            synced_window_revision: AtomicU64::new(0),
            render_window_revision: AtomicU64::new(0),
            synced_test_revision: AtomicU64::new(0),
            render_test_revision: AtomicU64::new(0),
            synced_tree_refresh_revision: AtomicU64::new(0),
            synced_scm_revision: 0,
            synced_debug_revision: 0,
            synced_task_revision: 0,
            synced_auth_revision: 0,
            synced_vfs_revision: 0,
            synced_comments_revision: 0,
            synced_ext_status_ids: HashSet::new(),
            synced_scm_status_ids: HashSet::new(),
            tracked_documents: HashMap::new(),
            tracked_active_uri: None,
            ext_terminal_map: HashMap::new(),
            ext_task_exec_map: HashMap::new(),
            ext_task_exec_reverse: HashMap::new(),
            ext_task_custom_channels: HashMap::new(),
            pending_activation_events: Vec::new(),
            pending_deactivation_extension_ids: Vec::new(),
            pending_ext_debug_starts: Vec::new(),
            pending_ext_debug_stops: Vec::new(),
            synced_comment_threads: Vec::new(),
            active_decoration_types: HashMap::new(),
            pending_editor_decorations: HashMap::new(),
            readonly_vfs_uris: HashSet::new(),
            registered_textmate_grammars: HashMap::new(),
            contributed_languages: Vec::new(),
            contributed_colors: HashMap::new(),
            contributed_breakpoints_languages: HashSet::new(),
            contributed_notebooks: Vec::new(),
            contributed_notebook_renderers: Vec::new(),
            contributed_notebook_preloads: Vec::new(),
            contributed_semantic_token_types: Vec::new(),
            contributed_semantic_token_modifiers: Vec::new(),
            contributed_semantic_token_scopes: Vec::new(),
            contributed_resource_label_formatters: Vec::new(),
            contributed_command_meta: HashMap::new(),
            contributed_auth_providers: Vec::new(),
            contributed_problem_patterns: Vec::new(),
            contributed_keybinding_args: HashMap::new(),
            contributed_walkthroughs: Vec::new(),
            contributed_settings_items: Vec::new(),
            last_pushed_tab_groups_fingerprint: None,
            last_pushed_color_theme_kind: None,
            last_pushed_window_focus: None,
            synced_diagnostics: HashMap::new(),
            lsp_spawn_attempted: HashSet::new(),
            pending_lsp_results: Arc::new(Mutex::new(Vec::new())),
            pending_dap_events: Arc::new(Mutex::new(Vec::new())),
            pending_dap_snapshots: Arc::new(Mutex::new(Vec::new())),
            last_hover_request: None,
            synced_debug_console_len: 0,
            last_synced_theme_key: initial_theme_key,
            task_runner: TaskRunner::default(),
            pending_local_prompt: None,
            remote_requests: Vec::new(),
            remote_label: None,
            blame_cache: HashMap::new(),
            last_blame_cursor_line: None,
            last_timeline_file: None,
            last_blame_disk_check: None,
            git_jobs: GitJobs::default(),
            background_git: false,
            search_job: None,
            background_search: None,
            pty_enabled_override: None,
            marketplace_jobs: MarketplaceJobs::default(),
            background_marketplace: false,
            pending_installed_extensions: Vec::new(),
            wake_callback: None,
            confirm_dirty_close: false,
            pending_closes: PendingCloses::default(),
            save_all_prompt: None,
            pending_quit_request: false,
            pending_open_folder_request: None,
            notebook_backed_up_at: Mutex::new(HashMap::new()),
            last_git_head_oid: None,
            inline_blame_enabled: false,
            inline_blame_override: None,
            blame_statusbar_enabled: true,
            pending_new_window_request: false,
            pending_new_window_requests: Vec::new(),
            pending_window_close_request: false,
            pending_window_minimize_request: false,
            pending_window_maximize_toggle_request: false,
            pending_window_fullscreen_toggle_request: false,
            pending_window_drag_request: false,
            is_fullscreen: false,
            manage_title_bar_from_config: false,
            last_title_bar_style: TitleBarStyle::Custom,
            os_is_dark: None,
            pending_ext_host_restart_request: false,
            pending_update_requests: Vec::new(),
            pending_migration_requests: Vec::new(),
            trust_service: WorkspaceTrustService::assume_trusted(),
            remote_trust_uris: Vec::new(),
            pending_trust_action: None,
            backup_service: Arc::new(BackupService::in_memory()),
            last_crash_report_path: None,
            cached_theme_styles: Mutex::new(None),
            last_config_sync_fingerprint: None,
            last_focus_context_key: None,
            clipboard_wired_keys: HashSet::new(),
            builtin_command_disposables: DisposableStore::new(),
            auto_save: rustcode_editor::AutoSaveService::new(
                rustcode_editor::AutoSaveConfig::default(),
            ),
            unencodable_save_declined: HashSet::new(),
            closed_document_paths: Vec::new(),
            workspace_undo_stack: rustcode_editor::WorkspaceUndoStack::new(),
            diff_backing_paths: HashMap::new(),
            builtin_language_configs: rustcode_editor::LanguageConfigurationRegistry::new(),
            auxiliary_windows: crate::layout::AuxiliaryWindowManager::new(),
            auxiliary_editor_snapshots: HashMap::new(),
            outline_sync_cache: None,
            zen_esc_tracker: crate::layout::ZenModeEscTracker::default(),
            zen_prev_dnd: None,
            config_file_watcher: None,
            pending_hardware_scan_code: None,
            builtin_languages: Arc::new(rustcode_protocols::lsp::BuiltinLanguageService::new()),
            wired_lsp_clients: HashSet::new(),
            pending_lsp_server_events: Arc::new(Mutex::new(Vec::new())),
            cached_lsp_workspace_symbols: Vec::new(),
            pending_dap_async_results: Arc::new(Mutex::new(Vec::new())),
            pending_dap_input_launch: None,
            active_post_debug_task: None,
            pending_git_credential_op: None,
            cached_git_askpass: None,
            git_sync_in_progress: false,
            inline_debug_values_cache: None,
            inline_debug_value_uris: HashSet::new(),
            webview_occlusion: crate::webview::OverlayOcclusionCoordinator::new(),
            terminal_wiring: terminal_wiring::TerminalWiringState::default(),
            tasks_testing: tasks_testing::TasksTestingState::default(),
            webview_wiring: webviews::WebviewWiringState::default(),
            profile_global_state: std::collections::BTreeMap::new(),
            window_profile_key: "main".to_string(),
            user_tasks: Vec::new(),
            pending_ssh_auth_responses: Vec::new(),
            accessible_view: AccessibleViewState::new(20),
            screen_reader_mode: ScreenReaderModeController::new(AccessibilitySupport::Auto)
                .with_os_probe(),
            accessibility_signal_sink: Arc::new(RecordingSignalSink::new()),
            accessibility_signals: AccessibilitySignalService::new(Arc::new(
                RecordingSignalSink::new(),
            )),
            pending_restricted_file_opens: Vec::new(),
            pending_untrusted_file_open: None,
            force_restricted_empty_window: false,
            trust_banner_workspace_key: None,
            trust_banner_session_dismissed: false,
            trust_banner_prev_mode: WorkspaceTrustBannerMode::UntilDismissed,
            last_synced_view_banner_dismissed: false,
        };
        let sink_dyn: Arc<dyn rustcode_platform::accessibility::SignalSink> =
            win.accessibility_signal_sink.clone();
        win.accessibility_signals = AccessibilitySignalService::new(sink_dyn);
        // Seed built-in snippets so `open_file()` / snippet propagation never wipes out builtins.
        win.view.editor_area.snippet_registry = rustcode_editor::SnippetRegistry::with_builtins();
        win.view.defer_search_execution = true;
        win.view
            .search_view
            .set_clipboard_backend(Arc::clone(&win.clipboard_backend));
        win.view
            .scm_view
            .set_clipboard_backend(Arc::clone(&win.clipboard_backend));
        win.view
            .debug_sidebar
            .set_clipboard_backend(Arc::clone(&win.clipboard_backend));
        win.view
            .debug_console
            .set_clipboard_backend(Arc::clone(&win.clipboard_backend));
        win.view
            .prompt_overlay
            .set_clipboard_backend(Arc::clone(&win.clipboard_backend));
        win.wire_extensions_clipboard();
        win.register_phase_builtin_commands();
        win.register_phase4_default_keybindings();
        win.register_phase5_default_keybindings();
        win.install_task_input_resolver();
        win.sync_configuration();
        win.sync_workspace_trust();
        win.sync_focus_context_keys();
        win.sync_live_status_bar_items();
        win
    }

    fn register_phase_builtin_commands(&mut self) {
        const LIVE_WIRING_COMMAND_IDS: &[&str] = &[
            "workbench.action.terminal.moveToEditor",
            "workbench.action.terminal.moveToTerminalPanel",
            "workbench.action.terminal.createTerminalEditor",
            "editor.action.accessibleView",
            "editor.action.accessibleViewNext",
            "editor.action.accessibleViewPrevious",
            "editor.action.accessibleViewClose",
            "workbench.action.installCommandLine",
            "workbench.action.uninstallCommandLine",
            "remote-wsl.connect",
            "remote-wsl.connectUsingDistro",
            "remote-wsl.reopenFolderInWsl",
            "remote-ssh.respondAuthPrompt",
            "remote-containers.rebuildContainer",
            "remote-containers.rebuildContainerWithoutCache",
            "remote-containers.openCompose",
            "remote.extensions.installRemote",
            "workbench.action.terminal.relaunch",
            "workbench.action.terminal.focusFind",
            "workbench.action.terminal.toggleTabsVisibility",
            "workbench.action.reloadWindow",
            "testing.runAtCursor",
            "testing.debugAtCursor",
            "testing.runWithCoverage",
            "testing.coverageAll",
            "testing.debugAll",
            "testing.showMostRecentOutput",
            "workbench.panel.testResults.view.focus",
            "simpleBrowser.show",
            "simpleBrowser.api.open",
            "markdown.showPreview",
            "markdown.showPreviewToSide",
        ];
        let all_ids = phase4_editor::PHASE4_COMMAND_IDS
            .iter()
            .chain(phase5_workbench::PHASE5_COMMAND_IDS.iter())
            .chain(phase6_dev_git::PHASE6_COMMAND_IDS.iter())
            .chain(parity_commands::PARITY_COMMAND_IDS.iter())
            .chain(LIVE_WIRING_COMMAND_IDS.iter());
        for &cmd_id in all_ids {
            if self.commands.has_command(cmd_id) {
                continue;
            }
            let sink = Arc::clone(&self.command_sink);
            let id_owned = cmd_id.to_string();
            let disp = self.commands.register(cmd_id, move |args| {
                let suppressed = sink.suppress_command.lock().as_deref() == Some(id_owned.as_str());
                if !suppressed {
                    if matches!(
                        id_owned.as_str(),
                        "simpleBrowser.show" | "simpleBrowser.api.open"
                    ) {
                        if let Some(url) = args.as_ref().and_then(|v| {
                            v.as_str().or_else(|| {
                                v.as_array()
                                    .and_then(|arr| arr.first())
                                    .and_then(serde_json::Value::as_str)
                            })
                        }) {
                            let trimmed = url.trim();
                            if !trimmed.is_empty() {
                                let target = if crate::webview::is_simple_browser_uri(trimmed) {
                                    trimmed.to_string()
                                } else {
                                    format!(
                                        "{}{trimmed}",
                                        crate::webview::SIMPLE_BROWSER_URI_PREFIX
                                    )
                                };
                                sink.pending_commands.lock().push(target);
                                return Ok(serde_json::Value::Null);
                            }
                        }
                    }
                    sink.pending_commands.lock().push(id_owned.clone());
                }
                Ok(serde_json::Value::Null)
            });
            self.builtin_command_disposables.add_boxed(disp);
        }
    }

    pub fn with_text_measurer(mut self, measurer: SharedTextMeasurer) -> Self {
        self.set_text_measurer(measurer);
        self
    }

    pub fn set_text_measurer(&mut self, measurer: SharedTextMeasurer) {
        self.text_measurer = measurer;
        self.sync_font_and_zoom_config();
    }

    /// Install a callback invoked by off-thread background workers (Search, Git, Marketplace)
    /// when a job finishes so a sleeping desktop event loop wakes immediately.
    pub fn set_wake_callback(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        self.marketplace_jobs.set_wake_callback(Arc::clone(&cb));
        *self.git_jobs.late_wake.lock() = Some(Arc::clone(&cb));
        self.wake_callback = Some(cb);
    }

    pub fn with_trust_service(mut self, trust_service: WorkspaceTrustService) -> Self {
        self.set_trust_service(trust_service);
        self
    }

    pub fn set_trust_service(&mut self, trust_service: WorkspaceTrustService) {
        self.trust_service = trust_service;
        self.sync_workspace_trust();
    }

    pub fn with_backup_service(mut self, backup_service: Arc<BackupService>) -> Self {
        self.set_backup_service(backup_service);
        self
    }

    pub fn set_backup_service(&mut self, backup_service: Arc<BackupService>) {
        self.backup_service = backup_service;
        self.sync_workspace_backup_root();
        self.sync_hot_exit_config();
    }

    pub fn hot_exit_mode(&self) -> HotExitMode {
        self.config
            .get::<String>("files.hotExit")
            .map(|s| HotExitMode::parse(&s))
            .unwrap_or_default()
    }

    pub fn sync_hot_exit_config(&self) {
        self.backup_service.set_hot_exit_mode(self.hot_exit_mode());
    }

    pub fn sync_workspace_backup_root(&self) {
        let ws_root = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.as_path());
        self.backup_service.set_workspace_root(ws_root);
    }

    pub fn new_untitled_file(&mut self) -> String {
        let mut n = 1usize;
        let (uri, title) = loop {
            let candidate_uri = format!("untitled:Untitled-{n}");
            let candidate_slash = format!("untitled://Untitled-{n}");
            if self
                .view
                .editor_area
                .any_editor_for_uri(&candidate_uri)
                .is_none()
                && self
                    .view
                    .editor_area
                    .any_editor_for_uri(&candidate_slash)
                    .is_none()
            {
                break (candidate_uri, format!("Untitled-{n}"));
            }
            n += 1;
        };
        self.open_file(&uri, &title, "", false);
        self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
            if let Some(doc) = &ed.document {
                doc.write().path = None;
            }
        });
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_document_lifecycle();
        uri
    }

    pub fn revert_active_file(&mut self) -> bool {
        let Some(uri) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
        else {
            return false;
        };
        let Some(doc) = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .and_then(|ed| ed.document.clone())
        else {
            return false;
        };
        let reverted = {
            let mut d = doc.write();
            d.revert_sync(&self.file_system).is_ok()
        };
        if !reverted {
            return false;
        }
        let registry = Arc::clone(&self.view.editor_area.grammar_registry);
        let theme = self.theme.current().clone();
        self.view
            .editor_area
            .for_each_editor_for_uri_mut(&uri, |ed| {
                ed.sync_external_document_change();
                let pos = ed.primary_position();
                let line_count = ed.buffer.read().line_count().max(1);
                let clamped_line = pos.line.min(line_count - 1);
                let line_utf16_len = ed
                    .buffer
                    .read()
                    .get_line_content(clamped_line)
                    .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
                ed.set_primary_position(Position::new(clamped_line, pos.column.min(line_utf16_len)));
                let lang = doc.read().language_id.clone();
                ed.set_language(&lang, theme.clone(), &registry);
                ed.recompute_folding();
            });
        for group in &mut self.view.editor_area.model.groups {
            for tab in &mut group.tabs {
                if tab.uri == uri {
                    tab.is_dirty = false;
                }
            }
        }
        self.view.editor_area.sync_dirty_states();
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.backup_service.remove_backup(&uri);
        self.sync_document_lifecycle();
        true
    }

    pub fn sync_backups(&self) {
        let any_dirty_editor = self.view.editor_area.editors.iter().any(|(uri, ed)| {
            !uri.starts_with("settings://") && !uri.starts_with("rustcode://") && ed.is_dirty()
        });
        let any_dirty_notebook = self
            .view
            .editor_area
            .notebooks
            .values()
            .any(|nb| nb.document.is_dirty);
        if !any_dirty_editor && !any_dirty_notebook && !self.backup_service.has_tracked_backups() {
            return;
        }
        let mut tab_titles: HashMap<String, String> = HashMap::new();
        for group in &self.view.editor_area.model.groups {
            for tab in &group.tabs {
                tab_titles
                    .entry(tab.uri.clone())
                    .or_insert_with(|| tab.title.clone());
            }
        }
        for (uri, ed) in &self.view.editor_area.editors {
            if uri.starts_with("settings://") || uri.starts_with("rustcode://") {
                continue;
            }
            let is_dirty = ed.is_dirty();
            if !is_dirty {
                // Only touch the disk for buffers this service backed up; this runs every tick.
                if self.backup_service.is_tracked(uri) {
                    self.backup_service.remove_backup(uri);
                }
                continue;
            }
            if let Some(doc) = &ed.document {
                if self.backup_service.is_current(uri, doc.read().version_id) {
                    continue;
                }
            }
            let (file_path, encoding, eol, version, content) = if let Some(doc) = &ed.document {
                let d = doc.read();
                (
                    d.path.as_ref().map(|p| {
                        rustcode_platform::strip_windows_verbatim_prefix(p.clone())
                    }),
                    d.encoding.label().to_string(),
                    d.eol.label().to_string(),
                    d.version_id,
                    d.text(),
                )
            } else {
                let text = ed.text();
                (
                    None,
                    TextEncoding::Utf8.label().to_string(),
                    EndOfLine::detect(&text).label().to_string(),
                    1,
                    text,
                )
            };
            let is_untitled = uri.starts_with("untitled:") || file_path.is_none();
            let title = tab_titles
                .get(uri)
                .cloned()
                .or_else(|| {
                    file_path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "Untitled".to_string());
            self.backup_service.stage_dirty(BackupEntry {
                uri: uri.clone(),
                title,
                file_path,
                is_untitled,
                encoding,
                eol,
                version,
                content,
                updated_at_epoch_secs: 0,
            });
        }
        for (uri, notebook) in &self.view.editor_area.notebooks {
            if !notebook.document.is_dirty && self.backup_service.is_tracked(uri) {
                self.backup_service.remove_backup(uri);
            }
        }
        self.stage_notebook_backups(false);
    }

    /// Serialising a notebook, outputs and all, is too slow for every tick, so each is
    /// staged at most every few seconds. `now` stages them all, for a closing window.
    fn stage_notebook_backups(&self, now: bool) {
        const INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);
        let area = &self.view.editor_area;
        let mut staged_at = self.notebook_backed_up_at.lock();
        for (uri, notebook) in &area.notebooks {
            if !notebook.document.is_dirty {
                staged_at.remove(uri);
                continue;
            }
            let revision = notebook.document.revision;
            let skip = staged_at
                .get(uri)
                .is_some_and(|(at, staged)| *staged == revision || at.elapsed() < INTERVAL);
            if !now && skip {
                continue;
            }
            staged_at.insert(uri.clone(), (std::time::Instant::now(), revision));
            let Ok(content) = notebook.document.to_ipynb_json() else {
                continue;
            };
            let file_path = notebook
                .document
                .path
                .clone()
                .map(rustcode_platform::strip_windows_verbatim_prefix);
            let title = area
                .model
                .groups
                .iter()
                .flat_map(|g| g.tabs.iter())
                .find(|tab| &tab.uri == uri)
                .map_or_else(|| "Untitled".to_string(), |tab| tab.title.clone());
            self.backup_service.stage_dirty(BackupEntry {
                uri: uri.clone(),
                title,
                is_untitled: uri.starts_with("untitled:") || file_path.is_none(),
                file_path,
                encoding: TextEncoding::Utf8.label().to_string(),
                eol: EndOfLine::detect(&content).label().to_string(),
                version: 1,
                content,
                updated_at_epoch_secs: 0,
            });
        }
    }

    pub fn flush_backups(&self) -> usize {
        self.sync_backups();
        self.stage_notebook_backups(true);
        self.backup_service.flush_all()
    }

    /// Bring a notebook back with the unsaved cells of its backup.
    fn restore_notebook_backup(&mut self, entry: &BackupEntry, title: &str) {
        self.open_file(&entry.uri, title, &entry.content, false);
        let registry = Arc::clone(&self.view.editor_area.grammar_registry);
        // A tab already showing the file holds what is on disk, so the view is replaced.
        let mut notebook =
            crate::notebook::NotebookEditorView::from_ipynb_str(&entry.uri, &entry.content)
                .with_grammar_registry(registry);
        notebook.document.path = if entry.is_untitled {
            None
        } else {
            entry.file_path.clone()
        };
        notebook.document.mark_dirty();
        self.notebook_backed_up_at.lock().remove(&entry.uri);
        self.view
            .editor_area
            .notebooks
            .insert(entry.uri.clone(), notebook);
    }

    pub fn handle_notification_action(&mut self, act: NotificationUiAction) {
        match act {
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id == "builtin:workspaceTrustPrompt" || id == "builtin:trustRequired" => {
                self.view.notifications.dismiss_local(id);
                let parent = (action_title == TRUST_YES
                    && self.view.notifications.checkbox_checked(id))
                .then(|| self.trust_parent_folder())
                .flatten();
                if let Some(parent) = parent {
                    if self
                        .trust_service
                        .trust_folder(&parent.to_string_lossy())
                        .is_ok()
                    {
                        let _ = self.finish_trust_grant();
                    }
                } else if action_title == TRUST_YES
                    || action_title.eq_ignore_ascii_case("Trust Folder")
                    || action_title.eq_ignore_ascii_case("Trust")
                {
                    let _ = self.grant_workspace_trust();
                } else if action_title.eq_ignore_ascii_case("Manage Trust") {
                    self.open_trust_manager();
                } else {
                    self.pending_trust_action = None;
                }
            }
            NotificationUiAction::Dismiss { ref id }
                if id == "builtin:workspaceTrustPrompt" || id == "builtin:trustRequired" =>
            {
                self.view.notifications.dismiss_local(id);
                self.pending_trust_action = None;
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id.starts_with(save_encoding::UNENCODABLE_SAVE_PREFIX)
                || id.starts_with(save_encoding::UNENCODABLE_SAVE_AS_PREFIX) =>
            {
                self.answer_unencodable_save_prompt(id, Some(action_title));
            }
            NotificationUiAction::Dismiss { ref id }
                if id.starts_with(save_encoding::UNENCODABLE_SAVE_PREFIX)
                    || id.starts_with(save_encoding::UNENCODABLE_SAVE_AS_PREFIX) =>
            {
                self.answer_unencodable_save_prompt(id, None);
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id == crate::search::REPLACE_ALL_CONFIRM_ID => {
                self.view.notifications.dismiss_local(id);
                if action_title == crate::search::REPLACE_ALL_CONFIRM_BUTTON {
                    if let Err(err) = self.execute_workspace_replace() {
                        self.view.search_view.last_error = Some(err);
                    }
                }
                self.sync_focus_context_keys();
            }
            NotificationUiAction::Dismiss { ref id } if id == crate::search::REPLACE_ALL_CONFIRM_ID => {
                self.view.notifications.dismiss_local(id);
                self.sync_focus_context_keys();
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id == UNTRUSTED_FILE_PROMPT_ID => {
                self.answer_untrusted_file_prompt(Some(action_title));
            }
            NotificationUiAction::Dismiss { ref id } if id == UNTRUSTED_FILE_PROMPT_ID => {
                self.answer_untrusted_file_prompt(None);
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id == parity_commands::DEBUG_NOT_CONFIGURED_ID => {
                self.view.notifications.dismiss_local(id);
                if action_title == parity_commands::DEBUG_CREATE_LAUNCH_JSON {
                    self.handle_builtin_command_effects("debug.addConfiguration");
                } else if action_title == parity_commands::DEBUG_FIND_EXTENSIONS {
                    self.handle_builtin_command_effects("workbench.view.extensions");
                }
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id == "builtin:crashRecovery" => {
                self.view.notifications.dismiss_local(id);
                if action_title.eq_ignore_ascii_case("Open Crash Report") {
                    if let Some(report_path) = self.last_crash_report_path.clone() {
                        self.open_path(&report_path, false);
                    }
                }
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id == "builtin:importVSCode" || id == "builtin:importVSCodePrompt" => {
                self.view.notifications.dismiss_local(id);
                let step = match action_title.as_str() {
                    "Import" => Some("prompt"),
                    "Import Everything" => Some("importAll"),
                    "Settings and Keybindings Only" => Some("importSettings"),
                    "Preview" => Some("dryRun"),
                    _ => None,
                };
                if let Some(step) = step {
                    self.pending_migration_requests.push(step.to_string());
                }
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id == "builtin:updateReady" || id == "builtin:updateAvailable" => {
                self.view.notifications.dismiss_local(id);
                if action_title.eq_ignore_ascii_case("Restart to Update") {
                    self.pending_update_requests
                        .push("update.restartToUpdate".to_string());
                } else if action_title.eq_ignore_ascii_case("Release Notes") {
                    self.pending_update_requests
                        .push("update.showReleaseNotes".to_string());
                }
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id == parity_commands::GIT_CLEAN_ALL_CONFIRM_ID => {
                self.view.notifications.dismiss_local(id);
                self.confirm_git_clean_all(action_title == "Discard All Changes");
            }
            NotificationUiAction::Dismiss { ref id }
                if id == parity_commands::GIT_CLEAN_ALL_CONFIRM_ID =>
            {
                self.view.notifications.dismiss_local(id);
                self.confirm_git_clean_all(false);
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id.starts_with(CONFIRM_DIALOG_PREFIX) => {
                self.view.notifications.dismiss_local(id);
                self.answer_confirm_prompt(id, Some(action_title));
                self.maybe_finish_pending_close_folder();
            }
            NotificationUiAction::Dismiss { ref id } if id.starts_with(CONFIRM_DIALOG_PREFIX) => {
                self.view.notifications.dismiss_local(id);
                self.answer_confirm_prompt(id, None);
                self.maybe_finish_pending_close_folder();
            }
            NotificationUiAction::SelectAction { id, .. } | NotificationUiAction::Dismiss { id }
                if id.starts_with("progress:") =>
            {
                let raw_id = id.trim_start_matches("progress:");
                if let Some(bridge) = &self.language_bridge {
                    let _ = bridge
                        .window_manager
                        .cancel_progress(&bridge.rpc_bridge, raw_id);
                }
                self.view.notifications.dismiss_local(&id);
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id == "builtin:scm.discardConfirm" => {
                self.view.notifications.dismiss_local(id);
                if action_title.eq_ignore_ascii_case("Discard Changes")
                    || action_title.eq_ignore_ascii_case("Delete File")
                {
                    if let Ok(Some(path)) = self.view.scm_view.confirm_pending_discard() {
                        let abs = self.resolve_scm_path(&path);
                        let _ = self.refresh_open_file_from_disk(&abs);
                        self.after_git_ref_mutation();
                    }
                } else {
                    self.view.scm_view.cancel_pending_discard();
                }
            }
            NotificationUiAction::Dismiss { ref id } if id == "builtin:scm.discardConfirm" => {
                self.view.notifications.dismiss_local(id);
                self.view.scm_view.cancel_pending_discard();
            }
            NotificationUiAction::SelectAction {
                ref id,
                ref action_title,
            } if id.starts_with("builtin:explorer.trashFallback:") => {
                self.view.notifications.dismiss_local(id);
                if action_title.eq_ignore_ascii_case("Delete Permanently") {
                    if let Some(raw_path) = id.strip_prefix("builtin:explorer.trashFallback:") {
                        let p = PathBuf::from(raw_path);
                        let ok = if p.is_dir() {
                            std::fs::remove_dir_all(&p).is_ok()
                        } else {
                            std::fs::remove_file(&p).is_ok()
                        };
                        if ok {
                            self.view.editor_area.close_tabs_for_path(&p);
                            self.view
                                .explorer
                                .model
                                .sync_from_workspace(&self.view.workspace);
                            self.notify_did_delete_files(&[p]);
                            self.request_scm_refresh();
                        }
                    }
                }
            }
            NotificationUiAction::SelectAction { id, .. } | NotificationUiAction::Dismiss { id }
                if id.starts_with("builtin:") =>
            {
                self.view.notifications.dismiss_local(&id);
            }
            other => {
                if let Some(bridge) = &self.language_bridge {
                    match other {
                        NotificationUiAction::SelectAction { id, action_title } => {
                            let _ = bridge.window_manager.respond_notification(
                                &id,
                                Some(serde_json::Value::String(action_title)),
                            );
                        }
                        NotificationUiAction::Dismiss { id } => {
                            let _ = bridge.window_manager.dismiss_notification(&id);
                        }
                    }
                }
            }
        }
    }

    pub fn restore_workspace_backups(&mut self) -> usize {
        let entries = self.backup_service.load_workspace_backups();
        if entries.is_empty() {
            self.view.editor_area.pending_session_tab_plan = None;
            return 0;
        }
        let mut count = entries.len();
        for mut entry in entries {
            let title = if !entry.title.is_empty() {
                entry.title.clone()
            } else if let Some(path) = &entry.file_path {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("untitled")
                    .to_string()
            } else {
                entry
                    .uri
                    .strip_prefix("untitled://")
                    .or_else(|| entry.uri.strip_prefix("untitled:"))
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Untitled")
                    .to_string()
            };

            // A binary file opens in the read-only hex view and can't have unsaved changes; a
            // backup of it (hand-test note N9) is dropped, not restored as editable text.
            let opens_read_only = !entry.is_untitled
                && entry.file_path.as_deref().is_some_and(|p| {
                    p.is_file()
                        && TextDocument::open_or_binary_sync(&self.file_system, p, None, false)
                            .is_ok_and(|d| d.is_binary || d.is_read_only)
                });
            if opens_read_only {
                self.backup_service.remove_backup(&entry.uri);
                count -= 1;
                continue;
            }

            // A buffer that holds unsaved changes already is newer than its backup.
            let area = &self.view.editor_area;
            let holds_changes = area
                .any_editor_for_uri(&entry.uri)
                .is_some_and(|editor| editor.is_dirty())
                || area
                    .notebooks
                    .get(&entry.uri)
                    .is_some_and(|notebook| notebook.document.is_dirty);
            if holds_changes {
                continue;
            }
            if crate::editor_area::EditorAreaView::is_notebook_uri(&entry.uri) {
                self.restore_notebook_backup(&entry, &title);
                self.backup_service.stage_dirty(entry);
                continue;
            }

            let already_open = self
                .view
                .editor_area
                .any_editor_for_uri(&entry.uri)
                .is_some();
            if !already_open {
                self.open_file(&entry.uri, &title, &entry.content, false);
            } else {
                self.view
                    .editor_area
                    .for_each_editor_for_uri_mut(&entry.uri, |ed| {
                        *ed.buffer.write() =
                            rustcode_editor::PieceTable::from_str(&entry.content);
                    });
            }

            let encoding = TextEncoding::from_label(&entry.encoding).unwrap_or_default();
            let eol = EndOfLine::from_label(&entry.eol);
            let registry = Arc::clone(&self.view.editor_area.grammar_registry);
            let active_theme = self.theme.current().clone();
            let restored_path = if entry.is_untitled {
                None
            } else {
                entry.file_path.clone()
            };

            let mut restored_version = entry.version;
            self.view
                .editor_area
                .for_each_editor_for_uri_mut(&entry.uri, |ed| {
                    if let Some(doc) = &ed.document {
                        let lang = {
                            let mut d = doc.write();
                            d.path = restored_path.clone();
                            d.encoding = encoding;
                            d.eol = eol;
                            d.version_id =
                                entry.version.max(d.saved_version_id.saturating_add(1));
                            restored_version = d.version_id;
                            d.is_dirty = true;
                            d.language_id.clone()
                        };
                        ed.set_language(&lang, active_theme.clone(), &registry);
                    }
                    ed.recompute_folding();
                });

            entry.version = restored_version;
            self.backup_service.stage_dirty(entry);
        }

        // Backups opened in the active group; put them back where the session had them.
        self.view.editor_area.apply_pending_session_tab_plan();
        self.view.editor_area.sync_dirty_states();
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.sync_hot_exit_config();
        self.backup_service.flush_all();
        self.sync_document_lifecycle();
        self.wire_clipboard_on_open_editors();
        count
    }

    pub fn is_workspace_trusted(&self) -> bool {
        self.trust_service.is_workspace_trusted()
    }

    pub fn set_remote_trust_uris(&mut self, uris: Vec<String>) {
        self.remote_trust_uris = uris;
        self.sync_workspace_trust();
    }

    pub fn trust_folder(&mut self, folder_or_uri: &str) -> Result<bool, String> {
        let added = self.trust_service.trust_folder(folder_or_uri)?;
        self.sync_workspace_trust();
        Ok(added)
    }

    pub fn remove_trusted_folder(&mut self, folder_or_uri: &str) -> Result<bool, String> {
        let removed = self.trust_service.remove_trusted_folder(folder_or_uri)?;
        self.sync_workspace_trust();
        Ok(removed)
    }

    /// Whether any editor holds unsaved changes.
    pub fn has_unsaved_editors(&self) -> bool {
        let area = &self.view.editor_area;
        area.model
            .groups
            .iter()
            .flat_map(|g| g.tabs.iter())
            .any(|tab| area.is_tab_dirty(tab))
    }

    /// The parent of a single open folder, which the trust prompt offers to trust.
    fn trust_parent_folder(&self) -> Option<PathBuf> {
        match self.view.workspace.folders() {
            [folder] => folder.path.parent().map(Path::to_path_buf),
            _ => None,
        }
    }

    pub fn grant_workspace_trust(&mut self) -> Result<(), String> {
        self.force_restricted_empty_window = false;
        let _ = self.trust_service.grant_active_workspace_trust()?;
        self.finish_trust_grant()
    }

    /// Force an empty (folderless) window into Restricted Mode (or release the override) and
    /// immediately re-synchronize workspace trust state.
    pub fn set_force_restricted_empty_window(&mut self, restricted: bool) {
        self.force_restricted_empty_window = restricted;
        self.sync_workspace_trust();
    }

    fn finish_trust_grant(&mut self) -> Result<(), String> {
        self.view.notifications.dismiss_local("builtin:workspaceTrustPrompt");
        self.view.notifications.dismiss_local("builtin:trustRequired");
        self.sync_workspace_trust();
        self.run_folder_open_tasks();
        if let Some(pending) = self.pending_trust_action.take() {
            self.execute_pending_trust_action(pending);
        }
        Ok(())
    }

    pub fn revoke_workspace_trust(&mut self) -> Result<(), String> {
        let _ = self.trust_service.revoke_active_workspace_trust()?;
        self.pending_trust_action = None;
        self.sync_workspace_trust();
        Ok(())
    }

    pub fn open_trust_manager(&mut self) {
        let folders = self.active_trust_identifiers();
        self.view
            .open_trust_manager(self.trust_service.clone(), folders);
        self.sync_focus_context_keys();
    }

    pub fn maybe_show_startup_trust_prompt(&mut self) -> bool {
        self.trust_service.sync_from_config(&self.config);
        if !self.trust_service.should_show_startup_prompt() {
            return false;
        }
        let folders = self.view.workspace.folders();
        let kind = if folders.len() > 1 {
            "workspace"
        } else {
            "folder"
        };
        let location = folders
            .first()
            .map(|f| f.path.display().to_string())
            .unwrap_or_default();
        let detail = format!(
            "RustCode provides features that may automatically execute files in this {kind}.\n\n\
             If you don't trust the authors of these files, we recommend to continue in \
             restricted mode as the files may be malicious.\n\n{location}"
        );
        self.view.notifications.push_builtin_modal(
            TRUST_PROMPT_ID,
            rustcode_ext_host::window::NotificationSeverity::Info,
            &format!("Do you trust the authors of the files in this {kind}?"),
            Some(&detail),
            &[TRUST_YES, "No, I don't trust the authors"],
        );
        let parent = self.trust_parent_folder().and_then(|parent| {
            let name = parent.file_name()?.to_string_lossy().into_owned();
            Some(format!(
                "Trust the authors of all files in the parent folder '{name}'"
            ))
        });
        let subject = format!("Trust {kind} and enable all features");
        let restricted = format!("Open {kind} in restricted mode");
        self.view.notifications.set_dialog_extras(
            TRUST_PROMPT_ID,
            &[&subject, &restricted],
            parent,
        );
        self.trust_service.mark_startup_prompt_shown();
        true
    }

    fn active_trust_identifiers(&self) -> Vec<String> {
        let mut folders: Vec<String> = self
            .view
            .workspace
            .folders()
            .iter()
            .filter(|f| !rustcode_platform::workspace_fs::is_mounted_path(&f.path))
            .map(|f| f.path.to_string_lossy().into_owned())
            .collect();
        folders.extend(self.remote_trust_uris.iter().cloned());
        folders
    }

    fn workspace_banner_storage_key(&self) -> String {
        if let Some(cfg_file) = &self.view.workspace.configuration_file {
            if let Ok(norm) = rustcode_platform::trust::normalize_trust_folder_identifier(
                &cfg_file.to_string_lossy(),
            ) {
                return norm;
            }
        }
        let active = self.active_trust_identifiers();
        if !active.is_empty() {
            let mut normalized: Vec<String> = active
                .iter()
                .map(|id| {
                    rustcode_platform::trust::normalize_trust_folder_identifier(id)
                        .unwrap_or_else(|_| id.clone())
                })
                .collect();
            if normalized.len() == 1 {
                return normalized.pop().unwrap_or_default();
            }
            return normalized.join("|");
        }
        DEFAULT_EMPTY_WORKSPACE_STORAGE_KEY.to_string()
    }

    fn is_trust_banner_persisted_dismissed(&self, ws_key: &str) -> bool {
        self.storage_backend
            .memento_get(
                MementoScope::Workspace(ws_key.to_string()),
                WORKBENCH_LAYOUT_MEMENTO_EXT,
                BANNER_RESTRICTED_MODE_DISMISSED_KEY,
            )
            .ok()
            .flatten()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn persist_trust_banner_dismissed(&self, ws_key: &str) {
        let _ = self.storage_backend.memento_update(
            MementoScope::Workspace(ws_key.to_string()),
            WORKBENCH_LAYOUT_MEMENTO_EXT,
            BANNER_RESTRICTED_MODE_DISMISSED_KEY,
            Some(serde_json::Value::Bool(true)),
        );
    }

    /// Dismiss the Restricted Mode banner for the current session and persist
    /// `workbench.banner.restrictedMode.dismissed = true` in per-workspace storage
    /// (matching VS Code `workspace.contribution.ts:644`, which never removes the key).
    pub fn dismiss_trust_banner(&mut self) {
        let ws_key = self.workspace_banner_storage_key();
        self.trust_banner_workspace_key = Some(ws_key.clone());
        self.trust_banner_session_dismissed = true;
        self.persist_trust_banner_dismissed(&ws_key);
        self.view.trust_banner_dismissed = true;
        self.last_synced_view_banner_dismissed = true;
        *self.view.trust_banner_rects.write() = None;
    }

    fn recompute_trust_banner_state(&mut self) {
        let ws_key = self.workspace_banner_storage_key();
        let workspace_changed = self.trust_banner_workspace_key.as_deref() != Some(ws_key.as_str());
        if workspace_changed {
            self.trust_banner_workspace_key = Some(ws_key.clone());
            self.trust_banner_session_dismissed = false;
        }

        let trusted = self.trust_service.is_workspace_trusted();
        let banner_mode = self
            .config
            .get::<String>("security.workspace.trust.banner")
            .map(|s| WorkspaceTrustBannerMode::from_str_lossy(&s))
            .unwrap_or(WorkspaceTrustBannerMode::UntilDismissed);

        let mode_changed = banner_mode != self.trust_banner_prev_mode;
        self.trust_banner_prev_mode = banner_mode;
        self.view.trust_banner_mode = banner_mode;

        self.view.is_restricted_mode = !trusted;

        if trusted {
            self.trust_banner_session_dismissed = false;
            self.view.trust_banner_dismissed = false;
            self.last_synced_view_banner_dismissed = false;
            *self.view.trust_banner_rects.write() = None;
            return;
        }

        // Switching `security.workspace.trust.banner` to `always` immediately re-shows the banner.
        if mode_changed && banner_mode == WorkspaceTrustBannerMode::Always {
            self.trust_banner_session_dismissed = false;
            self.view.trust_banner_dismissed = false;
            self.last_synced_view_banner_dismissed = false;
        }

        // Preserve direct session dismissal if a caller set `view.trust_banner_dismissed = true`
        // while staying on the same untrusted workspace.
        if !workspace_changed
            && self.view.trust_banner_dismissed
            && !self.last_synced_view_banner_dismissed
        {
            self.trust_banner_session_dismissed = true;
        }

        let persisted_dismissed = self.is_trust_banner_persisted_dismissed(&ws_key);
        let dismissed = match banner_mode {
            WorkspaceTrustBannerMode::Never => false,
            WorkspaceTrustBannerMode::Always => self.trust_banner_session_dismissed,
            WorkspaceTrustBannerMode::UntilDismissed => {
                persisted_dismissed || self.trust_banner_session_dismissed
            }
        };
        self.view.trust_banner_dismissed = dismissed;
        self.last_synced_view_banner_dismissed = dismissed;
        if !self.view.is_trust_banner_visible() {
            *self.view.trust_banner_rects.write() = None;
        }
    }

    fn sync_trust_banner_from_config(&mut self) {
        let next_banner = self
            .config
            .get::<String>("security.workspace.trust.banner")
            .map(|s| WorkspaceTrustBannerMode::from_str_lossy(&s))
            .unwrap_or(WorkspaceTrustBannerMode::UntilDismissed);
        let mut settings = self.trust_service.settings();
        if settings.banner != next_banner {
            settings.banner = next_banner;
            let _ = self.trust_service.update_settings(settings);
        }
        self.recompute_trust_banner_state();
    }

    pub fn sync_workspace_trust(&mut self) -> bool {
        let prev_trusted = self.trust_service.is_workspace_trusted();
        self.trust_service.sync_from_config(&self.config);
        let active_ids = self.active_trust_identifiers();
        if !active_ids.is_empty() {
            self.force_restricted_empty_window = false;
        } else if self.force_restricted_empty_window {
            let mut settings = self.trust_service.settings();
            settings.empty_window = false;
            let _ = self.trust_service.update_settings(settings);
        }
        let trusted = self.trust_service.set_active_workspace(active_ids.iter().map(|s| s.as_str()));

        self.config.set_workspace_trusted(trusted);
        if let Some(bridge) = &self.language_bridge {
            bridge.set_workspace_trusted(trusted);
        }
        self.context_keys.set_bool("isWorkspaceTrusted", trusted);
        self.view.cached_context_keys = Some(self.context_keys.clone());
        self.recompute_trust_banner_state();

        if trusted {
            self.view
                .status_bar
                .model
                .remove_item("workbench.status.workspaceTrust");
            self.view.notifications.dismiss_local("builtin:workspaceTrustPrompt");
            self.view.notifications.dismiss_local("builtin:trustRequired");
        } else {
            self.view.status_bar.model.set_item(StatusBarItem {
                id: "workbench.status.workspaceTrust".to_string(),
                text: "$(shield) Restricted Mode".to_string(),
                tooltip: Some(
                    "Restricted Mode: Some features are disabled because this workspace is not trusted. Click to manage."
                        .to_string(),
                ),
                command: Some("workbench.trust.manage".to_string()),
                alignment: StatusBarAlignment::Left,
                priority: 250,
            });
        }

        if let Some(trust_view) = self.view.editor_area.trust_views.get_mut("rustcode://trust") {
            trust_view.sync_from_service(self.trust_service.clone(), active_ids);
        }
        if let Some(bridge) = &self.language_bridge {
            let snaps = bridge.env_manager.list_extensions();
            self.view
                .extensions_view
                .sync_trust_disabled_from_snapshots(trusted, &snaps);
        }
        if prev_trusted != trusted {
            self.sync_configuration();
        }
        trusted
    }

    pub fn sync_extension_trust_state(&mut self, loader: &rustcode_ext_host::manifest::ExtensionLoader) {
        self.view
            .extensions_view
            .sync_trust_disabled_from_loader(self.is_workspace_trusted(), loader);
    }

    fn push_restricted_action_prompt(&mut self, feature_desc: &str) {
        let msg = format!(
            "{} is disabled in Restricted Mode. Trust the workspace to continue.",
            feature_desc
        );
        self.view.notifications.push_builtin_info(
            "builtin:trustRequired",
            &msg,
            &["Trust Folder", "Manage Trust"],
        );
    }

    fn execute_pending_trust_action(&mut self, action: PendingTrustAction) {
        match action {
            PendingTrustAction::RunTask(label) => {
                self.run_task_by_label(&label);
            }
            PendingTrustAction::RunBuildTask => {
                self.handle_task_command("workbench.action.tasks.build");
            }
            PendingTrustAction::RunTestTask => {
                self.handle_task_command("workbench.action.tasks.test");
            }
            PendingTrustAction::RunDebugSession(config_index) => {
                if let Some(idx) = config_index {
                    self.view.debug_sidebar.select_launch_configuration(idx);
                }
                self.view.notifications.push_builtin_info(
                    "builtin:trustGrantedDebugReady",
                    "Workspace trusted. Re-run Debug to launch launch.json session.",
                    &[],
                );
            }
            PendingTrustAction::ReopenInContainer(folder) => {
                self.view
                    .notifications
                    .dismiss_local("builtin:trustRequired");
                self.request_remote(crate::remote::RemoteRequest::ReopenInContainer { folder });
            }
        }
    }

    pub fn with_profile_manager(mut self, manager: ProfileManager) -> Self {
        self.profile_manager = manager;
        self
    }

    pub fn set_profile_manager(&mut self, manager: ProfileManager) {
        self.profile_manager = manager;
    }

    pub fn with_config(mut self, config: ConfigurationService) -> Self {
        self.config = config;
        self.sync_configuration();
        self
    }

    pub fn with_file_system(mut self, file_system: Arc<FileSystemService>) -> Self {
        self.file_system = file_system;
        self
    }

    pub fn with_clipboard_backend(mut self, backend: Arc<dyn ClipboardBackend>) -> Self {
        self.set_clipboard_backend(backend);
        self
    }

    pub fn set_clipboard_backend(&mut self, backend: Arc<dyn ClipboardBackend>) {
        self.clipboard_backend = backend;
        self.view
            .search_view
            .set_clipboard_backend(Arc::clone(&self.clipboard_backend));
        self.view
            .scm_view
            .set_clipboard_backend(Arc::clone(&self.clipboard_backend));
        self.view
            .debug_sidebar
            .set_clipboard_backend(Arc::clone(&self.clipboard_backend));
        self.view
            .debug_console
            .set_clipboard_backend(Arc::clone(&self.clipboard_backend));
        self.view
            .prompt_overlay
            .set_clipboard_backend(Arc::clone(&self.clipboard_backend));
        self.wire_extensions_clipboard();
        self.clipboard_wired_keys.clear();
        self.wire_clipboard_on_open_editors();
    }

    pub fn with_file_dialog_backend(mut self, backend: Arc<dyn FileDialogBackend>) -> Self {
        self.set_file_dialog_backend(backend);
        self
    }

    pub fn set_file_dialog_backend(&mut self, backend: Arc<dyn FileDialogBackend>) {
        self.file_dialog_backend = backend;
    }

    pub fn with_storage_backend(mut self, backend: Arc<dyn StorageBackend>) -> Self {
        self.set_storage_backend(backend);
        self
    }

    pub fn set_storage_backend(&mut self, backend: Arc<dyn StorageBackend>) {
        self.storage_backend = backend;
        self.recompute_trust_banner_state();
        self.load_command_palette_history();
    }

    pub fn with_dap_client(mut self, client: Arc<DapClient>) -> Self {
        self.attach_dap_client(client);
        self
    }

    pub fn attach_dap_client(&mut self, client: Arc<DapClient>) {
        let queue = Arc::clone(&self.pending_dap_events);
        client.add_event_listener(move |msg| {
            queue.lock().push(msg.clone());
        });
        self.view.debug_sidebar.attach_dap_client(&client);
        self.wire_debug_custom_request_handler(Arc::clone(&client));
        self.dap_client = Some(client);
    }

    pub fn command_sink(&self) -> Arc<WindowCommandSink> {
        Arc::clone(&self.command_sink)
    }

    pub fn set_config(&mut self, config: ConfigurationService) {
        self.config = config;
        self.sync_configuration();
    }

    pub fn set_localizer(&mut self, localizer: Localizer) {
        self.localizer = localizer.clone();
        self.view.set_localizer(localizer);
    }

    pub fn with_localizer(mut self, localizer: Localizer) -> Self {
        self.set_localizer(localizer);
        self
    }

    pub fn with_user_settings_path(mut self, path: PathBuf) -> Self {
        self.user_settings_path = Some(path);
        self
    }

    pub fn with_user_keybindings_path(mut self, path: PathBuf) -> Self {
        self.user_keybindings_path = Some(path);
        self
    }

    pub fn with_argv_path(mut self, path: PathBuf) -> Self {
        self.argv_path = Some(path);
        self
    }

    /// Enable or disable automatic real PTY spawning on terminal creation.
    /// Desktop launches enable this (`use_os_backends = true`); headless unit tests keep it `false`.
    pub fn with_pty_enabled(mut self, enabled: bool) -> Self {
        self.set_pty_enabled(enabled);
        self
    }

    /// Enable or disable automatic real PTY spawning on terminal creation.
    pub fn set_pty_enabled(&mut self, enabled: bool) {
        self.pty_enabled_override = Some(enabled);
        self.view.terminal_panel.set_pty_mode(enabled);
    }

    /// Install (or clear) a custom `PtySpawner` (e.g. `RemotePtySpawner` or test factory)
    /// for all terminals created in this window.
    pub fn set_pty_spawner(&mut self, spawner: Option<Arc<dyn rustcode_terminal::PtySpawner>>) {
        self.view.terminal_panel.set_pty_spawner(spawner);
    }

    fn sync_terminal_pty_mode(&mut self) {
        let desired = self.pty_enabled_override.unwrap_or(self.background_git);
        if self.view.terminal_panel.pty_mode != desired {
            self.view.terminal_panel.set_pty_mode(desired);
        }
    }

    /// Flush any pending visual Settings UI edits/resets to `settings.json` on disk
    /// using comment-preserving JSONC editing. Returns the number of settings flushed.
    pub fn flush_pending_settings_writes(&mut self) -> Result<usize, String> {
        let Some(path) = self.user_settings_path.clone() else {
            return Ok(0);
        };
        let mut total = 0usize;
        let uris: Vec<String> = self
            .view
            .editor_area
            .settings_views
            .keys()
            .cloned()
            .collect();
        for uri in uris {
            if let Some(sv) = self.view.editor_area.settings_views.get_mut(&uri) {
                if sv.has_pending_writes() {
                    match sv.flush_pending_writes(&path) {
                        Ok(n) => total += n,
                        Err(err) => {
                            self.view.notifications.push_builtin_info(
                                "builtin:settingsWrite",
                                &err,
                                &[],
                            );
                            return Err(err);
                        }
                    }
                }
            }
        }
        Ok(total)
    }

    pub fn is_editable_focused(&self) -> bool {
        self.view.is_editable_focused()
    }

    pub fn ime_cursor_area(&self, bounds: Rect) -> Option<Rect> {
        self.view.ime_cursor_area(bounds, &self.font_metrics)
    }

    pub fn dispatch_accessibility_action(&mut self, action: AccessibilityAction) -> bool {
        match action {
            AccessibilityAction::Focus { target_id }
            | AccessibilityAction::ScrollIntoView { target_id } => {
                self.focus_region_for_a11y_id(&target_id)
            }
            AccessibilityAction::Click { target_id } => {
                if let Some(rest) = target_id.strip_prefix("activityBar.") {
                    let view_id = self
                        .view
                        .activity_bar
                        .model
                        .items
                        .iter()
                        .position(|i| i.id == rest)
                        .map(|idx| {
                            self.view.activity_bar.set_active_index(idx);
                            self.view.activity_bar.model.items[idx]
                                .view_container_id
                                .clone()
                        });
                    if let Some(vid) = view_id {
                        self.view.layout.set_sidebar_view(&vid);
                        self.view.layout.mutate(|l| l.sidebar_visible = true);
                        self.view.focused_region = FocusedRegion::Sidebar;
                        self.sync_focus_context_keys();
                        return true;
                    }
                }
                if let Some(rest) = target_id.strip_prefix("statusBar.") {
                    let cmd_opt = self
                        .view
                        .status_bar
                        .model
                        .left_items()
                        .into_iter()
                        .chain(self.view.status_bar.model.right_items())
                        .find(|i| i.id == rest)
                        .and_then(|i| i.command.clone());
                    if let Some(cmd) = cmd_opt {
                        self.execute_command_from_dispatch(&cmd);
                        self.handle_builtin_command_effects(&cmd);
                        return true;
                    }
                }
                if let Some(rest) = target_id.strip_prefix("notifications.") {
                    if let Some(id_part) = rest
                        .strip_prefix("toast.")
                        .or_else(|| rest.strip_prefix("modal."))
                    {
                        if let Some((notif_id, _)) = id_part.rsplit_once(".dismiss") {
                            if notif_id.starts_with("builtin:") {
                                self.view.notifications.dismiss_local(notif_id);
                                return true;
                            }
                        }
                    }
                }
                if target_id.ends_with("-find-next") {
                    if let Some(ed) = self.view.editor_area.active_editor_mut() {
                        ed.find_next();
                        return true;
                    }
                } else if target_id.ends_with("-find-prev") {
                    if let Some(ed) = self.view.editor_area.active_editor_mut() {
                        ed.find_prev();
                        return true;
                    }
                } else if target_id.ends_with("-find-close") {
                    if let Some(ed) = self.view.editor_area.active_editor_mut() {
                        ed.close_find();
                        return true;
                    }
                }
                self.focus_region_for_a11y_id(&target_id)
            }
            AccessibilityAction::Expand { target_id } => {
                if target_id.contains("sidebar") {
                    self.view.layout.mutate(|l| l.sidebar_visible = true);
                    self.sync_focus_context_keys();
                    return true;
                }
                false
            }
            AccessibilityAction::Collapse { target_id } => {
                if target_id.contains("sidebar") {
                    self.view.layout.mutate(|l| l.sidebar_visible = false);
                    self.sync_focus_context_keys();
                    return true;
                }
                false
            }
            AccessibilityAction::SetValue { target_id, value } => {
                if target_id == "commandPalette.input" {
                    if let Some(palette) = &mut self.view.command_palette {
                        palette.model.query = value;
                        palette.model.refilter();
                        return true;
                    }
                }
                false
            }
            AccessibilityAction::SetTextSelection { .. } => {
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
                true
            }
        }
    }

    /// Dispatch a rich AccessKit [`ExtendedAccessibilityAction`] mapped via
    /// `AccessKitBridge::map_extended_action_request`.
    pub fn dispatch_extended_accessibility_action(
        &mut self,
        action: ExtendedAccessibilityAction,
    ) -> bool {
        match action {
            ExtendedAccessibilityAction::Core(core) => self.dispatch_accessibility_action(core),
            ExtendedAccessibilityAction::Blur { .. } => {
                self.sync_focus_context_keys();
                true
            }
            ExtendedAccessibilityAction::Increment { target_id } => {
                if target_id == "workbench.accessibleView" && self.accessible_view.is_open() {
                    return self.accessible_view.move_down();
                }
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.scroll_top = (ed.scroll_top + 20.0).max(0.0);
                    return true;
                }
                false
            }
            ExtendedAccessibilityAction::Decrement { target_id } => {
                if target_id == "workbench.accessibleView" && self.accessible_view.is_open() {
                    return self.accessible_view.move_up();
                }
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.scroll_top = (ed.scroll_top - 20.0).max(0.0);
                    return true;
                }
                false
            }
            ExtendedAccessibilityAction::ShowTooltip { .. } => {
                self.handle_builtin_command_effects("editor.action.showHover");
                true
            }
            ExtendedAccessibilityAction::HideTooltip { .. } => {
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.clear_lsp_hover();
                    return true;
                }
                false
            }
            ExtendedAccessibilityAction::ReplaceSelectedText { target_id, text } => {
                if target_id == "commandPalette.input" {
                    if let Some(palette) = &mut self.view.command_palette {
                        palette.model.query = text;
                        palette.model.refilter();
                        return true;
                    }
                    return false;
                }
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.insert_text(&text);
                    return true;
                }
                false
            }
            ExtendedAccessibilityAction::ScrollUp { target_id } => {
                if target_id == "workbench.accessibleView" && self.accessible_view.is_open() {
                    return self.accessible_view.page_up();
                }
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.scroll_top = (ed.scroll_top - 60.0).max(0.0);
                    return true;
                }
                false
            }
            ExtendedAccessibilityAction::ScrollDown { target_id } => {
                if target_id == "workbench.accessibleView" && self.accessible_view.is_open() {
                    return self.accessible_view.page_down();
                }
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.scroll_top = (ed.scroll_top + 60.0).max(0.0);
                    return true;
                }
                false
            }
            ExtendedAccessibilityAction::ScrollLeft { .. } => {
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.scroll_left = (ed.scroll_left - 40.0).max(0.0);
                    return true;
                }
                false
            }
            ExtendedAccessibilityAction::ScrollRight { .. } => {
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.scroll_left = (ed.scroll_left + 40.0).max(0.0);
                    return true;
                }
                false
            }
            ExtendedAccessibilityAction::ScrollToPoint { x, y, .. }
            | ExtendedAccessibilityAction::SetScrollOffset { x, y, .. } => {
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    if x.is_finite() {
                        ed.scroll_left = (x as f32).max(0.0);
                    }
                    if y.is_finite() {
                        ed.scroll_top = (y as f32).max(0.0);
                    }
                    return true;
                }
                false
            }
            ExtendedAccessibilityAction::ShowContextMenu { target_id } => {
                self.focus_region_for_a11y_id(&target_id)
            }
            ExtendedAccessibilityAction::CustomAction {
                target_id,
                action_id,
            } => {
                if target_id == "workbench.accessibleView" {
                    return match action_id {
                        1 => self.accessible_view.show_next_item(),
                        2 => self.accessible_view.show_previous_item(),
                        _ => self.accessible_view.close().is_some(),
                    };
                }
                self.focus_region_for_a11y_id(&target_id)
            }
        }
    }

    /// Update live AccessKit adapter attach/detach status inside `screen_reader_mode`.
    pub fn set_accesskit_active(&mut self, active: bool) -> bool {
        let changed = self.screen_reader_mode.set_accesskit_active(active);
        let is_sr = self.screen_reader_mode.is_active();
        self.context_keys.set_bool("accessibilityModeEnabled", is_sr);
        if changed && is_sr {
            let notice = self.localizer.chrome("accessibility.screenReaderDetected");
            self.view.announce_live(notice);
        }
        changed
    }

    /// Emit an [`AccessibilitySignal`] through the configured signal service and live region.
    pub fn emit_accessibility_signal(
        &mut self,
        signal: AccessibilitySignal,
        user_gesture: bool,
        custom_announcement: Option<&str>,
    ) -> bool {
        let sr = self.screen_reader_mode.is_active();
        if let Some(event) =
            self.accessibility_signals
                .play_signal(signal, sr, user_gesture, custom_announcement)
        {
            if let Some(text) = event.announcement {
                self.view.announce_live(text);
            }
            true
        } else {
            false
        }
    }

    /// Drain queued user answers to `remote_explorer.pending_ssh_prompt`.
    pub fn take_ssh_auth_responses(&mut self) -> Vec<Option<String>> {
        std::mem::take(&mut self.pending_ssh_auth_responses)
    }

    /// Submit a user answer (`Some(text)` or `None` to cancel) for the pending SSH auth prompt.
    pub fn submit_ssh_auth_response(&mut self, answer: Option<String>) {
        self.view.remote_explorer.pending_ssh_prompt = None;
        self.pending_ssh_auth_responses.push(answer);
    }

    /// Discover installed VS Code language packs (`ms-ceintl.vscode-language-pack-*`) under
    /// `extensions_dir` and activate any pack matching the current locale.
    pub fn discover_language_packs(&mut self, extensions_dir: &Path) -> usize {
        let count = self.localizer.discover_language_packs_in_dir(extensions_dir);
        if count > 0 {
            let _ = self.localizer.activate_registered_pack_for_locale();
        }
        count
    }

    /// Open or refresh the Accessible View (`Alt+F2`) from the currently focused region.
    fn open_accessible_view(&mut self) {
        let title = self.localizer.chrome("accessibility.accessibleViewTitle");
        let mut items: Vec<AccessibleViewContent> = Vec::new();
        if let Some(ed) = self.view.editor_area.active_editor() {
            if let Some(hover) = &ed.lsp_hover {
                if !hover.contents.trim().is_empty() {
                    items.push(
                        AccessibleViewContent::from_text(
                            "accessibleView.hover",
                            AccessibleViewKind::Hover,
                            format!("{title}: Hover"),
                            &hover.contents,
                        )
                        .with_help_hint("Use Up/Down to read lines, Alt+]/Alt+[ to cycle items."),
                    );
                }
            }
            let help = ed.accessibility_help_text();
            items.push(
                AccessibleViewContent::from_text(
                    "accessibleView.editor",
                    AccessibleViewKind::Notification,
                    format!("{title}: Editor"),
                    &help,
                )
                .with_source_node_id("workbench.editor"),
            );
        }
        if let Some(term) = self.view.terminal_panel.manager.active_terminal() {
            let text: String = term
                .lines
                .iter()
                .rev()
                .take(100)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if !text.trim().is_empty() {
                items.push(
                    AccessibleViewContent::from_text(
                        "accessibleView.terminal",
                        AccessibleViewKind::Terminal,
                        format!("{title}: Terminal"),
                        &text,
                    )
                    .with_source_node_id("workbench.panel.terminal"),
                );
            }
        }
        if items.is_empty() {
            items.push(AccessibleViewContent::from_text(
                "accessibleView.empty",
                AccessibleViewKind::Notification,
                title.clone(),
                "No inspectable hover, terminal, or diagnostic content available.",
            ));
        }
        let item_count = items.len();
        self.accessible_view.open_items(items, 0);
        self.context_keys.set_bool("accessibleViewIsShown", true);
        let summary = self
            .accessible_view
            .screen_reader_summary()
            .unwrap_or_else(|| {
                self.localizer.chrome_icu(
                    "accessibility.accessibleViewTitle",
                    &serde_json::json!({ "count": item_count }),
                )
            });
        self.view.announce_live(summary.clone());
        self.view
            .notifications
            .push_builtin_info("builtin:accessibleView", &summary, &[]);
    }

    fn focus_region_for_a11y_id(&mut self, target_id: &str) -> bool {
        if target_id.starts_with("workbench.sidebar") || target_id.contains("sidebar") {
            self.view.focused_region = FocusedRegion::Sidebar;
        } else if target_id.starts_with("workbench.panel")
            || target_id.contains("terminal")
            || target_id.contains("output")
        {
            self.view.focused_region = FocusedRegion::Panel;
        } else if target_id.starts_with("workbench.commandPalette")
            || target_id.starts_with("commandPalette.")
        {
            self.view.focused_region = FocusedRegion::CommandPalette;
        } else {
            self.view.focused_region = FocusedRegion::Editor;
        }
        self.sync_focus_context_keys();
        true
    }

    pub fn accessibility_tree(&self, bounds: Rect) -> AccessibilityTree {
        self.sync_for_render();
        let mut tree = self.view.accessibility_tree(bounds, &self.font_metrics);
        if let Some(node) = self.accessible_view.to_accessible_node(bounds) {
            tree.root.children.push(node);
        }
        tree
    }

    fn current_theme_sync_key(&self) -> ThemeSyncKey {
        (
            self.config.get::<String>("workbench.colorTheme"),
            self.config.get::<bool>("window.autoDetectHighContrast"),
            self.config
                .get::<String>("workbench.preferredHighContrastColorTheme"),
            self.config
                .get::<String>("workbench.preferredHighContrastLightColorTheme"),
            self.config.get::<bool>("window.autoDetectColorScheme"),
            self.config
                .get::<String>("workbench.preferredDarkColorTheme"),
            self.config
                .get::<String>("workbench.preferredLightColorTheme"),
            self.config.get_value("workbench.iconTheme"),
            self.config.get::<String>("workbench.productIconTheme"),
            self.config.get_value("editor.tokenColorCustomizations"),
            self.config.get_value("editor.semanticTokenColorCustomizations"),
        )
    }

    /// Configured `window.titleBarStyle` (`Custom` or `Native`).
    pub fn title_bar_style(&self) -> TitleBarStyle {
        self.config
            .get::<String>("window.titleBarStyle")
            .map(|s| TitleBarStyle::from_config_str(&s))
            .unwrap_or(TitleBarStyle::Custom)
    }

    /// Enables config-driven `window.titleBarStyle` visibility and macOS traffic-light insets for desktop windows.
    pub fn enable_desktop_title_bar_management(&mut self) {
        self.manage_title_bar_from_config = true;
        let style = self.title_bar_style();
        self.last_title_bar_style = style;
        self.apply_title_bar_style(style);
        self.sync_window_title();
    }

    fn apply_title_bar_style(&mut self, style: TitleBarStyle) {
        match style {
            TitleBarStyle::Native => {
                self.view.layout.mutate(|l| l.title_bar_visible = false);
            }
            TitleBarStyle::Custom => {
                if !self.view.layout.zen_mode {
                    self.view.layout.mutate(|l| l.title_bar_visible = true);
                }
                if cfg!(target_os = "macos") {
                    self.view.title_bar.configure_for_macos_custom();
                } else {
                    self.view.title_bar.configure_for_standard_custom();
                }
            }
        }
    }

    /// Updates the OS dark/light appearance hint and re-applies `window.autoDetectColorScheme`.
    pub fn apply_os_theme_changed(&mut self, is_dark: bool) -> bool {
        if self.os_is_dark == Some(is_dark) {
            return false;
        }
        self.os_is_dark = Some(is_dark);
        self.last_synced_theme_key = None;
        self.sync_configuration();
        true
    }

    /// Returns `true` if the currently active editor tab has unsaved modifications.
    pub fn is_active_editor_dirty(&self) -> bool {
        let active_gid = self.view.editor_area.model.active_group_id();
        let Some(tab) = self.view.editor_area.model.current_group_ref().active_tab() else {
            return false;
        };
        if tab.is_dirty {
            return true;
        }
        self.view
            .editor_area
            .editor_for_group(active_gid, &tab.uri)
            .is_some_and(|ed| ed.is_dirty())
    }

    /// Computes the formatted window title using `window.title` and `window.titleSeparator`.
    pub fn formatted_window_title(&self) -> String {
        let template = self
            .config
            .get::<String>("window.title")
            .unwrap_or_else(|| "${activeEditorShort}${separator}${rootName}".to_string());
        let separator = self
            .config
            .get::<String>("window.titleSeparator")
            .unwrap_or_else(|| " - ".to_string());

        let active_tab = self.view.editor_area.model.current_group_ref().active_tab();
        let dirty = self.is_active_editor_dirty();

        let active_editor_short = active_tab
            .map(|t| t.title.clone())
            .unwrap_or_default();
        let active_path = active_tab.and_then(|t| {
            if rustcode_platform::is_file_uri(&t.uri) || !t.uri.contains("://") {
                Some(rustcode_platform::file_uri_to_path(&t.uri))
            } else {
                None
            }
        });
        let active_editor_long = active_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| active_editor_short.clone());
        let active_editor_medium = active_path
            .as_ref()
            .and_then(|p| {
                self.view
                    .workspace
                    .folders
                    .iter()
                    .find_map(|f| f.relative_path(p).map(|rel| rel.display().to_string()))
            })
            .unwrap_or_else(|| active_editor_long.clone());
        let active_folder_short = active_path
            .as_ref()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();

        let root_name = if !self.view.workspace.folders.is_empty()
            || !self.view.workspace.name.trim().is_empty()
        {
            self.view.workspace.name.clone()
        } else {
            String::new()
        };
        let root_path = self
            .view
            .workspace
            .folders
            .first()
            .map(|f| f.path.display().to_string())
            .unwrap_or_default();
        let remote_name = self.remote_label.clone().unwrap_or_default();

        format_window_title(
            &template,
            &separator,
            &WindowTitleContext {
                active_editor_short: &active_editor_short,
                active_editor_medium: &active_editor_medium,
                active_editor_long: &active_editor_long,
                active_folder_short: &active_folder_short,
                root_name: &root_name,
                root_path: &root_path,
                app_name: "RustCode",
                remote_name: &remote_name,
                dirty,
            },
        )
    }

    /// Synchronizes `self.view.title_bar.title` with the current `window.title` result.
    pub fn sync_window_title(&mut self) {
        let _ = self.sync_window_title_changed();
    }

    fn sync_window_title_changed(&mut self) -> bool {
        let next = self.formatted_window_title();
        if self.view.title_bar.title != next {
            self.view.title_bar.title = next;
            true
        } else {
            false
        }
    }

    /// Colours of the active theme with `workbench.colorCustomizations` applied.
    pub fn theme_styles(&self) -> WorkbenchThemeStyles {
        let current = self.theme.current();
        let cfg_rev = self.config.revision();
        {
            let cache = self.cached_theme_styles.lock();
            if let Some((name, kind, rev, styles)) = cache.as_ref() {
                if *rev == cfg_rev && *kind == current.kind && name == &current.name {
                    return styles.clone();
                }
            }
        }
        let mut styles = match self.config.get_value("workbench.colorCustomizations") {
            Some(custom) if custom.as_object().is_some_and(|map| !map.is_empty()) => {
                WorkbenchThemeStyles::from_theme(&current.with_customizations(&custom))
            }
            _ => WorkbenchThemeStyles::from_theme(current),
        };
        self.apply_modern_ui_settings(&mut styles.modern);
        *self.cached_theme_styles.lock() =
            Some((current.name.clone(), current.kind, cfg_rev, styles.clone()));
        styles
    }

    /// Copy the `workbench.experimental.modernUI*` settings into the theme's Modern UI state.
    fn apply_modern_ui_settings(&self, modern: &mut rustcode_platform::render::ModernUi) {
        let flag = |key: &str, default: bool| self.config.get::<bool>(key).unwrap_or(default);
        let is = |key: &str, value: &str| self.config.get::<String>(key).as_deref() == Some(value);
        modern.enabled = flag("workbench.experimental.modernUI", true);
        modern.compact = modern.enabled && is("window.density.layout", "compact");
        modern.uppercase_headers =
            flag("workbench.experimental.modernUIUppercaseViewHeaders", false);
        modern.pill_tabs = is("workbench.experimental.modernUIEditorTabStyle", "pill");
    }

    /// `explorer.fileNesting.patterns` when nesting is enabled.
    fn nesting_patterns(&self) -> Vec<(String, Vec<String>)> {
        let enabled = self
            .config
            .get::<bool>("explorer.fileNesting.enabled")
            .unwrap_or(false);
        if !enabled {
            return Vec::new();
        }
        let Some(patterns) = self.config.get_value("explorer.fileNesting.patterns") else {
            return Vec::new();
        };
        patterns
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(parent, children)| {
                let children = children
                    .as_str()?
                    .split(',')
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty())
                    .collect();
                Some((parent.clone(), children))
            })
            .collect()
    }

    /// Apply `workbench.iconTheme` and `workbench.productIconTheme` to every view that draws
    /// file/folder icons and Codicon product glyphs.
    fn sync_file_icons(&mut self) {
        match self.config.get_value("workbench.iconTheme") {
            Some(serde_json::Value::Null) => {
                self.theme.clear_icon_theme();
            }
            Some(serde_json::Value::String(id)) if !id.trim().is_empty() => {
                let _ = self.theme.set_icon_theme(&id);
            }
            _ => {}
        }
        if let Some(prod_id) = self.config.get::<String>("workbench.productIconTheme") {
            if prod_id.eq_ignore_ascii_case("Default") || prod_id.trim().is_empty() {
                set_active_product_icon_theme(None);
            } else {
                let _ = self.theme.set_product_icon_theme(&prod_id);
                set_active_product_icon_theme(
                    self.theme.active_product_icon_theme().cloned().map(Arc::new),
                );
            }
        } else {
            set_active_product_icon_theme(
                self.theme.active_product_icon_theme().cloned().map(Arc::new),
            );
        }

        let icons: FileIcons = IconThemeRenderer::from_theme_service(&self.theme, 1.0);
        self.view.explorer.file_icons = icons.clone();
        self.view.search_view.file_icons = icons.clone();
        self.view.scm_view.file_icons = icons.clone();
        self.view.editor_area.file_icons = icons.clone();
        self.view.editor_area.breadcrumbs.file_icons = icons.clone();
        for bar in self.view.editor_area.group_breadcrumbs.values_mut() {
            bar.file_icons = icons.clone();
        }
        if let Some(palette) = self.view.command_palette.as_mut() {
            palette.file_icons = icons;
        }
    }

    pub fn sync_configuration(&mut self) {
        self.view.cached_config = Some(self.config.clone());
        let support_str = self
            .config
            .get::<String>("editor.accessibilitySupport")
            .unwrap_or_else(|| "auto".to_string());
        let support = AccessibilitySupport::from_config_str(&support_str);
        self.screen_reader_mode.set_support(support);
        self.screen_reader_mode.refresh_os_detection();
        self.context_keys.set_bool(
            "accessibilityModeEnabled",
            self.screen_reader_mode.is_active(),
        );
        self.accessibility_signals.sync_from_config(&self.config);
        self.view.editor_area.preview_enabled = self
            .config
            .get::<bool>("workbench.editor.enablePreview")
            .unwrap_or(true);
        self.sync_hot_exit_config();
        let theme_key = Some(self.current_theme_sync_key());
        if theme_key != self.last_synced_theme_key {
            self.last_synced_theme_key = theme_key;
            let _ = self.theme.sync_with_configuration_and_os_appearance(
                &self.config,
                rustcode_platform::detect_os_high_contrast(),
                self.os_is_dark,
            );
            let active_theme = self.theme.resolved_theme_for_config(&self.config);
            self.view.editor_area.set_theme_on_all_views(&active_theme);
        }
        self.sync_file_icons();
        self.view.explorer.file_nesting = self.nesting_patterns();
        self.view.explorer.compact_folders = self
            .config
            .get::<bool>("explorer.compactFolders")
            .unwrap_or(true);
        self.view.explorer.sticky_scroll = self
            .config
            .get::<bool>("workbench.tree.enableStickyScroll")
            .unwrap_or(true);
        self.view.explorer.sticky_scroll_max = self
            .config
            .get::<u64>("workbench.tree.stickyScrollMaxItemCount")
            .map_or(7, |count| count.max(1) as usize);
        self.view.pointer_hover.sash_hover_delay = self
            .config
            .get::<u64>("workbench.sash.hoverDelay")
            .map(std::time::Duration::from_millis);
        if self.manage_title_bar_from_config {
            let style = self.title_bar_style();
            if style != self.last_title_bar_style {
                self.last_title_bar_style = style;
                self.apply_title_bar_style(style);
            }
        }
        let default_a11y = self
            .config
            .get::<String>("editor.accessibilitySupport")
            .map(|s| AccessibilitySupport::from_config_str(&s))
            .unwrap_or(AccessibilitySupport::Auto);
        let default_minimap = self
            .config
            .get::<bool>("editor.minimap.enabled")
            .unwrap_or(true);
        let default_word_wrap = self
            .config
            .get::<String>("editor.wordWrap")
            .map(|s| WordWrapMode::from_config_str(&s))
            .unwrap_or(WordWrapMode::Off);
        let default_wrap_col = self
            .config
            .get::<usize>("editor.wordWrapColumn")
            .unwrap_or(80)
            .max(1);
        let default_tab_size = self
            .config
            .get::<usize>("editor.tabSize")
            .unwrap_or(4)
            .clamp(1, 16);
        let default_insert_spaces = self
            .config
            .get::<bool>("editor.insertSpaces")
            .unwrap_or(true);
        let default_sticky_scroll = self
            .config
            .get::<bool>("editor.stickyScroll.enabled")
            .unwrap_or(true);
        let default_sticky_max = self
            .config
            .get::<usize>("editor.stickyScroll.maxLineCount")
            .unwrap_or(5)
            .clamp(1, 20);
        let default_bracket_colors = self
            .config
            .get::<bool>("editor.bracketPairColorization.enabled")
            .unwrap_or(true);
        let default_bracket_guides = self
            .config
            .get::<bool>("editor.guides.bracketPairs")
            .unwrap_or(true);
        let active_path: Option<PathBuf> = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .and_then(|t| {
                if rustcode_platform::is_file_uri(&t.uri) || !t.uri.contains("://") {
                    Some(rustcode_platform::file_uri_to_path(&t.uri))
                } else {
                    None
                }
            });
        let breadcrumbs_enabled = self
            .config
            .get_for_resource::<bool>("breadcrumbs.enabled", active_path.as_deref())
            .unwrap_or(true);

        self.view.editor_area.set_minimap_enabled(default_minimap);
        self.view.editor_area.set_word_wrap(default_word_wrap);
        self.view.editor_area.set_word_wrap_column(default_wrap_col);
        let config = &self.config;
        self.view.editor_area.for_each_editor_mut(|_, editor| {
            let doc_path = editor
                .document
                .as_ref()
                .and_then(|d| d.read().path.clone());
            let enabled = config
                .get_for_resource::<bool>("editor.minimap.enabled", doc_path.as_deref())
                .unwrap_or(default_minimap);
            editor.set_minimap_enabled(enabled);
            let wrap_mode = config
                .get_for_resource::<String>("editor.wordWrap", doc_path.as_deref())
                .map(|s| WordWrapMode::from_config_str(&s))
                .unwrap_or(default_word_wrap);
            editor.set_word_wrap(wrap_mode);
            let wrap_col = config
                .get_for_resource::<usize>("editor.wordWrapColumn", doc_path.as_deref())
                .unwrap_or(default_wrap_col)
                .max(1);
            editor.set_word_wrap_column(wrap_col);
            let lang_id = editor
                .document
                .as_ref()
                .map(|d| d.read().language_id.clone());
            let lang = lang_id.as_deref();
            let tab_size = config
                .get_for_language::<usize>("editor.tabSize", doc_path.as_deref(), lang)
                .unwrap_or(default_tab_size)
                .clamp(1, 16);
            let insert_spaces = config
                .get_for_language::<bool>("editor.insertSpaces", doc_path.as_deref(), lang)
                .unwrap_or(default_insert_spaces);
            let detect = config
                .get_for_language::<bool>("editor.detectIndentation", doc_path.as_deref(), lang)
                .unwrap_or(true);
            editor.apply_indentation_settings(tab_size, insert_spaces, detect);
            let sticky = config
                .get_for_resource::<bool>("editor.stickyScroll.enabled", doc_path.as_deref())
                .unwrap_or(default_sticky_scroll);
            editor.set_sticky_scroll_enabled(sticky);
            let sticky_max = config
                .get_for_resource::<usize>("editor.stickyScroll.maxLineCount", doc_path.as_deref())
                .unwrap_or(default_sticky_max)
                .clamp(1, 20);
            editor.set_sticky_scroll_max_lines(sticky_max);
            let bracket_colors = config
                .get_for_resource::<bool>(
                    "editor.bracketPairColorization.enabled",
                    doc_path.as_deref(),
                )
                .unwrap_or(default_bracket_colors);
            editor.set_bracket_pair_colorization(bracket_colors);
            editor.folding_controls = config
                .get_for_resource::<String>("editor.showFoldingControls", doc_path.as_deref())
                .map(|v| rustcode_editor::view::FoldingControls::from_setting(&v))
                .unwrap_or_default();
            let bracket_guides = config
                .get_for_resource::<bool>("editor.guides.bracketPairs", doc_path.as_deref())
                .unwrap_or(default_bracket_guides);
            editor.set_bracket_pair_guides(bracket_guides);
            let a11y_support = config
                .get_for_resource::<String>("editor.accessibilitySupport", doc_path.as_deref())
                .map(|s| AccessibilitySupport::from_config_str(&s))
                .unwrap_or(default_a11y);
            editor.accessibility_support = a11y_support;
        });
        self.view
            .editor_area
            .set_breadcrumbs_enabled(breadcrumbs_enabled);
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));

        #[cfg(windows)]
        let shell_setting_key = "terminal.integrated.shell.windows";
        #[cfg(target_os = "macos")]
        let shell_setting_key = "terminal.integrated.shell.osx";
        #[cfg(not(any(windows, target_os = "macos")))]
        let shell_setting_key = "terminal.integrated.shell.linux";

        // Deprecated `terminal.integrated.shell.<os>`: only a non-empty value overrides the
        // default profile (`terminal.integrated.defaultProfile.<os>`).
        self.view.terminal_panel.default_shell = self
            .config
            .get_for_resource::<String>(shell_setting_key, active_path.as_deref())
            .filter(|s| !s.trim().is_empty());

        let blame_setting = self
            .config
            .get_for_resource::<bool>("git.blame.editorDecoration.enabled", active_path.as_deref())
            .unwrap_or(false);
        self.inline_blame_enabled = self.inline_blame_override.unwrap_or(blame_setting);
        self.blame_statusbar_enabled = self
            .config
            .get_for_resource::<bool>("git.blame.statusBarItem.enabled", active_path.as_deref())
            .unwrap_or(true);
        let inline_enabled = self.inline_blame_enabled;
        let smooth_scrolling = self
            .config
            .get::<bool>("editor.smoothScrolling")
            .unwrap_or(false);
        let tab_focus_mode = self.tab_focus_mode;
        self.view.editor_area.for_each_editor_mut(|_, ed| {
            ed.set_inline_blame_enabled(inline_enabled);
            ed.smooth_scrolling = smooth_scrolling;
            ed.set_tab_focus_mode(tab_focus_mode);
        });
        self.sync_auto_save_config();
        self.sync_phase4_editor_settings();
        self.sync_phase5_configuration();
        self.sync_parity_configuration();
        self.sync_font_and_zoom_config();
        self.sync_terminal_settings();
        // Shell tasks run in the default profile's shell, as in VS Code.
        self.task_runner.configured_shell = self.view.terminal_panel.default_shell_launch().0;
        self.sync_terminal_theme_palette();
        self.apply_theme_to_all_webviews();
        self.sync_window_title();
        self.sync_live_status_bar_items();
        self.sync_trust_banner_from_config();
        if self.config.revision() != self.synced_config_revision {
            self.notify_lsp_configuration_changed();
        }
        self.synced_config_revision = self.config.revision();
        self.last_config_sync_fingerprint = Some(self.current_config_sync_fingerprint());
    }

    fn current_config_sync_fingerprint(
        &self,
    ) -> (u64, usize, Option<String>, Option<bool>, bool, bool, String) {
        let active_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());
        let editor_count = self.view.editor_area.editors.len()
            + self.view.editor_area.split_editors.len();
        (
            self.config.revision(),
            editor_count,
            active_uri,
            self.os_is_dark,
            self.is_workspace_trusted(),
            self.manage_title_bar_from_config,
            self.theme.current().name.clone(),
        )
    }

    fn sync_configuration_if_needed(&mut self) -> bool {
        let fp = self.current_config_sync_fingerprint();
        if self.last_config_sync_fingerprint.as_ref() == Some(&fp) {
            return false;
        }
        self.sync_configuration();
        true
    }

    fn sync_font_and_zoom_config(&mut self) {
        let measurer = self.text_measurer.clone();

        let ui_family = default_ui_font_family();
        self.ui_font_metrics = FontMetrics::from_configured(
            ui_family,
            UI_FONT_SIZE_DEFAULT,
            0.0,
            400,
            0.0,
            FontLigatures::Disabled,
            measurer.clone(),
        );

        let editor_family = self
            .config
            .get::<String>("editor.fontFamily")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_monospace_font_family().to_string());
        let editor_size = self
            .config
            .get::<f64>("editor.fontSize")
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(EDITOR_FONT_SIZE_DEFAULT);
        let editor_line_height = self
            .config
            .get::<f64>("editor.lineHeight")
            .map(|v| v as f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let editor_weight = self
            .config
            .get_value("editor.fontWeight")
            .map(|v| parse_font_weight_value(&v))
            .unwrap_or(400);
        let editor_letter_spacing = self
            .config
            .get::<f64>("editor.letterSpacing")
            .map(|v| v as f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let editor_ligatures = self
            .config
            .get_value("editor.fontLigatures")
            .map(|v| parse_font_ligatures_value(&v))
            .unwrap_or(FontLigatures::Disabled);

        // The Output panel's log is drawn in the editor font, as VS Code's Output view.
        self.view.output_panel.log_font_family = Some(editor_family.clone());
        self.font_metrics = FontMetrics::from_configured(
            &editor_family,
            editor_size,
            editor_line_height,
            editor_weight,
            editor_letter_spacing,
            editor_ligatures,
            measurer.clone(),
        );

        let terminal_family = self
            .config
            .get::<String>("terminal.integrated.fontFamily")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| editor_family.clone());
        let terminal_size = self
            .config
            .get::<f64>("terminal.integrated.fontSize")
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(editor_size);
        let terminal_line_height = self
            .config
            .get::<f64>("terminal.integrated.lineHeight")
            .map(|v| v as f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let terminal_weight = self
            .config
            .get_value("terminal.integrated.fontWeight")
            .map(|v| parse_font_weight_value(&v))
            .unwrap_or(400);
        let terminal_letter_spacing = self
            .config
            .get::<f64>("terminal.integrated.letterSpacing")
            .map(|v| v as f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);

        self.terminal_font_metrics = FontMetrics::from_configured(
            &terminal_family,
            terminal_size,
            terminal_line_height,
            terminal_weight,
            terminal_letter_spacing,
            FontLigatures::Disabled,
            measurer,
        );

        self.view.ui_font_metrics = Some(self.ui_font_metrics.clone());
        self.view.terminal_font_metrics = Some(self.terminal_font_metrics.clone());

        let cfg_zoom = self
            .config
            .get::<f64>("window.zoomLevel")
            .map(|v| v as f32)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
            .clamp(-5.0, 5.0);
        if (cfg_zoom - self.last_synced_zoom_config).abs() > f32::EPSILON {
            self.last_synced_zoom_config = cfg_zoom;
            self.view.layout.mutate(|l| l.zoom_level = cfg_zoom);
        }
    }

    pub fn open_settings(&mut self) {
        self.view.open_settings(Some(self.config.clone()));
        let ws_folders: Vec<(String, PathBuf)> = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| (f.name.clone(), f.path.clone()))
            .collect();
        let ws_settings_path = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.join(".vscode").join("settings.json"));
        if let Some(sv) = self
            .view
            .editor_area
            .settings_views
            .get_mut("rustcode://settings")
        {
            sv.set_settings_path(self.user_settings_path.clone());
            sv.set_workspace_settings_path(ws_settings_path);
            sv.set_workspace_folders(ws_folders);
            if !self.contributed_settings_items.is_empty() {
                sv.state
                    .register_extension_settings(self.contributed_settings_items.clone());
            }
            sv.sync_from_config(&self.config);
        }
        self.sync_focus_context_keys();
        self.sync_configuration();
    }

    pub fn new_untitled_notebook(&mut self) {
        self.view.new_untitled_notebook();
        self.sync_focus_context_keys();
        self.sync_configuration();
    }

    fn sync_focus_context_keys(&mut self) {
        let panel_open = self.view.layout.panel_visible;
        let trusted = self.trust_service.is_workspace_trusted();
        let notebook_active = self.view.focused_region == FocusedRegion::Editor
            && self.view.editor_area.active_notebook().is_some();
        let key = (
            self.view.focused_region,
            panel_open,
            self.view.layout.active_panel_tab.clone(),
            notebook_active,
            trusted,
        );
        if self.last_focus_context_key.as_ref() == Some(&key) {
            return;
        }
        self.last_focus_context_key = Some(key);
        match self.view.focused_region {
            FocusedRegion::Editor => {
                self.context_keys.set_bool("editorTextFocus", true);
                self.context_keys.set_bool("sideBarFocus", false);
                self.context_keys.set_bool("panelFocus", false);
                self.context_keys.set_bool("terminalFocus", false);
                self.context_keys.set_bool("statusBarFocused", false);
                self.context_keys.set_bool("activityBarFocus", false);
                self.context_keys.set_bool("inCommandPalette", false);
                self.context_keys
                    .set_bool("notebookEditorFocused", notebook_active);
            }
            FocusedRegion::Sidebar => {
                self.context_keys.set_bool("editorTextFocus", false);
                self.context_keys.set_bool("sideBarFocus", true);
                self.context_keys.set_bool("panelFocus", false);
                self.context_keys.set_bool("terminalFocus", false);
                self.context_keys.set_bool("statusBarFocused", false);
                self.context_keys.set_bool("activityBarFocus", false);
                self.context_keys.set_bool("inCommandPalette", false);
                self.context_keys.set_bool("notebookEditorFocused", false);
            }
            FocusedRegion::Panel => {
                let in_terminal = panel_open && self.view.layout.active_panel_tab == "terminal";
                self.context_keys.set_bool("editorTextFocus", false);
                self.context_keys.set_bool("sideBarFocus", false);
                self.context_keys.set_bool("panelFocus", panel_open);
                self.context_keys.set_bool("terminalFocus", in_terminal);
                self.context_keys.set_bool("statusBarFocused", false);
                self.context_keys.set_bool("activityBarFocus", false);
                self.context_keys.set_bool("inCommandPalette", false);
                self.context_keys.set_bool("notebookEditorFocused", false);
            }
            FocusedRegion::StatusBar => {
                self.context_keys.set_bool("editorTextFocus", false);
                self.context_keys.set_bool("sideBarFocus", false);
                self.context_keys.set_bool("panelFocus", false);
                self.context_keys.set_bool("terminalFocus", false);
                self.context_keys.set_bool("statusBarFocused", true);
                self.context_keys.set_bool("activityBarFocus", false);
                self.context_keys.set_bool("inCommandPalette", false);
                self.context_keys.set_bool("notebookEditorFocused", false);
            }
            FocusedRegion::ActivityBar => {
                self.context_keys.set_bool("editorTextFocus", false);
                self.context_keys.set_bool("sideBarFocus", false);
                self.context_keys.set_bool("panelFocus", false);
                self.context_keys.set_bool("terminalFocus", false);
                self.context_keys.set_bool("statusBarFocused", false);
                self.context_keys.set_bool("activityBarFocus", true);
                self.context_keys.set_bool("inCommandPalette", false);
                self.context_keys.set_bool("notebookEditorFocused", false);
            }
            FocusedRegion::CommandPalette => {
                self.context_keys.set_bool("editorTextFocus", false);
                self.context_keys.set_bool("sideBarFocus", false);
                self.context_keys.set_bool("panelFocus", false);
                self.context_keys.set_bool("terminalFocus", false);
                self.context_keys.set_bool("statusBarFocused", false);
                self.context_keys.set_bool("activityBarFocus", false);
                self.context_keys.set_bool("inCommandPalette", true);
                self.context_keys.set_bool("notebookEditorFocused", false);
            }
        }
        self.context_keys.set_bool("isWorkspaceTrusted", trusted);
        self.sync_live_context_keys();
        self.view.cached_context_keys = Some(self.context_keys.clone());
    }

    /// Context keys that VS Code's default `when` clauses read, refreshed before a key is
    /// looked up. `scripts/generate-keymaps.js` lists the same keys.
    fn sync_when_context_keys(&mut self) {
        let keys = &self.context_keys;
        let editor = self.view.editor_area.active_editor();
        let editor_open = editor.is_some();
        keys.set_bool(
            "suggestWidgetVisible",
            editor.is_some_and(|e| e.autocomplete.is_visible),
        );
        let editor_focus = keys.get("editorTextFocus") == Some(serde_json::Value::Bool(true));
        keys.set_bool("editorFocus", editor_focus);
        keys.set_bool("textInputFocus", editor_focus);
        // Providers answer per request, so an open editor may use these commands.
        for key in [
            "editorIsOpen",
            "editorHasCompletionItemProvider",
            "editorHasDefinitionProvider",
            "editorHasImplementationProvider",
            "editorHasRenameProvider",
            "editorHasDocumentFormattingProvider",
            "editorHasCodeActionsProvider",
            "editorHasSignatureHelpProvider",
        ] {
            keys.set_bool(key, editor_open);
        }
        for key in [
            "foldingEnabled",
            "debuggersAvailable",
            "taskCommandsRegistered",
            "terminalProcessSupported",
            "workbench.scm.active",
            "viewContainer.workbench.view.explorer.enabled",
            "viewContainer.workbench.view.extensions.enabled",
            "viewContainer.workbench.view.debug.enabled",
        ] {
            keys.set_bool(key, true);
        }
        keys.set_bool("canNavigateBack", self.navigation.can_go_back());
        keys.set_bool("canNavigateForward", self.navigation.can_go_forward());
        keys.set_bool(
            "activeEditorGroupEmpty",
            self.view.editor_area.model.current_group_ref().tabs.is_empty(),
        );
        let session = &self.view.debug_sidebar.session;
        keys.set_bool("inDebugMode", session.is_active);
        let debug_state = match (session.is_active, session.is_paused) {
            (false, _) => "inactive",
            (true, true) => "stopped",
            (true, false) => "running",
        };
        keys.set("debugState", serde_json::json!(debug_state));
        keys.set_bool(
            "workbench.panel.output.active",
            self.view.layout.panel_visible && self.view.layout.active_panel_tab == "output",
        );
        keys.set_bool(
            "workbench.view.search.active",
            self.view.layout.sidebar_visible
                && self.view.layout.active_sidebar_view.ends_with("search"),
        );
        // `sync_live_context_keys()` ends by calling `publish_input_and_explorer_context_keys()`.
        self.sync_live_context_keys();
    }

    /// Publish input-focus, Explorer-focus, word-highlight, and Tab-focus context keys after
    /// `sync_live_context_keys()` so plain keys like `Delete` and `F2` never hijack text inputs.
    /// Every positive context key referenced by `resources/default-keymaps/*.json` is quoted here.
    pub(super) fn publish_input_and_explorer_context_keys(&mut self) {
        let keys = &self.context_keys;
        let active_editor = self.view.editor_area.active_editor();
        let find_open = self.view.focused_region == FocusedRegion::Editor
            && active_editor.is_some_and(|e| e.find_replace.is_visible);
        let overlay_input = self.view.is_command_palette_open
            || self.view.is_prompt_open()
            || self.view.notifications.has_modal();
        let input_focus = overlay_input || find_open || self.view.is_input_focused();
        let files_explorer_focus = !overlay_input && self.view.is_files_explorer_focused();
        let folders_view_visible = self.view.is_folders_view_visible();
        let explorer_resource_is_root = self.view.is_explorer_resource_root();
        let has_word_highlights =
            active_editor.is_some_and(rustcode_editor::EditorView::has_word_highlights);
        let in_quick_open = self.view.is_command_palette_open || self.view.is_prompt_open();
        let in_editors_picker = self.is_editors_picker_open();
        let in_editor_terminal = self.view.focused_region == FocusedRegion::Editor
            && self
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .is_some_and(|t| terminal_id_from_editor_uri(&t.uri).is_some());

        keys.set_bool("inputFocus", input_focus);
        keys.set_bool("filesExplorerFocus", files_explorer_focus);
        keys.set_bool("foldersViewVisible", folders_view_visible);
        keys.set_bool("explorerResourceIsRoot", explorer_resource_is_root);
        keys.set_bool("hasWordHighlights", has_word_highlights);
        keys.set_bool("editorTabMovesFocus", self.tab_focus_mode);
        keys.set_bool("inQuickOpen", in_quick_open);
        keys.set_bool("inEditorsPicker", in_editors_picker);
        keys.set_bool(
            "workbench.view.search.active",
            self.view.layout.sidebar_visible
                && self.view.layout.active_sidebar_view.ends_with("search"),
        );
        if in_editor_terminal {
            keys.set_bool("terminalFocus", true);
            keys.set_bool("editorTextFocus", false);
        }
        self.view.cached_context_keys = Some(self.context_keys.clone());
        self.view.explorer.context_keys = self.context_keys.clone();
    }

    pub(super) fn is_recent_editors_picker_open(&self) -> bool {
        self.view.prompt_overlay.is_open()
            && self
                .view
                .prompt_overlay
                .active_prompt()
                .is_some_and(|p| p.id == commands::RECENT_EDITORS_PICK)
    }

    pub(super) fn is_editors_picker_open(&self) -> bool {
        self.is_recent_editors_picker_open()
            || (self.view.is_command_palette_open
                && self
                    .view
                    .command_palette
                    .as_ref()
                    .is_some_and(|p| p.model.mode == crate::quickinput::QuickInputMode::OpenEditors))
    }

    fn active_editor_buffer_stamp(&self) -> Option<(usize, u64)> {
        let ed = self.view.editor_area.active_editor()?;
        Some((Arc::as_ptr(&ed.buffer) as usize, ed.buffer.read().revision()))
    }

    fn set_last_edit_location_in_place(&mut self, uri: &str, pos: Position) {
        if let Some(prev) = self.last_edit_location.as_mut() {
            if prev.uri != uri {
                prev.uri.clear();
                prev.uri.push_str(uri);
            }
            prev.line = pos.line;
            prev.column = pos.column;
        } else {
            self.last_edit_location = Some(crate::navigation::NavLocation {
                uri: uri.to_string(),
                line: pos.line,
                column: pos.column,
            });
        }
    }

    fn record_active_edit_location_fast(&mut self) {
        let Some(ed) = self.view.editor_area.active_editor() else {
            return;
        };
        let pos = ed.primary_position();
        let Some(tab) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
        else {
            return;
        };
        if let Some(prev) = self.last_edit_location.as_mut() {
            if prev.uri != tab.uri {
                prev.uri.clear();
                prev.uri.push_str(&tab.uri);
            }
            prev.line = pos.line;
            prev.column = pos.column;
        } else {
            self.last_edit_location = Some(crate::navigation::NavLocation {
                uri: tab.uri.clone(),
                line: pos.line,
                column: pos.column,
            });
        }
    }

    fn accept_quick_navigate_editor_picker(&mut self, bounds: Rect) -> bool {
        if !self.editor_picker_quick_navigate {
            return false;
        }
        self.editor_picker_quick_navigate = false;
        if !self.is_recent_editors_picker_open() {
            return false;
        }
        let enter = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            rustcode_platform::render::KeyCode::Enter,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        let effective_bounds = if bounds.is_finite_positive() {
            bounds
        } else {
            Rect::from_xywh(0.0, 0.0, 800.0, 600.0)
        };
        let _ = self
            .view
            .prompt_overlay
            .handle_event(&enter, effective_bounds);
        if let Some(PromptUiAction::SubmitQuickPick { id, value }) =
            self.view.prompt_overlay.last_action.take()
        {
            if id == commands::RECENT_EDITORS_PICK {
                self.handle_workbench_pick(&id, &value);
            }
        }
        self.sync_focus_context_keys();
        self.sync_live_context_keys();
        self.sync_all();
        self.sync_live_status_bar_items();
        true
    }

    /// Notify the workbench of updated OS modifier key state (e.g. `winit` `ModifiersChanged`).
    /// Releasing `Ctrl` while the `Ctrl+Tab` MRU editor picker is in quick-navigate mode accepts
    /// the highlighted editor, matching VS Code across Windows, Linux, and macOS.
    pub fn on_modifiers_changed(
        &mut self,
        modifiers: rustcode_platform::keybindings::Modifiers,
    ) -> bool {
        if self.editor_picker_quick_navigate && !modifiers.ctrl {
            return self
                .accept_quick_navigate_editor_picker(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        }
        false
    }

    pub fn sync_output_channels(&mut self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let rev = bridge.output_manager.revision();
        if rev == self.synced_output_revision {
            return;
        }

        let events = bridge.output_manager.take_pending_events();
        if events.is_empty() {
            for ch in bridge.output_manager.list_channels() {
                self.view.output_panel.sync_channel_content(
                    &ch.id,
                    &ch.name,
                    &ch.content,
                    ch.is_visible,
                );
            }
        } else {
            for ev in events {
                match ev {
                    OutputChannelEvent::Created { id, name, .. } => {
                        self.view.output_panel.ensure_channel(&id, &name);
                    }
                    OutputChannelEvent::Appended { id, name, text } => {
                        self.view.output_panel.ensure_channel(&id, &name);
                        self.view.output_panel.append(&id, &text);
                    }
                    OutputChannelEvent::Replaced { id, name, text } => {
                        self.view.output_panel.ensure_channel(&id, &name);
                        self.view.output_panel.replace(&id, &text);
                    }
                    OutputChannelEvent::Cleared { id, .. } => {
                        self.view.output_panel.clear_channel(&id);
                    }
                    OutputChannelEvent::Shown {
                        id,
                        name,
                        preserve_focus,
                    } => {
                        let panel_ch = self.view.output_panel.ensure_channel(&id, &name);
                        panel_ch.visible = true;
                        self.view.output_panel.select_channel(&id);
                        self.view.layout.set_panel_tab("output");
                        if !preserve_focus {
                            self.view.focused_region = FocusedRegion::Panel;
                        }
                    }
                    OutputChannelEvent::Hidden { id, .. } => {
                        if let Some(ch) = self
                            .view
                            .output_panel
                            .channels
                            .iter_mut()
                            .find(|c| c.id == id)
                        {
                            ch.visible = false;
                        }
                        if self.view.layout.panel_visible
                            && self.view.layout.active_panel_tab == "output"
                        {
                            self.view.layout.mutate(|l| l.panel_visible = false);
                            if self.view.focused_region == FocusedRegion::Panel {
                                self.view.focused_region = FocusedRegion::Editor;
                            }
                        }
                    }
                    OutputChannelEvent::Disposed { id, .. } => {
                        self.view.output_panel.remove_channel(&id);
                    }
                    OutputChannelEvent::LogLevelChanged { .. } => {}
                }
            }
        }

        if self.view.output_panel.active_channel_id.is_none() {
            if let Some(active_id) = bridge.output_manager.active_channel_id() {
                self.view.output_panel.select_channel(&active_id);
            }
        }

        self.synced_output_revision = rev;
        self.sync_focus_context_keys();
    }

    pub fn sync_ext_terminals(&mut self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let rev = bridge.terminal_manager.revision();
        if rev == self.synced_terminal_revision {
            return;
        }

        for ev in bridge.terminal_manager.take_pending_events() {
            match ev {
                ExtTerminalEvent::Created {
                    id,
                    name,
                    shell_path,
                    shell_args,
                    cwd,
                } => {
                    let ext_state = bridge.terminal_manager.get_terminal(&id);
                    let is_ext_pty = ext_state
                        .as_ref()
                        .is_some_and(|s| s.is_extension_terminal);
                    let (effective_env, env_rev) =
                        self.compute_ext_terminal_effective_env(&bridge, &id);
                    let local_id = if is_ext_pty {
                        let rows = ext_state.as_ref().and_then(|s| s.rows);
                        let cols = ext_state.as_ref().and_then(|s| s.cols);
                        let (lid, _handle) = self
                            .view
                            .terminal_panel
                            .create_extension_pty_terminal(&id, &name, rows, cols);
                        if bridge.rpc_bridge.has_active_transport() {
                            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                                let b = Arc::clone(&bridge);
                                let eid = id.clone();
                                rt.spawn(async move {
                                    let _ = b
                                        .terminal_manager
                                        .request_pty_open(
                                            &b.rpc_bridge,
                                            &eid,
                                            rows.unwrap_or(rustcode_terminal::DEFAULT_TERMINAL_ROWS),
                                            cols.unwrap_or(rustcode_terminal::DEFAULT_TERMINAL_COLS),
                                            std::time::Duration::from_secs(2),
                                        )
                                        .await;
                                });
                            }
                        }
                        lid
                    } else {
                        self.sync_terminal_pty_mode();
                        self.spawn_ext_terminal_with_effective_env(
                            &bridge,
                            &name,
                            shell_path.as_deref(),
                            &shell_args,
                            cwd.map(PathBuf::from),
                            ext_state.as_ref(),
                            &effective_env,
                        )
                    };
                    self.ext_terminal_map.insert(id.clone(), local_id.clone());
                    self.apply_ext_terminal_creation_metadata(
                        &bridge,
                        &id,
                        &local_id,
                        ext_state.as_ref(),
                        effective_env,
                        env_rev,
                    );
                }
                ExtTerminalEvent::Shown { id, preserve_focus } => {
                    if let Some(local_id) = self.ext_terminal_map.get(&id).cloned() {
                        self.view.terminal_panel.manager.set_active_terminal(&local_id);
                    }
                    self.view.layout.set_panel_tab("terminal");
                    if !preserve_focus {
                        self.view.terminal_panel.is_focused = true;
                        self.view.focused_region = FocusedRegion::Panel;
                    }
                }
                ExtTerminalEvent::TextSent {
                    id,
                    text,
                    add_new_line,
                } => {
                    if let Some(local_id) = self.ext_terminal_map.get(&id).cloned() {
                        let _ = self.view.terminal_panel.send_text_to_terminal(
                            &local_id,
                            &text,
                            add_new_line,
                        );
                    }
                }
                ExtTerminalEvent::Disposed { id } => {
                    if let Some(local_id) = self.ext_terminal_map.remove(&id) {
                        self.view.terminal_panel.manager.close_terminal(&local_id);
                    }
                }
                ExtTerminalEvent::ShellIntegrationActivated { .. }
                | ExtTerminalEvent::ShellExecutionStarted { .. }
                | ExtTerminalEvent::ShellExecutionEnded { .. } => {}
            }
        }

        for lifecycle in bridge.terminal_manager.take_pending_lifecycle_events() {
            match lifecycle {
                ExtTerminalLifecycleEvent::Resized { id, rows, cols } => {
                    if let Some(local_id) = self.ext_terminal_map.get(&id).cloned() {
                        if let Some(term) = self.view.terminal_panel.manager.terminal_mut(&local_id)
                        {
                            let _ = term.resize(rows.max(1), cols.max(1));
                        }
                    }
                }
                ExtTerminalLifecycleEvent::Exited { id, exit_code } => {
                    if let Some(local_id) = self.ext_terminal_map.get(&id).cloned() {
                        if let Some(term) = self.view.terminal_panel.manager.terminal_mut(&local_id)
                        {
                            term.exited = true;
                            term.exit_code = exit_code;
                            term.last_exit_code = exit_code;
                        }
                    }
                }
            }
        }

        self.sync_ext_terminal_pty_events(&bridge);
        self.synced_terminal_revision = rev;
        self.sync_focus_context_keys();
    }

    pub fn register_custom_editor_contribution(&mut self, contrib: CustomEditorContribution) {
        self.custom_editor_contributions
            .retain(|c| c.view_type != contrib.view_type);
        self.custom_editor_contributions.push(contrib);
        self.view
            .editor_area
            .register_custom_editor_contributions(self.custom_editor_contributions.clone());
    }

    pub fn find_matching_custom_editor(&self, uri: &str) -> Option<CustomEditorContribution> {
        let mut candidates: Vec<CustomEditorContribution> = self
            .custom_editor_contributions
            .iter()
            .filter(|c| c.matches_path(uri))
            .cloned()
            .collect();

        if let Some(installer) = &self.view.extensions_view.installer {
            for ext in installer.list_installed() {
                let ext_id =
                    ExtensionInstaller::extension_id(&ext.manifest.publisher, &ext.manifest.name);
                if !installer.is_enabled(&ext_id) {
                    continue;
                }
                if let Some(contribs) = ext.manifest.contributes {
                    for ce in contribs.custom_editors {
                        if ce.matches_path(uri)
                            && !candidates.iter().any(|c| c.view_type == ce.view_type)
                        {
                            candidates.push(ce);
                        }
                    }
                }
            }
        }

        let bridge = self.language_bridge.as_ref();
        candidates.into_iter().min_by_key(|c| {
            let is_registered = bridge
                .and_then(|b| b.custom_editor_manager.get_provider(&c.view_type))
                .is_some();
            let priority_rank = match c.priority.as_deref() {
                Some("default") | None => 0u8,
                _ => 1u8,
            };
            (!is_registered, priority_rank)
        })
    }

    fn close_webview_tab_by_key(&mut self, key: &str) {
        let targets: Vec<(usize, usize)> = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .filter_map(|g| {
                g.tabs
                    .iter()
                    .position(|t| t.uri == key)
                    .map(|idx| (g.id, idx))
            })
            .collect();
        for (gid, idx) in targets {
            self.view.editor_area.close_tab_in_group(gid, idx);
        }
    }

    fn focus_webview_tab_by_key(&mut self, key: &str) {
        let target = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .find_map(|g| {
                g.tabs
                    .iter()
                    .position(|t| t.uri == key)
                    .map(|idx| (g.id, idx))
            });
        if let Some((gid, idx)) = target {
            self.view.editor_area.focus_group(gid);
            if let Some(group) = self.view.editor_area.model.group_by_id_mut(gid) {
                group.active_tab_index = Some(idx);
            }
            self.view.editor_area.sync_editor_focus();
            self.view.editor_area.sync_breadcrumbs(Some(&self.view.workspace));
            self.view.focused_region = FocusedRegion::Editor;
        }
    }

    fn sync_closed_webview_panels(&mut self) {
        let closed_ids = std::mem::take(&mut self.view.editor_area.closed_webview_panels);
        if closed_ids.is_empty() {
            return;
        }
        if let Some(bridge) = self.language_bridge.clone() {
            for panel_id in closed_ids {
                if let Some(session) = bridge
                    .custom_editor_manager
                    .find_session_by_panel_id(&panel_id)
                {
                    bridge
                        .custom_editor_manager
                        .close_session(&session.id, Some(&bridge.webview_manager));
                } else {
                    bridge.webview_manager.dispose_panel(&panel_id);
                }
            }
        }
    }

    pub fn sync_custom_editors(&mut self) {
        self.sync_closed_webview_panels();
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let rev = bridge.custom_editor_manager.revision();
        if rev == self.synced_custom_editor_revision {
            return;
        }

        let events = bridge.custom_editor_manager.take_pending_events();
        if events.is_empty() {
            for session in bridge.custom_editor_manager.list_active_sessions() {
                if !self
                    .view
                    .editor_area
                    .custom_editor_panels
                    .contains_key(&session.panel_id)
                {
                    let (html, options) = bridge
                        .webview_manager
                        .get_panel(&session.panel_id)
                        .map(|p| (p.html, p.options))
                        .unwrap_or_default();
                    self.view.editor_area.open_custom_editor(
                        &session.uri,
                        &session.title,
                        &session.view_type,
                        &session.panel_id,
                        &html,
                        options,
                        Some((*bridge.webview_manager).clone()),
                        false,
                    );
                }
            }
        } else {
            for ev in events {
                match ev {
                    CustomEditorEvent::SessionOpened {
                        id,
                        view_type,
                        uri,
                        panel_id,
                    } => {
                        if !self
                            .view
                            .editor_area
                            .custom_editor_panels
                            .contains_key(&panel_id)
                        {
                            let title = bridge
                                .custom_editor_manager
                                .get_session(&id)
                                .map(|s| s.title)
                                .unwrap_or_else(|| view_type.clone());
                            let (html, options) = bridge
                                .webview_manager
                                .get_panel(&panel_id)
                                .map(|p| (p.html, p.options))
                                .unwrap_or_default();
                            self.view.editor_area.open_custom_editor(
                                &uri,
                                &title,
                                &view_type,
                                &panel_id,
                                &html,
                                options,
                                Some((*bridge.webview_manager).clone()),
                                false,
                            );
                        }
                    }
                    CustomEditorEvent::SessionClosed { id } => {
                        if let Some(uri) = self
                            .view
                            .editor_area
                            .custom_editor_panels
                            .get(&id)
                            .cloned()
                        {
                            self.close_webview_tab_by_key(&uri);
                        }
                    }
                    CustomEditorEvent::ProviderRegistered { .. }
                    | CustomEditorEvent::ProviderUnregistered { .. } => {}
                }
            }
        }

        self.synced_custom_editor_revision = rev;
    }

    pub fn sync_webviews(&mut self) {
        self.sync_closed_webview_panels();
        self.sync_custom_editors();
        let Some(bridge) = self.language_bridge.clone() else {
            self.sync_webview_outbound_messages();
            return;
        };
        let rev = bridge.webview_manager.revision();
        if rev == self.synced_webview_revision {
            self.drain_webview_lifecycle_events(&bridge);
            self.sync_webview_outbound_messages();
            return;
        }

        let resolve_key =
            |panels: &std::collections::HashMap<String, String>, panel_id: &str| -> String {
                panels
                    .get(panel_id)
                    .cloned()
                    .or_else(|| {
                        bridge
                            .custom_editor_manager
                            .find_session_by_panel_id(panel_id)
                            .map(|s| s.uri)
                    })
                    .unwrap_or_else(|| {
                        if panel_id.starts_with("webview://") {
                            panel_id.to_string()
                        } else {
                            format!("webview://{panel_id}")
                        }
                    })
            };

        let events = bridge.webview_manager.take_pending_events();
        if events.is_empty() {
            for panel in bridge.webview_manager.list_active_panels() {
                let key = resolve_key(&self.view.editor_area.custom_editor_panels, &panel.id);
                if self.view.editor_area.any_webview_for_uri(&key).is_some() {
                    if !panel.html.is_empty() {
                        self.view
                            .editor_area
                            .for_each_webview_for_uri_mut(&key, |wv| wv.set_html(&panel.html));
                    }
                } else if bridge.custom_editor_manager.get_session(&panel.id).is_none()
                    && bridge
                        .custom_editor_manager
                        .find_session_by_panel_id(&panel.id)
                        .is_none()
                {
                    self.view.editor_area.open_webview_with_key(
                        &key,
                        &panel.id,
                        &panel.title,
                        &panel.view_type,
                        &panel.html,
                        panel.options,
                        Some((*bridge.webview_manager).clone()),
                    );
                    let active_theme = self.theme.resolved_theme_for_config(&self.config);
                    let font = self.font_metrics.clone();
                    self.view
                        .editor_area
                        .for_each_webview_for_uri_mut(&key, |wv| {
                            wv.apply_theme(&active_theme, &font);
                        });
                }
            }
        } else {
            for ev in events {
                match ev {
                    WebviewEvent::PanelCreated {
                        id,
                        view_type,
                        title,
                    } => {
                        let is_custom = self
                            .view
                            .editor_area
                            .custom_editor_panels
                            .contains_key(&id)
                            || bridge.custom_editor_manager.get_session(&id).is_some()
                            || bridge
                                .custom_editor_manager
                                .find_session_by_panel_id(&id)
                                .is_some();
                        let key = resolve_key(&self.view.editor_area.custom_editor_panels, &id);
                        if !is_custom && self.view.editor_area.any_webview_for_uri(&key).is_none() {
                            let (html, options) = bridge
                                .webview_manager
                                .get_panel(&id)
                                .map(|p| (p.html, p.options))
                                .unwrap_or_default();
                            self.view.editor_area.open_webview_with_key(
                                &key,
                                &id,
                                &title,
                                &view_type,
                                &html,
                                options,
                                Some((*bridge.webview_manager).clone()),
                            );
                            let active_theme = self.theme.resolved_theme_for_config(&self.config);
                            let font = self.font_metrics.clone();
                            self.view
                                .editor_area
                                .for_each_webview_for_uri_mut(&key, |wv| {
                                    wv.apply_theme(&active_theme, &font);
                                });
                        }
                    }
                    WebviewEvent::HtmlUpdated { id, html } => {
                        let key = resolve_key(&self.view.editor_area.custom_editor_panels, &id);
                        self.view
                            .editor_area
                            .for_each_webview_for_uri_mut(&key, |wv| wv.set_html(&html));
                    }
                    WebviewEvent::MessagePosted { id, message } => {
                        let key = resolve_key(&self.view.editor_area.custom_editor_panels, &id);
                        self.view
                            .editor_area
                            .for_each_webview_for_uri_mut(&key, |wv| {
                                wv.receive_message_from_host(message.clone());
                            });
                    }
                    WebviewEvent::PanelRevealed { id, .. } => {
                        let key = resolve_key(&self.view.editor_area.custom_editor_panels, &id);
                        self.focus_webview_tab_by_key(&key);
                    }
                    WebviewEvent::PanelDisposed { id } => {
                        let key = self
                            .view
                            .editor_area
                            .custom_editor_panels
                            .remove(&id)
                            .or_else(|| {
                                bridge
                                    .custom_editor_manager
                                    .find_session_by_panel_id(&id)
                                    .map(|s| s.uri)
                            })
                            .unwrap_or_else(|| {
                                if id.starts_with("webview://") {
                                    id.clone()
                                } else {
                                    format!("webview://{id}")
                                }
                            });
                        self.close_webview_tab_by_key(&key);
                        if let Some(session) =
                            bridge.custom_editor_manager.find_session_by_panel_id(&id)
                        {
                            bridge
                                .custom_editor_manager
                                .close_session(&session.id, None);
                        }
                    }
                }
            }
        }

        self.drain_webview_lifecycle_events(&bridge);
        self.synced_webview_revision = rev;
        self.sync_webview_outbound_messages();
    }

    pub async fn resolve_custom_editor(
        &mut self,
        uri: &str,
        content: Option<&str>,
    ) -> Result<String, String> {
        let bridge = self
            .language_bridge
            .clone()
            .ok_or_else(|| "LanguageFeatureBridge not attached".to_string())?;

        let (view_type, title) = if let Some(wv) = self.view.editor_area.any_webview_for_uri(uri) {
            (wv.view_type.clone(), wv.title.clone())
        } else if let Some(contrib) = self.find_matching_custom_editor(uri) {
            let t = uri
                .rsplit(['/', '\\'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(&contrib.view_type)
                .to_string();
            (contrib.view_type.clone(), t)
        } else {
            return Err(format!("No custom editor contribution matches '{}'", uri));
        };

        let existing_session = bridge
            .custom_editor_manager
            .find_session_by_uri(uri, Some(&view_type))
            .filter(|session| {
                let valid = bridge
                    .webview_manager
                    .get_panel(&session.panel_id)
                    .is_some_and(|p| !p.is_disposed);
                if !valid {
                    bridge
                        .custom_editor_manager
                        .close_session(&session.id, Some(&bridge.webview_manager));
                }
                valid
            });
        let session = existing_session.unwrap_or_else(|| {
            bridge.custom_editor_manager.open_session(
                None,
                &view_type,
                uri,
                Some(&title),
                Some(&bridge.webview_manager),
            )
        });

        let _ = bridge
            .request_open_custom_document(&view_type, uri, None)
            .await;
        bridge
            .request_resolve_custom_editor(&view_type, uri, &session.panel_id, &title, content)
            .await?;

        self.sync_custom_editors();
        self.sync_webviews();
        Ok(session.panel_id)
    }

    fn project_ext_status_items(bridge: &LanguageFeatureBridge) -> Vec<crate::statusbar::StatusBarItem> {
        let mut items: Vec<crate::statusbar::StatusBarItem> = bridge
            .status_bar_manager
            .get_visible_items()
            .into_iter()
            .filter(|i| i.id != "workbench.status.problems")
            .map(|item| crate::statusbar::StatusBarItem {
                id: item.id,
                text: item.text,
                tooltip: item.tooltip,
                command: item.command,
                alignment: if item.alignment == 2 {
                    crate::statusbar::StatusBarAlignment::Right
                } else {
                    crate::statusbar::StatusBarAlignment::Left
                },
                priority: item.priority,
            })
            .collect();
        for (idx, msg) in bridge
            .status_bar_manager
            .status_messages()
            .into_iter()
            .enumerate()
        {
            items.push(crate::statusbar::StatusBarItem {
                id: format!("ext.statusmsg:{}", msg.id),
                text: msg.text,
                tooltip: None,
                command: None,
                alignment: crate::statusbar::StatusBarAlignment::Left,
                priority: -10_000 - idx as i32,
            });
        }
        items
    }

    fn sync_window_overlays(&self, bridge: &LanguageFeatureBridge) -> u64 {
        let active_notifs = bridge.window_manager.active_notifications();
        self.view.notifications.sync_notifications(&active_notifs);
        let active_progress = bridge.window_manager.active_progress();
        self.view.notifications.sync_progress(&active_progress);
        let active_prompts = bridge.window_manager.active_prompts();
        self.view.prompt_overlay.sync_prompts(&active_prompts);
        let active_qi = bridge.window_manager.list_quick_inputs();
        self.view.prompt_overlay.sync_quick_inputs(&active_qi);
        bridge.window_manager.revision()
    }

    fn sync_testing_view_from_bridge(&self, bridge: &LanguageFeatureBridge) -> (u64, usize) {
        let rev = bridge.test_manager.revision();
        let failed = self.view.testing_view.sync_from_manager(&bridge.test_manager);
        (rev, failed)
    }

    pub fn sync_status_bar(&mut self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let rev = bridge.status_bar_manager.revision();
        if rev == self.synced_status_bar_revision.load(Ordering::SeqCst) {
            return;
        }
        let projected = Self::project_ext_status_items(&bridge);
        let active_ids: HashSet<String> = projected.iter().map(|i| i.id.clone()).collect();
        for old_id in self.synced_ext_status_ids.drain() {
            if !active_ids.contains(&old_id) && old_id != "workbench.status.problems" {
                self.view.status_bar.model.remove_item(&old_id);
            }
        }
        for item in projected {
            let id = item.id.clone();
            self.view.status_bar.model.set_item(item);
            self.synced_ext_status_ids.insert(id);
        }
        *self.view.pending_ext_status_bar.write() = None;
        self.synced_status_bar_revision.store(rev, Ordering::SeqCst);
        self.render_status_bar_revision.store(rev, Ordering::SeqCst);
    }

    pub fn sync_window_manager(&mut self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let requests = bridge.take_pending_show_document_requests();
        for req in requests {
            let path = rustcode_platform::file_uri_to_path(&req.uri);
            let title = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("untitled")
                .to_string();
            let prev_focus = self.view.focused_region;
            self.open_decoded_file(&req.uri, &title, &path, req.preview.unwrap_or(false));
            if let Some(sel) = req.selection {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.set_primary_position(rustcode_editor::Position::new(
                        sel.start.line as usize,
                        sel.start.character as usize,
                    ));
                }
            }
            if req.preserve_focus {
                self.view.focused_region = prev_focus;
                self.sync_focus_context_keys();
            }
        }
        let cur_rev = bridge.window_manager.revision();
        if cur_rev == self.synced_window_revision.load(Ordering::SeqCst)
            && cur_rev == self.render_window_revision.load(Ordering::SeqCst)
        {
            return;
        }
        self.process_ext_window_events(&bridge);
        let rev = self.sync_window_overlays(&bridge);
        self.synced_window_revision.store(rev, Ordering::SeqCst);
        self.render_window_revision.store(rev, Ordering::SeqCst);
    }

    pub fn sync_test_manager(&mut self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let cur_rev = bridge.test_manager.revision();
        if cur_rev == self.synced_test_revision.load(Ordering::SeqCst)
            && cur_rev == self.render_test_revision.load(Ordering::SeqCst)
        {
            return;
        }
        let (rev, failed) = self.sync_testing_view_from_bridge(&bridge);
        let badge = if failed > 0 {
            Some(failed as u32)
        } else {
            None
        };
        self.view
            .activity_bar
            .set_badge("workbench.view.testing", badge);
        self.synced_test_revision.store(rev, Ordering::SeqCst);
        self.render_test_revision.store(rev, Ordering::SeqCst);
    }

    pub fn register_view_contributions(
        &mut self,
        container_id: &str,
        views: Vec<ViewContribution>,
    ) {
        let entry = self
            .registered_view_contributions
            .entry(container_id.to_string())
            .or_default();
        for v in views {
            if let Some(existing) = entry.iter_mut().find(|e| e.id == v.id) {
                *existing = v;
            } else {
                entry.push(v);
            }
        }
        self.sync_contributed_views_state();
    }

    fn collect_explorer_view_descriptors(&self) -> Vec<ContributedViewDescriptor> {
        let mut out: Vec<ContributedViewDescriptor> = Vec::new();
        let mut seen = HashSet::new();

        if let Some(views) = self.registered_view_contributions.get("explorer") {
            for v in views {
                if seen.insert(v.id.clone()) {
                    out.push(ContributedViewDescriptor::from(v));
                }
            }
        }

        if let Some(bridge) = &self.language_bridge {
            for snap in bridge.env_manager.list_extensions() {
                let Some(arr) = snap
                    .package_json
                    .get("contributes")
                    .and_then(|c| c.get("views"))
                    .and_then(|v| v.get("explorer"))
                    .and_then(|a| a.as_array())
                else {
                    continue;
                };
                for item in arr {
                    let Some(id) = item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if !seen.insert(id.to_string()) {
                        continue;
                    }
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(id)
                        .to_string();
                    let when = item
                        .get("when")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                    out.push(ContributedViewDescriptor {
                        id: id.to_string(),
                        name,
                        when,
                    });
                }
            }
        }

        out
    }

    fn spawn_tree_children_fetch(
        bridge: Arc<LanguageFeatureBridge>,
        contributed_trees: crate::explorer::SharedContributedTrees,
        view_id: String,
        element_id: Option<String>,
        handle: &tokio::runtime::Handle,
    ) {
        handle.spawn(async move {
            let mut queue: Vec<Option<String>> = vec![element_id];
            while let Some(elem) = queue.pop() {
                let res = bridge
                    .request_tree_children_result(&view_id, elem.as_deref())
                    .await;
                let mut guard = contributed_trees.write();
                let Some(view) = guard.views.get_mut(&view_id) else {
                    break;
                };
                match (elem, res) {
                    (None, Ok(items)) => {
                        let follow_ups = view.set_root_items(items);
                        for (child_id, _rpc_id) in follow_ups {
                            view.loading_parents.insert(child_id.clone());
                            queue.push(Some(child_id));
                        }
                    }
                    (None, Err(_)) => {
                        view.loading_root = false;
                        view.root_loaded = true;
                    }
                    (Some(parent_id), Ok(items)) => {
                        let follow_ups = view.set_child_items(&parent_id, items);
                        for (child_id, _rpc_id) in follow_ups {
                            view.loading_parents.insert(child_id.clone());
                            queue.push(Some(child_id));
                        }
                    }
                    (Some(parent_id), Err(_)) => {
                        view.loading_parents.remove(&parent_id);
                        view.loaded_parents.insert(parent_id);
                    }
                }
            }
        });
    }

    fn fetch_contributed_tree_children(&self, view_id: &str, element_id: Option<String>) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        {
            let mut guard = self.view.explorer.contributed_trees.write();
            let Some(view) = guard.views.get_mut(view_id) else {
                return;
            };
            if let Some(eid) = &element_id {
                if view.loaded_parents.contains(eid) || view.loading_parents.contains(eid) {
                    return;
                }
                view.loading_parents.insert(eid.clone());
            } else {
                if view.root_loaded || view.loading_root {
                    return;
                }
                view.loading_root = true;
            }
        }
        Self::spawn_tree_children_fetch(
            bridge,
            Arc::clone(&self.view.explorer.contributed_trees),
            view_id.to_string(),
            element_id,
            &handle,
        );
    }

    fn sync_contributed_views_state(&self) {
        let descriptors = self.collect_explorer_view_descriptors();
        let bridge_opt = self.language_bridge.clone();

        {
            let mut guard = self.view.explorer.contributed_trees.write();
            guard.sync_descriptors(descriptors, &self.context_keys, |view_id| {
                bridge_opt.as_ref().is_some_and(|b| {
                    b.provider_registry
                        .has_provider_with_id(ProviderType::TreeData, view_id)
                })
            });
        }

        let Some(bridge) = bridge_opt else {
            return;
        };

        let rev = bridge.provider_registry.tree_refresh_revision();
        if rev != self.synced_tree_refresh_revision.load(Ordering::SeqCst) {
            let events = bridge.provider_registry.take_pending_tree_refreshes();
            {
                let mut guard = self.view.explorer.contributed_trees.write();
                for ev in events {
                    if let Some(view) = guard.views.get_mut(&ev.provider_id) {
                        view.invalidate_elements(&ev.element_ids);
                    }
                }
            }
            self.synced_tree_refresh_revision
                .store(rev, Ordering::SeqCst);
        }

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        let pending_fetches: Vec<(String, Option<String>)> = {
            let mut guard = self.view.explorer.contributed_trees.write();
            let mut fetches = Vec::new();
            let ids = guard.order.clone();
            for vid in ids {
                if let Some(view) = guard.views.get_mut(&vid) {
                    if !view.visible || !view.has_provider {
                        continue;
                    }
                    if !view.root_loaded && !view.loading_root {
                        view.loading_root = true;
                        fetches.push((vid.clone(), None));
                    }
                    let expanded_list: Vec<String> = view.expanded_ids.iter().cloned().collect();
                    for eid in expanded_list {
                        if !view.loaded_parents.contains(&eid)
                            && !view.loading_parents.contains(&eid)
                        {
                            view.loading_parents.insert(eid.clone());
                            fetches.push((vid.clone(), Some(eid)));
                        }
                    }
                }
            }
            fetches
        };

        for (view_id, element_id) in pending_fetches {
            Self::spawn_tree_children_fetch(
                Arc::clone(&bridge),
                Arc::clone(&self.view.explorer.contributed_trees),
                view_id,
                element_id,
                &handle,
            );
        }
    }

    pub fn sync_tree_views(&mut self) {
        self.sync_contributed_views_state();
    }

    pub fn sync_document_lifecycle(&mut self) {
        let mut current: HashMap<String, (String, u64)> = HashMap::new();
        for (uri, editor) in &self.view.editor_area.editors {
            let (lang_id, version_id) = if let Some(doc) = &editor.document {
                let d = doc.read();
                (d.language_id.clone(), d.version_id)
            } else {
                ("plaintext".to_string(), 1)
            };
            current.insert(uri.clone(), (lang_id, version_id));
        }

        let closed: Vec<(String, String)> = self
            .tracked_documents
            .iter()
            .filter(|(uri, _)| !current.contains_key(*uri))
            .map(|(uri, (lang, _))| (uri.clone(), lang.clone()))
            .collect();
        for (uri, lang) in closed {
            self.tracked_documents.remove(&uri);
            self.unregister_closed_document_for_autosave(&uri);
            if let Some(bridge) = &self.language_bridge {
                bridge.did_close_document_sync(&uri, &lang);
            }
        }

        let mut changed_docs: Vec<(String, String, u32)> = Vec::new();
        for (uri, (lang_id, version_id)) in current {
            let previous = self.tracked_documents.get(&uri).cloned();
            if previous.as_ref().is_some_and(|(_, seen)| *seen == version_id) {
                continue;
            }
            let Some(editor) = self.view.editor_area.editors.get(&uri) else {
                continue;
            };
            let text = editor
                .document
                .as_ref()
                .map_or_else(|| editor.text(), |doc| doc.read().text());
            let line_count = editor.buffer.read().line_count().max(1) as u32;
            match previous {
                None => {
                    self.tracked_documents
                        .insert(uri.clone(), (lang_id.clone(), version_id));
                    self.register_open_document_for_autosave(&uri);
                    if let Some(bridge) = &self.language_bridge {
                        bridge.did_open_document_sync(&uri, &lang_id, version_id as i32, &text);
                    }
                    changed_docs.push((uri, lang_id, line_count));
                }
                Some((_, prev_ver)) if prev_ver != version_id => {
                    let pos = editor.primary_position();
                    self.set_last_edit_location_in_place(&uri, pos);
                    self.tracked_documents
                        .insert(uri.clone(), (lang_id.clone(), version_id));
                    self.notify_document_edited_for_autosave(&uri);
                    if let Some(bridge) = &self.language_bridge {
                        bridge.did_change_document_sync(&uri, &lang_id, version_id as i32, &text);
                    }
                    changed_docs.push((uri, lang_id, line_count));
                }
                _ => {}
            }
        }
        for (uri, lang_id, line_count) in changed_docs {
            self.trigger_document_annotations(&uri, &lang_id, line_count);
            self.trigger_lsp_folding_ranges(&uri, &lang_id);
            self.trigger_pull_diagnostics(&uri, &lang_id);
            self.validate_json_document_if_applicable(&uri);
            self.refresh_builtin_language_intel_for_uri(&uri);
        }

        let active_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
            .filter(|u| self.view.editor_area.any_editor_for_uri(u).is_some());

        if active_uri != self.tracked_active_uri {
            if let Some(prev_uri) = self.tracked_active_uri.clone() {
                if rustcode_platform::is_file_uri(&prev_uri) {
                    let prev_path = rustcode_platform::file_uri_to_path(&prev_uri);
                    self.on_editor_focus_lost(&prev_path);
                }
            }
            self.tracked_active_uri = active_uri.clone();
            self.view
                .testing_view
                .set_active_document_uri(active_uri.clone());
            if let Some(bridge) = &self.language_bridge {
                bridge.did_change_active_editor(active_uri.as_deref());
            }
            if let Some(ref uri) = active_uri {
                if self.view.explorer.auto_reveal != crate::explorer::AutoRevealMode::False
                    && rustcode_platform::is_file_uri(uri)
                {
                    let path = rustcode_platform::file_uri_to_path(uri);
                    self.view.explorer.reveal_path(&path, None);
                }
            }
            self.sync_active_editor_outline();
            self.sync_active_editor_git_gutter();
            self.sync_live_status_bar_items();
        }
        self.push_tab_groups_to_bridge();
        self.sync_backups();
    }

    fn sync_for_render(&self) {
        let Some(bridge) = self.language_bridge.as_ref() else {
            return;
        };
        let sb_rev = bridge.status_bar_manager.revision();
        if sb_rev != self.synced_status_bar_revision.load(Ordering::SeqCst)
            && sb_rev != self.render_status_bar_revision.load(Ordering::SeqCst)
        {
            let items = Self::project_ext_status_items(bridge);
            *self.view.pending_ext_status_bar.write() = Some(items);
            self.render_status_bar_revision
                .store(sb_rev, Ordering::SeqCst);
        }
        let win_rev = bridge.window_manager.revision();
        if win_rev != self.synced_window_revision.load(Ordering::SeqCst)
            && win_rev != self.render_window_revision.load(Ordering::SeqCst)
        {
            let synced_rev = self.sync_window_overlays(bridge);
            self.render_window_revision
                .store(synced_rev, Ordering::SeqCst);
        }
        let test_rev = bridge.test_manager.revision();
        if test_rev != self.synced_test_revision.load(Ordering::SeqCst)
            && test_rev != self.render_test_revision.load(Ordering::SeqCst)
        {
            let (synced_rev, _) = self.sync_testing_view_from_bridge(bridge);
            self.render_test_revision
                .store(synced_rev, Ordering::SeqCst);
        }
        self.sync_contributed_views_state();
    }

    fn reset_bridge_sync_state(&mut self) {
        self.synced_output_revision = 0;
        self.synced_terminal_revision = 0;
        self.synced_webview_revision = 0;
        self.synced_custom_editor_revision = 0;
        self.synced_status_bar_revision.store(0, Ordering::SeqCst);
        self.render_status_bar_revision.store(0, Ordering::SeqCst);
        self.synced_window_revision.store(0, Ordering::SeqCst);
        self.render_window_revision.store(0, Ordering::SeqCst);
        self.synced_test_revision.store(0, Ordering::SeqCst);
        self.render_test_revision.store(0, Ordering::SeqCst);
        self.synced_tree_refresh_revision.store(0, Ordering::SeqCst);
        self.synced_scm_revision = 0;
        self.synced_debug_revision = 0;
        self.synced_task_revision = 0;
        self.synced_auth_revision = 0;
        self.synced_vfs_revision = 0;
        self.synced_comments_revision = 0;
        self.last_pushed_tab_groups_fingerprint = None;
        self.last_pushed_color_theme_kind = None;
        self.last_pushed_window_focus = None;
        {
            let mut guard = self.view.explorer.contributed_trees.write();
            guard.order.clear();
            guard.views.clear();
        }
        self.tracked_documents.clear();
        self.tracked_active_uri = None;
        self.synced_diagnostics.clear();
        self.lsp_spawn_attempted.clear();
    }

    fn sync_bridge_state(&mut self) {
        let _ = self.sync_bridge_state_reporting_change();
    }

    fn sync_bridge_state_reporting_change(&mut self) -> bool {
        self.sync_output_channels();
        self.sync_ext_terminals();
        self.sync_custom_editors();
        self.sync_webviews();
        self.sync_webview_views();
        self.sync_extension_detail_messages();
        self.sync_status_bar();
        self.sync_window_manager();
        self.sync_test_manager();
        self.sync_tree_views();
        let mut mgr_changed = false;
        mgr_changed |= self.sync_scm_manager();
        mgr_changed |= self.sync_debug_manager();
        mgr_changed |= self.sync_task_manager();
        mgr_changed |= self.sync_auth_manager();
        mgr_changed |= self.sync_vfs_manager();
        mgr_changed |= self.sync_comments_manager();
        self.sync_document_lifecycle();
        self.push_active_color_theme_to_bridge();
        self.sync_diagnostics_reporting_change() || mgr_changed
    }

    pub fn sync_webview_views(&mut self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let rev = bridge.webview_view_manager.revision();
        if rev == self.synced_webview_view_revision {
            return;
        }
        let views = bridge.webview_view_manager.list_views();
        self.view.sync_webview_views(views);
        self.synced_webview_view_revision = rev;
    }

    pub fn open_extension_detail_tab(
        &mut self,
        extension_id: &str,
        readme_md: Option<&str>,
        changelog_md: Option<&str>,
    ) {
        self.open_extension_detail_tab_native(extension_id, readme_md, changelog_md);
    }

    pub fn sync_extension_detail_messages(&mut self) {
        let mut msgs: Vec<ExtensionDetailMessage> = Vec::new();
        let mut ext_msgs: Vec<ExtensionDetailExtendedMessage> = Vec::new();
        for (uri, wv) in &mut self.view.editor_area.webviews {
            if uri.starts_with("extension-detail:") {
                for raw in wv.drain_messages_to_host() {
                    if let Some(parsed) = parse_extension_detail_message(&raw) {
                        msgs.push(parsed);
                    } else if let Some(ext_parsed) = parse_extension_detail_extended_message(&raw) {
                        ext_msgs.push(ext_parsed);
                    }
                }
            }
        }
        for msg in msgs {
            match msg {
                ExtensionDetailMessage::Install { extension_id } => {
                    if let Some((ns, name)) = extension_id.split_once('.') {
                        if self
                            .view
                            .extensions_view
                            .execute_install_sync(ns, name, None)
                            .is_ok()
                        {
                            self.register_extension_contributions_by_id(&extension_id);
                        }
                    }
                }
                ExtensionDetailMessage::Uninstall { extension_id } => {
                    if self
                        .view
                        .extensions_view
                        .uninstall_extension(&extension_id)
                        .is_ok()
                    {
                        self.extension_disposables
                            .remove(&extension_id.to_ascii_lowercase());
                    }
                }
                ExtensionDetailMessage::Enable { extension_id } => {
                    if self
                        .view
                        .extensions_view
                        .set_extension_enabled(&extension_id, true)
                        .is_ok()
                    {
                        self.register_extension_contributions_by_id(&extension_id);
                    }
                }
                ExtensionDetailMessage::Disable { extension_id } => {
                    if self
                        .view
                        .extensions_view
                        .set_extension_enabled(&extension_id, false)
                        .is_ok()
                    {
                        self.extension_disposables
                            .remove(&extension_id.to_ascii_lowercase());
                    }
                }
                ExtensionDetailMessage::SwitchPreRelease {
                    extension_id,
                    pre_release,
                } => {
                    self.view
                        .extensions_view
                        .mark_pre_release(&extension_id, pre_release);
                    if let Some((ns, name)) = extension_id.split_once('.') {
                        if let Some(inst) = self.view.extensions_view.installer.clone() {
                            if let Ok(rt) = tokio::runtime::Runtime::new() {
                                let _ = rt.block_on(inst.install_from_marketplace_with_options(
                                    ns,
                                    name,
                                    None,
                                    pre_release,
                                ));
                                self.view.extensions_view.refresh_installed();
                                self.register_extension_contributions_by_id(&extension_id);
                            }
                        }
                    }
                }
                ExtensionDetailMessage::Update { extension_id } => {
                    if let Some((ns, name)) = extension_id.split_once('.') {
                        let ver = self
                            .view
                            .extensions_view
                            .available_updates
                            .get(&extension_id.to_ascii_lowercase())
                            .cloned();
                        if self
                            .view
                            .extensions_view
                            .execute_install_sync(ns, name, ver.as_deref())
                            .is_ok()
                        {
                            self.view
                                .extensions_view
                                .available_updates
                                .remove(&extension_id.to_ascii_lowercase());
                            self.register_extension_contributions_by_id(&extension_id);
                        }
                    }
                }
            }
        }
        for ext_msg in ext_msgs {
            self.handle_extension_detail_extended_message(ext_msg);
        }
    }

    fn bridge_revisions_snapshot(&self) -> (u64, u64, u64, u64, u64, u64, u64, u64, u64) {
        (
            self.synced_output_revision,
            self.synced_terminal_revision,
            self.synced_webview_revision,
            self.synced_webview_view_revision,
            self.synced_custom_editor_revision,
            self.synced_status_bar_revision.load(Ordering::SeqCst),
            self.synced_window_revision.load(Ordering::SeqCst),
            self.synced_test_revision.load(Ordering::SeqCst),
            self.synced_tree_refresh_revision.load(Ordering::SeqCst),
        )
    }

    pub fn sync_all(&mut self) {
        let _ = self.sync_all_reporting_change();
    }

    fn sync_all_reporting_change(&mut self) -> bool {
        let mut changed = false;
        let had_task_events = self.task_runner.running_task_count() > 0;
        let out_before = self.view.output_panel.channels.iter().map(|c| c.lines.len()).sum::<usize>();
        self.poll_tasks();
        if had_task_events
            || self.view.output_panel.channels.iter().map(|c| c.lines.len()).sum::<usize>()
                != out_before
        {
            changed = true;
        }

        let drained_cmds = self.drain_pending_command_effects_returning();
        if !drained_cmds.is_empty() {
            changed = true;
        }

        if !self.pending_lsp_results.lock().is_empty() {
            self.drain_pending_lsp_results();
            changed = true;
        }
        if !self.pending_dap_events.lock().is_empty()
            || !self.pending_dap_snapshots.lock().is_empty()
        {
            self.drain_pending_dap_events();
            changed = true;
        }

        let bridge_before = self.bridge_revisions_snapshot();
        let tracked_before_len = self.tracked_documents.len();
        let active_before = self.tracked_active_uri.clone();
        let diags_changed = self.sync_bridge_state_reporting_change();
        if diags_changed
            || self.bridge_revisions_snapshot() != bridge_before
            || self.tracked_documents.len() != tracked_before_len
            || self.tracked_active_uri != active_before
        {
            changed = true;
        }

        self.sync_focus_context_keys();
        if self.sync_configuration_if_needed() {
            changed = true;
        }
        self.wire_clipboard_on_open_editors();
        if self.collect_workspace_git_scan() {
            changed = true;
        }
        if self.collect_scm_refresh() {
            changed = true;
        }
        if self.sync_git_blame_and_timeline_reporting_change() {
            changed = true;
        }
        if self.sync_window_title_changed() {
            changed = true;
        }
        changed
    }

    /// Reload the branch and change lists (or detect external `git init` / `.git` removal).
    pub fn request_scm_refresh(&mut self) {
        if !self.background_git {
            let _ = self.view.refresh_scm();
            return;
        }
        if self.git_jobs.status.is_some() {
            self.git_jobs.status_dirty = true;
            return;
        }
        if let Some(backend) = self.view.scm_view.git_backend.clone() {
            let key = backend.root().to_path_buf();
            let wake = self.wake_callback.clone();
            self.git_jobs.status = Some(GitJob::spawn_with_wake(key, wake, move || {
                refresh_repo_status(backend.as_ref())
            }));
        } else if let Some(ws_root) = self.view.scm_view.workspace_root().map(Path::to_path_buf) {
            let key = ws_root.clone();
            let wake = self.wake_callback.clone();
            self.git_jobs.status = Some(GitJob::spawn_with_wake(key, wake, move || {
                probe_workspace_git(&ws_root)
            }));
        }
    }

    /// Start finding the Git repositories of the open folders on another thread. Each one
    /// costs several `git` runs, which made opening a folder take seconds before the window
    /// could draw; the Source Control view and status bar fill in when the scan ends.
    pub(super) fn spawn_workspace_git_scan(&mut self, folders: Vec<PathBuf>) {
        let git_binary = self.view.scm_view.git_binary().to_string();
        let wake = Arc::clone(&self.git_jobs.late_wake);
        let roots = folders.clone();
        let (sender, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            rustcode_platform::startup_trace::mark("git scan started");
            let refs: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
            let mut found = crate::scm::ScmMultiRepoState::new();
            found.discover(&refs, 3, &git_binary);
            rustcode_platform::startup_trace::mark("git scan finished");
            let _ = sender.send(found);
            let cb = wake.lock().clone();
            if let Some(cb) = cb {
                cb();
            }
        });
        self.git_jobs.workspace_scan = Some(GitJob::from_receiver(folders, answer));
    }

    /// Apply a finished workspace repository scan, as the synchronous folder open does.
    fn collect_workspace_git_scan(&mut self) -> bool {
        let Some((folders, answer)) = take_finished(&mut self.git_jobs.workspace_scan) else {
            return false;
        };
        let current: Vec<PathBuf> = self
            .view
            .workspace
            .folders()
            .iter()
            .map(|f| f.path.clone())
            .collect();
        if current != folders {
            // The folders changed while the scan ran; their own scan is on its way.
            return false;
        }
        let Some(found) = answer else {
            return false;
        };
        let discovered = self.view.scm_view.adopt_discovered_repos(found);
        // The scan already loaded the graph and sync data of the repositories it found, so
        // only a folder inside a repository (found by looking up, not down) loads them here.
        if discovered == 0 {
            if let Some(first) = folders.first() {
                let _ = self.view.open_workspace_git(first);
            }
            self.view.scm_view.refresh_graph_and_sync_status();
        }
        self.view.sync_scm_status_bar();
        self.invalidate_git_caches();
        self.sync_git_blame_and_timeline();
        self.sync_active_editor_git_gutter();
        self.sync_live_status_bar_items();
        true
    }

    fn collect_scm_refresh(&mut self) -> bool {
        let Some((key, answer)) = take_finished(&mut self.git_jobs.status) else {
            return false;
        };
        let mut updated = false;
        match answer {
            Some(GitStatusRefreshOutcome::Loaded(repo)) => {
                // The workspace may have changed while the query ran.
                let current = self.view.scm_view.git_backend.as_ref();
                if current.is_some_and(|backend| backend.root() == repo.root) {
                    self.view.scm_view.repo = repo;
                    self.view.scm_view.apply_untracked_mode();
                    self.view.scm_view.refresh_graph_and_sync_status();
                    self.view.sync_scm_status_bar();
                    self.sync_active_editor_git_gutter();
                    self.sync_live_status_bar_items();
                    updated = true;
                }
            }
            Some(GitStatusRefreshOutcome::Discovered { backend, repo }) => {
                if self.view.scm_view.git_backend.is_none()
                    && self
                        .view
                        .scm_view
                        .workspace_root()
                        .is_some_and(|ws| ws == key)
                {
                    self.view.scm_view.set_git_backend(backend);
                    self.view.scm_view.repo = repo;
                    self.view.scm_view.apply_untracked_mode();
                    self.view.scm_view.refresh_graph_and_sync_status();
                    self.view.sync_scm_status_bar();
                    self.invalidate_git_caches();
                    self.sync_git_blame_and_timeline();
                    self.sync_active_editor_git_gutter();
                    self.sync_live_status_bar_items();
                    updated = true;
                }
            }
            Some(GitStatusRefreshOutcome::NotAGitRepository) => {
                let current = self.view.scm_view.git_backend.as_ref();
                if current.is_some_and(|backend| backend.root() == key) {
                    self.view.scm_view.mark_not_a_git_repo(None);
                    self.view.sync_scm_status_bar();
                    self.invalidate_git_caches();
                    self.sync_git_blame_and_timeline();
                    updated = true;
                }
            }
            Some(GitStatusRefreshOutcome::Unchanged) | None => {}
        }
        if std::mem::take(&mut self.git_jobs.status_dirty) {
            self.request_scm_refresh();
        }
        updated
    }

    pub fn poll_runtime_events(&mut self) {
        let _ = self.poll_runtime_events_reporting_change();
    }

    /// Poll all window-level runtime sources (PTYs, notebooks, remote views, tasks, LSP/DAP,
    /// extension bridge, background git). Returns `true` only when visible state may have changed.
    pub fn poll_runtime_events_reporting_change(&mut self) -> bool {
        let started = std::time::Instant::now();
        self.sync_terminal_pty_mode();
        let _ = self.flush_pending_settings_writes();
        let mut changed = !self.poll_terminal_ptys().is_empty();
        if self.drain_terminal_panel_events() {
            changed = true;
        }
        self.sync_editor_terminal_tabs();
        let nb_active_before = self.notebook_runs.is_active();
        if !self.view.editor_area.notebooks.is_empty() || nb_active_before {
            self.poll_notebooks();
            if nb_active_before || self.notebook_runs.is_active() {
                changed = true;
            }
        }
        if self.poll_builtin_webview_tabs() {
            changed = true;
        }
        if self.drain_testing_extended_actions() {
            changed = true;
        }
        let containers_before = self.remote_views.is_listing_containers();
        let remote_before = self.view.remote_explorer.current.clone();
        self.poll_remote_views();
        if containers_before != self.remote_views.is_listing_containers()
            || remote_before != self.view.remote_explorer.current
        {
            changed = true;
        }
        if self.poll_search_jobs() {
            changed = true;
        }
        if self.poll_marketplace_jobs() {
            changed = true;
        }
        if !self.view.editor_area.webviews.is_empty()
            || !self.view.editor_area.split_webviews.is_empty()
        {
            self.sync_webview_outbound_messages();
        }
        if self.sync_all_reporting_change() {
            changed = true;
        }
        // Phase 4: AutoSave timer tick (`afterDelay` only when enabled; default is `"off"`).
        if self.tick_auto_save() > 0 {
            changed = true;
        }
        // Phase 5: Disk hot-reload of settings.json / keybindings.json runs automatically on
        // `ConfigurationFileWatcher`'s background thread, bumping `self.config.revision()` which
        // `sync_configuration_if_needed()` picks up on the next poll tick.
        // Phase 6: Wire & drain LSP Server->Client events, DAP extended/reverse requests,
        // Hierarchy lazy-load, SCM extended actions, Diff actions, Settings/Keybindings UI actions.
        self.wire_all_attached_lsp_clients();
        if self.drain_lsp_server_events() {
            changed = true;
        }
        if self.poll_dap_extended() {
            changed = true;
        }
        self.drain_hierarchy_lazy_requests();
        self.drain_scm_extended_actions();
        self.sync_active_diff_editor_actions();
        self.process_settings_ui_open_json_requests();
        self.process_keybindings_extended_actions();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if self.view.notifications.tick_toasts(now_ms) > 0 {
            changed = true;
        }
        self.sync_live_status_bar_items();
        report_slow("background poll", started);
        changed
    }

    /// Returns `true` when any live background producer on this window needs active periodic polling.
    pub fn has_active_background_work(&self) -> bool {
        if self
            .view
            .terminal_panel
            .manager
            .terminals()
            .iter()
            .any(|t| !t.exited && t.has_pty())
        {
            return true;
        }
        if self.task_runner.running_task_count() > 0 {
            return true;
        }
        if self.git_jobs.status.is_some()
            || self.git_jobs.status_dirty
            || self.git_jobs.workspace_scan.is_some()
            || self.git_jobs.history.is_some()
            || self.git_jobs.blame.is_some()
            || self.search_job.is_some()
            || self.marketplace_jobs.has_pending()
            || !self.pending_installed_extensions.is_empty()
        {
            return true;
        }
        if !self.pending_lsp_results.lock().is_empty()
            || !self.pending_lsp_server_events.lock().is_empty()
            || !self.pending_dap_events.lock().is_empty()
            || !self.pending_dap_snapshots.lock().is_empty()
            || !self.pending_dap_async_results.lock().is_empty()
            || self.dap_client.is_some()
            || self.auto_save.next_deadline().is_some()
            || !self.command_sink.pending_commands.lock().is_empty()
            || self.notebook_runs.is_active()
            || self.remote_views.is_listing_containers()
            || !self.remote_requests.is_empty()
            || self.pending_debug_start
            || self.pending_ext_host_restart_request
            || !self.pending_activation_events.is_empty()
            || !self.pending_deactivation_extension_ids.is_empty()
            || !self.pending_ext_debug_starts.is_empty()
            || !self.pending_update_requests.is_empty()
            || !self.pending_migration_requests.is_empty()
        {
            return true;
        }
        if !self.view.editor_area.webviews.is_empty()
            || !self.view.editor_area.split_webviews.is_empty()
            || !self.view.sidebar_webview_editors.is_empty()
            || !self.view.simple_browsers.is_empty()
            || !self.view.pdf_previews.is_empty()
        {
            return true;
        }
        if let Some(bridge) = &self.language_bridge {
            if bridge.status_bar_manager.revision()
                != self.synced_status_bar_revision.load(Ordering::SeqCst)
                || bridge.window_manager.revision()
                    != self.synced_window_revision.load(Ordering::SeqCst)
                || bridge.test_manager.revision()
                    != self.synced_test_revision.load(Ordering::SeqCst)
                || bridge.provider_registry.tree_refresh_revision()
                    != self.synced_tree_refresh_revision.load(Ordering::SeqCst)
                || bridge.output_manager.revision() != self.synced_output_revision
                || bridge.terminal_manager.revision() != self.synced_terminal_revision
                || bridge.webview_manager.revision() != self.synced_webview_revision
                || bridge.webview_view_manager.revision() != self.synced_webview_view_revision
                || bridge.custom_editor_manager.revision() != self.synced_custom_editor_revision
                || bridge.scm_manager.revision() != self.synced_scm_revision
                || bridge.debug_manager.revision() != self.synced_debug_revision
                || bridge.task_manager.revision() != self.synced_task_revision
                || bridge.auth_manager.revision() != self.synced_auth_revision
                || bridge.vfs_manager.revision() != self.synced_vfs_revision
                || bridge.comments_manager.revision() != self.synced_comments_revision
            {
                return true;
            }
        }
        false
    }

    /// Returns the earliest pending debounce timer deadline on this window (Search or
    /// Extensions marketplace search), or `None` when no window-level timer is scheduled.
    pub fn next_wake_deadline(&self) -> Option<std::time::Instant> {
        let mut earliest: Option<std::time::Instant> = None;
        for candidate in [
            self.next_search_deadline(),
            self.next_marketplace_wake_deadline(),
            self.auto_save.next_deadline(),
        ]
        .into_iter()
        .flatten()
        {
            earliest = Some(match earliest {
                Some(cur) => cur.min(candidate),
                None => candidate,
            });
        }
        earliest
    }

    /// Returns `true` when any LSP client for an open document is running and may push async diagnostics.
    pub fn has_active_lsp_clients(&self) -> bool {
        let Some(bridge) = &self.language_bridge else {
            return false;
        };
        self.tracked_documents
            .values()
            .any(|(lang, _)| bridge.lsp_manager.get_client(lang).is_some_and(|c| c.is_running()))
    }

    pub fn poll_terminal_ptys(&mut self) -> Vec<String> {
        let updated = self.view.terminal_panel.poll_all_ptys();
        if let Some(bridge) = self.language_bridge.clone() {
            let pairs: Vec<(String, String)> = self
                .ext_terminal_map
                .iter()
                .map(|(ext_id, local_id)| (ext_id.clone(), local_id.clone()))
                .collect();
            let mut changed_ext = false;
            for (ext_id, local_id) in pairs {
                let Some(term) = self.view.terminal_panel.manager.terminal(&local_id) else {
                    continue;
                };
                if let Some(ext_state) = bridge.terminal_manager.get_terminal(&ext_id) {
                    if (ext_state.rows != Some(term.rows) || ext_state.cols != Some(term.cols))
                        && bridge
                            .terminal_manager
                            .resize_terminal(&ext_id, term.rows, term.cols)
                            .is_ok()
                    {
                        changed_ext = true;
                    }
                    if term.exited
                        && !ext_state.has_exited
                        && bridge
                            .terminal_manager
                            .notify_terminal_exit(&ext_id, term.exit_code)
                            .is_ok()
                    {
                        changed_ext = true;
                    }
                }
            }
            if changed_ext {
                let _ = bridge.terminal_manager.take_pending_lifecycle_events();
                self.synced_terminal_revision = bridge.terminal_manager.revision();
            }
            self.poll_ext_pseudoterminals(&bridge);
            let _ = self.forward_terminal_shell_integration_events(&bridge);
        }
        updated
    }

    pub fn sync_webview_outbound_messages(&mut self) {
        let bridge = self.language_bridge.clone();
        for wv in self.view.editor_area.webviews.values_mut() {
            let msgs = wv.drain_messages_to_host();
            if wv.ext_host_manager.is_none() && !msgs.is_empty() {
                if let Some(b) = &bridge {
                    for msg in msgs {
                        let _ = b.webview_manager.receive_message_from_webview(&wv.id, msg);
                    }
                }
            }
        }
        for wv in self.view.editor_area.split_webviews.values_mut() {
            let msgs = wv.drain_messages_to_host();
            if wv.ext_host_manager.is_none() && !msgs.is_empty() {
                if let Some(b) = &bridge {
                    for msg in msgs {
                        let _ = b.webview_manager.receive_message_from_webview(&wv.id, msg);
                    }
                }
            }
        }
    }

    pub fn sync_diagnostics(&mut self) {
        let _ = self.sync_diagnostics_reporting_change();
    }

    fn sync_diagnostics_reporting_change(&mut self) -> bool {
        let mut all_diags: HashMap<String, Vec<LspDiagnostic>> = self
            .language_bridge
            .as_ref()
            .map(|b| b.get_all_diagnostics())
            .unwrap_or_default();
        for (uri, task_diags) in self.task_runner.diagnostics.get_all_diagnostics_with_owners() {
            all_diags.entry(uri).or_default().extend(task_diags);
        }
        let mut changed = false;
        let prev_uris: Vec<String> = self.synced_diagnostics.keys().cloned().collect();
        for uri in prev_uris {
            if !all_diags.contains_key(&uri) {
                self.view.update_lsp_problems(&uri, &[]);
                changed = true;
            }
        }
        for (uri, diags) in &all_diags {
            if self.synced_diagnostics.get(uri) != Some(diags) {
                self.view.update_lsp_problems(uri, diags);
                changed = true;
            }
        }
        self.synced_diagnostics = all_diags;
        changed
    }

    fn wire_clipboard_on_open_editors(&mut self) {
        let mut all_wired = true;
        for uri in self.view.editor_area.editors.keys() {
            if !self.clipboard_wired_keys.contains(&(0, uri.clone())) {
                all_wired = false;
                break;
            }
        }
        if all_wired {
            for (gid, uri) in self.view.editor_area.split_editors.keys() {
                if !self.clipboard_wired_keys.contains(&(*gid, uri.clone())) {
                    all_wired = false;
                    break;
                }
            }
        }
        if all_wired {
            return;
        }
        let read_cb = Arc::clone(&self.clipboard_backend);
        let write_cb = Arc::clone(&self.clipboard_backend);
        let read_fn: rustcode_editor::ClipboardReadFn =
            Arc::new(move || read_cb.read_text().ok());
        let write_fn: rustcode_editor::ClipboardWriteFn = Arc::new(move |text: &str| {
            let _ = write_cb.write_text(text);
        });
        self.clipboard_wired_keys.clear();
        for (uri, editor) in &mut self.view.editor_area.editors {
            editor.set_clipboard_callbacks(Arc::clone(&read_fn), Arc::clone(&write_fn));
            self.clipboard_wired_keys.insert((0, uri.clone()));
        }
        for ((gid, uri), editor) in &mut self.view.editor_area.split_editors {
            editor.set_clipboard_callbacks(Arc::clone(&read_fn), Arc::clone(&write_fn));
            self.clipboard_wired_keys.insert((*gid, uri.clone()));
        }
    }

    fn wire_extensions_clipboard(&mut self) {
        let read_cb = Arc::clone(&self.clipboard_backend);
        let write_cb = Arc::clone(&self.clipboard_backend);
        let read_fn: rustcode_editor::ClipboardReadFn =
            Arc::new(move || read_cb.read_text().ok());
        let write_fn: rustcode_editor::ClipboardWriteFn = Arc::new(move |text: &str| {
            let _ = write_cb.write_text(text);
        });
        self.view
            .extensions_view
            .set_clipboard_callbacks(read_fn, write_fn);
    }

    fn workspace_root_for_uri(&self, uri: Option<&str>) -> PathBuf {
        if let Some(u) = uri {
            let p = rustcode_platform::file_uri_to_path(u);
            if let Some(folder) = self.view.workspace.get_folder_for_path(&p) {
                return folder.path.clone();
            }
            if let Some(parent) = p.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                return parent.to_path_buf();
            }
        }
        self.view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.clone())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    fn ensure_lsp_for_language_and_open(&mut self, uri: &str, lang_id: &str) {
        if lang_id.is_empty() || lang_id == "plaintext" || lang_id == "*" {
            return;
        }
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        if bridge.lsp_manager.get_config(lang_id).is_none() {
            return;
        }
        if let Some(existing_client) = bridge.lsp_manager.get_client(lang_id) {
            self.wire_lsp_client_handlers(lang_id, &existing_client);
            return;
        }
        if bridge.lsp_manager.is_language_failed(lang_id) {
            return;
        }
        let ws_root = self.workspace_root_for_uri(Some(uri));
        if !self.is_workspace_trusted() {
            if let Some(cfg) = bridge.lsp_manager.get_config(lang_id) {
                // Only a server binary the workspace itself supplies is gated: a relative path
                // (`./bin/server`) resolves inside the workspace. Absolute paths come from user
                // settings or defaults, which stay trusted; workspace-level server path settings
                // are already filtered out of the configuration in Restricted Mode.
                let cmd_path = Path::new(&cfg.command);
                let is_rel_or_ws = !cmd_path.is_absolute()
                    && (cfg.command.contains('/') || cfg.command.contains('\\'));
                let has_ws_lsp_setting = [
                    "rust-analyzer.server.path".to_string(),
                    format!("{lang_id}.serverPath"),
                    format!("{lang_id}.executablePath"),
                ]
                .iter()
                .any(|k| self.config.inspect(k, None).workspace_value.is_some());
                if is_rel_or_ws || has_ws_lsp_setting {
                    self.push_restricted_action_prompt(&format!(
                        "Auto-starting language server '{}' for '{}'",
                        cfg.command, lang_id
                    ));
                    return;
                }
            }
        }
        let key = (lang_id.to_string(), ws_root.clone());
        if !self.lsp_spawn_attempted.insert(key) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let docs_for_lang: Vec<(String, String, i32, String)> = self
            .view
            .editor_area
            .editors
            .iter()
            .filter_map(|(u, ed)| {
                let (d_lang, d_ver, d_text) = if let Some(doc) = &ed.document {
                    let d = doc.read();
                    (d.language_id.clone(), d.version_id as i32, d.text())
                } else {
                    ("plaintext".to_string(), 1, ed.text())
                };
                if d_lang == lang_id {
                    Some((u.clone(), d_lang, d_ver, d_text))
                } else {
                    None
                }
            })
            .collect();
        let lang = lang_id.to_string();
        let command = bridge
            .lsp_manager
            .get_config(lang_id)
            .map(|cfg| cfg.command)
            .unwrap_or_default();
        let log = {
            let lang_id = lang.clone();
            let events = Arc::clone(&self.pending_lsp_server_events);
            let wake = self.wake_callback.clone();
            move |message: String| {
                events.lock().push(phase6_dev_git::PendingLspServerEvent::Lifecycle {
                    language_id: lang_id.clone(),
                    message,
                });
                if let Some(cb) = &wake {
                    cb();
                }
            }
        };
        if rustcode_protocols::lsp::BuiltinLanguageService::supports_language(&lang)
            && bridge.lsp_manager.server_binary_missing(&lang, &ws_root)
        {
            // Hand-test note L1: with no web language server installed, the built-in
            // JS/TS/HTML/CSS/JSON support answers. Say so once per server, as information.
            bridge
                .lsp_manager
                .record_failure(&lang, format!("{command} is not installed"));
            let once_key = (format!("missing-server:{command}"), ws_root.clone());
            if self.lsp_spawn_attempted.insert(once_key) {
                log(lsp_builtin_fallback_message(&command, &lang));
            }
            return;
        }
        log(format!(
            "[info] Starting {command} for {} files in {}",
            crate::statusbar::pickers::language_display_name(&lang),
            ws_root.display()
        ));
        handle.spawn(async move {
            match bridge
                .lsp_manager
                .ensure_server_for_language(&lang, &ws_root)
                .await
            {
                Ok(Some(client)) => {
                    log(format!("[info] {command} started."));
                    if client.is_running() {
                        for (doc_uri, doc_lang, doc_ver, doc_text) in docs_for_lang {
                            let _ = client.did_open(&doc_uri, &doc_lang, doc_ver, &doc_text).await;
                        }
                    }
                }
                Ok(None) | Err(_) => {
                    let reason = bridge
                        .lsp_manager
                        .get_failure_reason(&lang)
                        .unwrap_or_else(|| "the server did not start".to_string());
                    log(lsp_start_failure_message(&command, &reason));
                }
            }
        });
    }

    fn ensure_lsp_for_open_documents(&mut self) {
        let docs: Vec<(String, String)> = self
            .view
            .editor_area
            .editors
            .iter()
            .filter_map(|(uri, ed)| {
                ed.document
                    .as_ref()
                    .map(|d| (uri.clone(), d.read().language_id.clone()))
            })
            .collect();
        for (uri, lang_id) in docs {
            self.ensure_lsp_for_language_and_open(&uri, &lang_id);
        }
    }

    /// Open a folder the user picked. The desktop app does it through
    /// `pending_open_folder_request`: another window may have the folder open already.
    pub fn request_open_folder(&mut self, root: &Path) {
        self.unclear_recent_workspace(root);
        if self.confirm_dirty_close {
            self.pending_open_folder_request = Some(root.to_path_buf());
        } else {
            self.open_workspace(root);
        }
    }

    pub fn open_workspace(&mut self, root: &Path) {
        let root_buf = rustcode_platform::strip_windows_verbatim_prefix(root.to_path_buf());
        self.unclear_recent_workspace(&root_buf);
        self.view.workspace = crate::workspace::Workspace::from_folder(root_buf.clone());
        self.view
            .explorer
            .model
            .sync_from_workspace(&self.view.workspace);
        self.view
            .explorer
            .model
            .expanded_paths
            .insert(root_buf.clone());
        self.view.terminal_panel.default_cwd = Some(root_buf.clone());
        self.sync_terminal_workspace_paths();
        let ws_uri = rustcode_platform::path_to_file_uri(&root_buf);
        self.view
            .terminal_panel
            .set_workspace_scope(Some(ws_uri.clone()));
        self.task_runner.set_workspace_scope(Some(ws_uri));
        if let Some(term) = self.view.terminal_panel.manager.active_terminal_mut() {
            if !term.has_pty() && term.lines.is_empty() && term.input_buffer.is_empty() && !term.exited
            {
                term.cwd = root_buf.clone();
            }
        }
        if let Some(bridge) = &self.language_bridge {
            bridge.set_workspace_folders(vec![rustcode_ext_host::ExtWorkspaceFolder::from_path(
                0,
                &root_buf,
            )]);
        }
        let _ = self.view.open_workspace_git(&root_buf);
        if root_buf.join(".vscode").join("settings.json").is_file() {
            let _ = self.config.load_workspace_settings_from_disk(&root_buf);
        }
        let _ = self.view.debug_sidebar.load_launch_json(&root_buf);
        let _ = self.storage_backend.add_recent_workspace(&root_buf);
        self.load_workspace_tasks();
        self.sync_extensions_workspace_context();
        self.invalidate_git_caches();
        self.sync_workspace_backup_root();
        self.trust_banner_session_dismissed = false;
        self.view.trust_banner_dismissed = false;
        self.last_synced_view_banner_dismissed = false;
        self.sync_workspace_trust();
        self.apply_workspace_after_folder_change();
        self.sync_configuration();
        self.sync_focus_context_keys();
        self.sync_git_blame_and_timeline();
        self.sync_persisted_breakpoints();
        if self.is_workspace_trusted() {
            self.run_folder_open_tasks();
        }
    }

    pub fn open_path(&mut self, path: &Path, is_preview: bool) -> bool {
        let started = std::time::Instant::now();
        let opened = self.open_path_inner(path, is_preview);
        report_slow("open file", started);
        opened
    }

    fn open_path_inner(&mut self, path: &Path, is_preview: bool) -> bool {
        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
        if cleaned
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("code-workspace"))
            && cleaned.is_file()
        {
            return self.open_workspace_file(&cleaned).is_ok();
        }
        if crate::webview::is_pdf_path(&cleaned.to_string_lossy()) && cleaned.is_file() {
            return self.open_pdf_file(&cleaned, is_preview);
        }
        if cleaned
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("code-search"))
            && cleaned.is_file()
        {
            return self.open_code_search_file(&cleaned);
        }
        let uri = self
            .view
            .editor_area
            .find_open_tab_uri_for_path(&cleaned)
            .unwrap_or_else(|| rustcode_platform::path_to_file_uri(&cleaned));
        let title = cleaned
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("untitled")
            .to_string();

        if self.view.editor_area.any_editor_for_uri(&uri).is_some() {
            self.open_file(&uri, &title, "", is_preview);
            return true;
        }

        // Evaluate Workspace Trust for files outside the active workspace folders.
        let inside_workspace = self
            .view
            .workspace
            .folders()
            .iter()
            .any(|f| rustcode_platform::path_starts_with(&cleaned, &f.path));
        if !inside_workspace && self.trust_service.is_enforcing() {
            match self.trust_service.evaluate_untrusted_file(&uri) {
                rustcode_platform::trust::UntrustedFileDecision::OpenInNewRestrictedWindow => {
                    self.pending_restricted_file_opens.push(cleaned.clone());
                    let msg = self.localizer.chrome("trust.bannerMessage");
                    self.view.notifications.push_builtin_info(
                        "builtin:untrustedExternalFile",
                        &format!("Opening '{}' in a Restricted Mode window. {msg}", title),
                        &[],
                    );
                    return false;
                }
                // VS Code asks only when a folder is open: files opened into an empty window
                // just open.
                rustcode_platform::trust::UntrustedFileDecision::PromptUser
                    if !self.view.workspace.folders().is_empty() =>
                {
                    self.prompt_untrusted_file_open(cleaned, is_preview);
                    return false;
                }
                rustcode_platform::trust::UntrustedFileDecision::PromptUser => {}
                rustcode_platform::trust::UntrustedFileDecision::AllowTrusted
                | rustcode_platform::trust::UntrustedFileDecision::AllowUntrusted => {}
            }
        }

        self.open_decoded_file(&uri, &title, &cleaned, is_preview)
    }

    /// Explorer "Compare with Selected": open a diff of `left` (the file selected for compare)
    /// against `right`.
    fn compare_files(&mut self, left: &Path, right: &Path) {
        let read = |p: &Path| std::fs::read(p).map(|b| String::from_utf8_lossy(&b).into_owned());
        match (read(left), read(right)) {
            (Ok(original), Ok(modified)) => {
                let name = |p: &Path| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                };
                let title = format!("{} \u{2194} {}", name(left), name(right));
                let uri = format!(
                    "diff://compare/{}|{}",
                    left.to_string_lossy().replace('\\', "/"),
                    right.to_string_lossy().replace('\\', "/")
                );
                self.view.editor_area.open_diff(&uri, &title, &original, &modified);
                self.view.focused_region = FocusedRegion::Editor;
            }
            (Err(err), _) | (_, Err(err)) => {
                self.view.notifications.push_builtin_info(
                    "builtin:compareFiles",
                    &format!("Unable to compare the files: {err}"),
                    &[],
                );
            }
        }
    }

    /// VS Code's dialog for opening a file from outside a trusted workspace
    /// (`security.workspace.trust.untrustedFiles: "prompt"`): Open, Open in Restricted Mode, or
    /// Cancel, with a box to remember the choice.
    fn prompt_untrusted_file_open(&mut self, path: PathBuf, is_preview: bool) {
        let detail = format!(
            "You are trying to open untrusted files in a workspace which is trusted.\n\n\
             This is equivalent to adding the files to the trusted workspace. If you don't \
             trust the source of these files, we recommend to open them in Restricted Mode in a \
             new window as the files may be malicious.\n\n{}",
            path.display()
        );
        self.pending_untrusted_file_open = Some((path, is_preview));
        self.view.notifications.push_builtin_modal(
            UNTRUSTED_FILE_PROMPT_ID,
            rustcode_ext_host::window::NotificationSeverity::Info,
            "Do you want to allow untrusted files in this workspace?",
            Some(&detail),
            &[UNTRUSTED_FILE_OPEN, UNTRUSTED_FILE_RESTRICTED, "Cancel"],
        );
        self.view.notifications.set_dialog_extras(
            UNTRUSTED_FILE_PROMPT_ID,
            &[],
            Some("Remember my decision for all workspaces".to_string()),
        );
        self.sync_focus_context_keys();
    }

    fn answer_untrusted_file_prompt(&mut self, choice: Option<&str>) {
        let remember = self.view.notifications.checkbox_checked(UNTRUSTED_FILE_PROMPT_ID);
        self.view.notifications.dismiss_local(UNTRUSTED_FILE_PROMPT_ID);
        let Some((path, is_preview)) = self.pending_untrusted_file_open.take() else {
            return;
        };
        let remembered = match choice {
            Some(UNTRUSTED_FILE_OPEN) => Some("open"),
            Some(UNTRUSTED_FILE_RESTRICTED) => Some("newWindow"),
            _ => None,
        };
        if let (true, Some(value)) = (remember, remembered) {
            self.persist_user_setting("security.workspace.trust.untrustedFiles", serde_json::json!(value));
        }
        match choice {
            Some(UNTRUSTED_FILE_OPEN) => {
                let uri = rustcode_platform::path_to_file_uri(&path);
                let title = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("untitled")
                    .to_string();
                self.open_decoded_file(&uri, &title, &path, is_preview);
            }
            Some(UNTRUSTED_FILE_RESTRICTED) => self.pending_restricted_file_opens.push(path),
            _ => {}
        }
    }

    /// Open `path` under `uri` after decoding its bytes (BOM, UTF-8, encoding fallback).
    ///
    /// Never turns a failed or non-UTF-8 read into an empty buffer: binary files open in the
    /// read-only hex viewer, unreadable files show an error and open nothing, and only a path
    /// that doesn't exist yet opens as an empty buffer.
    pub(crate) fn open_decoded_file(
        &mut self,
        uri: &str,
        title: &str,
        path: &Path,
        is_preview: bool,
    ) -> bool {
        if self.view.editor_area.any_editor_for_uri(uri).is_some() {
            self.open_file(uri, title, "", is_preview);
            return true;
        }
        if crate::image_preview::is_image_path(path) && path.is_file() {
            self.view
                .editor_area
                .open_image_preview(uri, title, path, is_preview);
            self.view.focused_region = crate::workbench_view::FocusedRegion::Editor;
            self.sync_window_title();
            return true;
        }
        let auto_guess = self
            .config
            .get_for_resource::<bool>("files.autoGuessEncoding", Some(path))
            .unwrap_or(false);
        match TextDocument::open_or_binary_sync(&self.file_system, path, None, auto_guess) {
            Ok(decoded_doc) => {
                if decoded_doc.is_binary {
                    self.open_binary_document_viewer(uri, title, decoded_doc, is_preview);
                    return true;
                }
                let content = decoded_doc.text();
                let encoding = decoded_doc.encoding();
                let meta = decoded_doc.metadata.clone();
                self.open_file(uri, title, &content, is_preview);
                self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
                    if let Some(doc) = &ed.document {
                        let mut d = doc.write();
                        d.encoding = encoding;
                        if let Some(m) = meta.clone() {
                            d.metadata = Some(m);
                            d.is_dirty = false;
                            d.saved_version_id = d.version_id;
                            d.saved_alternative_version_id = d.alternative_version_id;
                        }
                    }
                });
                self.sync_live_status_bar_items();
                true
            }
            Err(rustcode_platform::fs::FileSystemError::NotFound(_)) => {
                self.open_file(uri, title, "", is_preview);
                false
            }
            Err(e) => {
                self.view.notifications.push_builtin_toast(
                    "builtin:openFileFailed",
                    rustcode_ext_host::window::NotificationSeverity::Error,
                    &format!("Unable to open '{title}': {e}"),
                    None,
                    &[],
                );
                false
            }
        }
    }

    pub fn open_file_dialog(&mut self) -> bool {
        let opts = FileDialogOptions {
            title: Some("Open File".to_string()),
            default_directory: self
                .view
                .workspace
                .folders()
                .first()
                .map(|f| f.path.clone()),
            ..Default::default()
        };
        if let Some(path) = self.file_dialog_backend.pick_open_file(&opts) {
            self.open_path(&path, false);
            true
        } else {
            false
        }
    }

    pub fn open_folder_dialog(&mut self) -> bool {
        let opts = FileDialogOptions {
            title: Some("Open Folder".to_string()),
            default_directory: self
                .view
                .workspace
                .folders()
                .first()
                .map(|f| f.path.clone()),
            ..Default::default()
        };
        if let Some(path) = self.file_dialog_backend.pick_open_folder(&opts) {
            self.request_open_folder(&path);
            true
        } else {
            false
        }
    }

    pub fn save_active_file_as(&mut self) -> bool {
        let Some(active_tab) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .cloned()
        else {
            return false;
        };
        let active_uri = active_tab.uri.clone();
        let Some(editor) = self.view.editor_area.active_editor() else {
            return self.save_active_notebook_as();
        };
        let content = editor.text();
        let encoding = editor
            .document
            .as_ref()
            .map(|d| d.read().encoding())
            .unwrap_or_default();
        let existing_path = editor
            .document
            .as_ref()
            .and_then(|d| d.read().path.clone())
            .or_else(|| {
                if rustcode_platform::is_file_uri(&active_uri) || !active_uri.contains("://") {
                    Some(rustcode_platform::file_uri_to_path(&active_uri))
                } else {
                    None
                }
            });

        // An untitled URI names no place on disk to start the dialog from.
        let dialog_path = existing_path
            .as_ref()
            .filter(|_| !active_uri.starts_with("untitled:"));
        let opts = FileDialogOptions {
            title: Some("Save As".to_string()),
            default_directory: dialog_path
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .or_else(|| self.view.workspace.folders().first().map(|f| f.path.clone())),
            default_file_name: dialog_path
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .or_else(|| Some(active_tab.title.clone())),
            ..Default::default()
        };
        let Some(picked_path) = self.file_dialog_backend.pick_save_file(&opts) else {
            return false;
        };
        let target_path = rustcode_platform::strip_windows_verbatim_prefix(picked_path);
        if !self.check_save_as_encoding(&active_uri, &content, encoding) {
            return false;
        }
        let mut temp_doc = TextDocument::new(&content, Some(target_path.clone()), None);
        if temp_doc.save_with_encoding_sync(&self.file_system, encoding).is_err() {
            return false;
        }
        let saved_meta = temp_doc.metadata.clone();

        let mut renamed = false;
        if let Some(old_path) = &existing_path {
            renamed = self.view.editor_area.rename_tab(old_path, &target_path);
        }
        let new_uri = self
            .view
            .editor_area
            .find_open_tab_uri_for_path(&target_path)
            .unwrap_or_else(|| rustcode_platform::path_to_file_uri(&target_path));

        if let Some(nb) = self.view.editor_area.notebooks.get_mut(&new_uri) {
            nb.mark_saved_baseline();
            self.drain_notebook_lsp_sync_events();
        }
        self.notify_testing_file_saved(&new_uri);
        if renamed {
            self.view
                .editor_area
                .for_each_editor_for_uri_mut(&new_uri, |ed| {
                    if let Some(doc) = &ed.document {
                        let mut d = doc.write();
                        d.path = Some(target_path.clone());
                        d.encoding = encoding;
                        if let Some(meta) = saved_meta.clone() {
                            d.mark_saved(meta);
                        }
                    }
                    ed.undo_stack.mark_saved();
                });
            for group in &mut self.view.editor_area.model.groups {
                for tab in &mut group.tabs {
                    if tab.uri == new_uri {
                        tab.is_dirty = false;
                    }
                }
            }
        } else {
            if let Some(idx) = self
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab_index
            {
                self.view.editor_area.close_tab(idx);
            }
            self.open_path(&target_path, false);
        }

        if let Some(bridge) = &self.language_bridge {
            bridge.did_save_document_sync(&new_uri);
        }
        self.backup_service.remove_backup(&active_uri);
        self.backup_service.remove_backup(&new_uri);
        self.view.editor_area.sync_dirty_states();
        self.sync_document_lifecycle();
        self.sync_configuration();
        self.wire_clipboard_on_open_editors();
        true
    }

    pub fn refresh_open_file_from_disk(&mut self, path: &Path) -> bool {
        let Some(uri) = self.view.editor_area.find_open_tab_uri_for_path(path) else {
            return false;
        };
        let mut refreshed = false;
        let doc_opt = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .and_then(|ed| ed.document.clone());
        if let Some(doc) = doc_opt {
            let mut d = doc.write();
            let unchanged = if !d.is_dirty {
                std::fs::read(path)
                    .ok()
                    .and_then(|raw| rustcode_editor::TextEncoding::decode(&raw, None).ok())
                    .is_some_and(|(disk_content, disk_encoding)| {
                        if disk_encoding == d.encoding && disk_content == d.text() {
                            if let Ok(meta) =
                                rustcode_platform::fs::FileSystemService::compute_metadata(
                                    path,
                                    &disk_content,
                                )
                            {
                                d.metadata = Some(meta);
                            }
                            true
                        } else {
                            false
                        }
                    })
            } else {
                false
            };
            if !unchanged {
                d.mark_edited();
                if d.revert_sync(&self.file_system).is_ok() {
                    refreshed = true;
                }
            }
        } else if let Ok(disk_text) = std::fs::read_to_string(path) {
            self.view
                .editor_area
                .for_each_editor_for_uri_mut(&uri, |ed| {
                    *ed.buffer.write() = rustcode_editor::PieceTable::from_str(&disk_text);
                });
            refreshed = true;
        }
        if refreshed {
            let registry = Arc::clone(&self.view.editor_area.grammar_registry);
            let theme = self.theme.current().clone();
            self.view
                .editor_area
                .for_each_editor_for_uri_mut(&uri, |ed| {
                    ed.sync_external_document_change();
                    let pos = ed.primary_position();
                    let line_count = ed.buffer.read().line_count().max(1);
                    let clamped_line = pos.line.min(line_count - 1);
                    let line_utf16_len = ed
                        .buffer
                        .read()
                        .get_line_content(clamped_line)
                        .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
                    ed.set_primary_position(Position::new(
                        clamped_line,
                        pos.column.min(line_utf16_len),
                    ));
                    if let Some(doc) = &ed.document {
                        let lang = doc.read().language_id.clone();
                        ed.set_language(&lang, theme.clone(), &registry);
                    }
                    ed.recompute_folding();
                });
            self.last_blame_disk_check = None;
            self.backup_service.remove_backup(&uri);
            self.view.editor_area.sync_dirty_states();
            self.view
                .editor_area
                .sync_breadcrumbs(Some(&self.view.workspace));
            self.sync_document_lifecycle();
        }
        refreshed
    }

    /// Whether workspace search should execute on a background worker thread.
    pub fn should_run_search_in_background(&self) -> bool {
        self.background_search.unwrap_or(self.background_git)
    }

    /// Returns `true` when a debounced search timer or background search worker is pending.
    pub fn has_pending_search_work(&self) -> bool {
        self.view.search_view.has_pending_debounced_search() || self.search_job.is_some()
    }

    /// Next scheduled search debounce deadline, if any.
    pub fn next_search_deadline(&self) -> Option<std::time::Instant> {
        self.view.search_view.next_debounce_deadline()
    }

    /// Search and Replace in Files read files that aren't UTF-8 as the editor does
    /// (`files.autoGuessEncoding`).
    fn sync_search_encoding_setting(&mut self) {
        self.view.search_view.query.auto_guess_encoding = self
            .config
            .get::<bool>("files.autoGuessEncoding")
            .unwrap_or(false);
    }

    /// Launch a workspace search (asynchronously on a cancellable worker thread when
    /// background execution is enabled, or synchronously in headless mode).
    pub fn start_workspace_search(&mut self) {
        self.sync_search_encoding_setting();
        if let Some(prev) = self.search_job.take() {
            prev.cancel();
        }
        let open_buffers = self.collect_open_editor_buffers();
        if !self.should_run_search_in_background() {
            self.view
                .search_view
                .execute_search_with_buffers(self.view.workspace.folders(), &open_buffers);
            return;
        }
        let generation = self.view.search_view.begin_background_search();
        if !self.view.search_view.is_searching {
            return;
        }
        let folders = self.view.workspace.folders().to_vec();
        let query = self.view.search_view.query.clone();
        let wake = self.wake_callback.clone();
        self.search_job = Some(SearchJob::spawn_with_buffers(
            generation,
            folders,
            query,
            open_buffers,
            wake,
        ));
    }

    /// Advance debounced auto-search timers and collect finished background search results.
    pub fn poll_search_jobs(&mut self) -> bool {
        self.poll_search_jobs_at(std::time::Instant::now())
    }

    /// Deterministic clock variant of [`Self::poll_search_jobs`] for unit tests.
    pub fn poll_search_jobs_at(&mut self, now: std::time::Instant) -> bool {
        let mut updated = false;
        if let Some(job) = &self.search_job {
            if job.generation != self.view.search_view.search_generation() {
                if let Some(stale) = self.search_job.take() {
                    stale.cancel();
                }
            }
        }
        if self.view.search_view.take_due_debounced_search(now) {
            self.start_workspace_search();
            updated = true;
        }
        if let Some((generation, answer)) = SearchJob::try_take(&mut self.search_job) {
            if let Some(outcome) = answer {
                updated |= self
                    .view
                    .search_view
                    .apply_search_result(generation, outcome);
            } else if generation == self.view.search_view.search_generation()
                && self.view.search_view.is_searching
            {
                self.view.search_view.is_searching = false;
                updated = true;
            }
        }
        updated
    }

    /// Apply a replacement to an open dirty editor buffer in place without clobbering unsaved
    /// user edits from disk. Returns `Ok(Some(outcome))` if handled via a dirty open buffer,
    /// or `Ok(None)` when the file is clean or not open in an editor.
    fn try_replace_in_dirty_open_editor(
        &mut self,
        path: &Path,
        single_match: Option<(usize, usize, usize)>,
    ) -> Result<Option<ReplaceFileOutcome>, String> {
        let Some(uri) = self.view.editor_area.find_open_tab_uri_for_path(path) else {
            return Ok(None);
        };
        let Some((is_dirty, current_text)) = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .map(|ed| (ed.is_dirty(), ed.text()))
        else {
            return Ok(None);
        };
        if !is_dirty {
            return Ok(None);
        }

        let query = self.view.search_view.query.clone();
        let replacement = self.view.search_view.replace_text.clone();
        let preserve_case = self.view.search_view.preserve_case;

        let (updated_content, replacements) = match single_match {
            Some((line, start_col, end_col)) => {
                let (next, replaced) = replace_single_match_in_text(
                    &current_text,
                    &query,
                    line,
                    start_col,
                    end_col,
                    &replacement,
                    preserve_case,
                )?;
                (next, usize::from(replaced))
            }
            None => replace_in_text_with_options(&current_text, &query, &replacement, preserve_case)?,
        };

        if replacements == 0 {
            return Ok(Some(ReplaceFileOutcome {
                file_path: path.to_path_buf(),
                replacements: 0,
                updated_content: current_text,
            }));
        }

        if let Some(doc) = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .and_then(|ed| ed.document.clone())
        {
            doc.write().mark_edited();
        }
        self.view
            .editor_area
            .for_each_editor_for_uri_mut(&uri, |ed| {
                *ed.buffer.write() = rustcode_editor::PieceTable::from_str(&updated_content);
                ed.sync_external_document_change();
                let pos = ed.primary_position();
                let line_count = ed.buffer.read().line_count().max(1);
                let clamped_line = pos.line.min(line_count - 1);
                let line_utf16_len = ed
                    .buffer
                    .read()
                    .get_line_content(clamped_line)
                    .map_or(0, |l| l.chars().map(|c| c.len_utf16()).sum());
                ed.set_primary_position(Position::new(
                    clamped_line,
                    pos.column.min(line_utf16_len),
                ));
                ed.recompute_folding();
            });
        self.view.editor_area.sync_dirty_states();
        self.sync_document_lifecycle();

        Ok(Some(ReplaceFileOutcome {
            file_path: path.to_path_buf(),
            replacements,
            updated_content,
        }))
    }

    /// Replace All in files asks first, as VS Code does (hand-test notes N5): "Replace 2
    /// occurrences across 1 file with 'done'?" with Replace / Cancel. Nothing changes until
    /// Replace is chosen.
    pub fn confirm_workspace_replace(&mut self) {
        if self.view.search_view.query.query.trim().is_empty() {
            return;
        }
        self.sync_search_encoding_setting();
        if self.view.search_view.results.file_results.is_empty() {
            // No results shown yet (search still pending): count what Replace All would change.
            let open_buffers = self.collect_open_editor_buffers();
            self.view
                .search_view
                .execute_search_with_buffers(self.view.workspace.folders(), &open_buffers);
        }
        let (occurrences, files) = self.view.search_view.replace_all_counts();
        if occurrences == 0 {
            return;
        }
        let message = crate::search::replace_all_confirmation_message(
            occurrences,
            files,
            &self.view.search_view.replace_text,
        );
        self.view.notifications.push_builtin_modal(
            crate::search::REPLACE_ALL_CONFIRM_ID,
            rustcode_ext_host::window::NotificationSeverity::Info,
            &message,
            None,
            &[crate::search::REPLACE_ALL_CONFIRM_BUTTON, "Cancel"],
        );
        self.sync_focus_context_keys();
    }

    pub fn execute_workspace_replace(&mut self) -> Result<WorkspaceReplaceResult, String> {
        self.sync_search_encoding_setting();
        if self.view.search_view.query.query.trim().is_empty() {
            return Ok(WorkspaceReplaceResult::default());
        }
        let workspace_matching_files = collect_workspace_search_files(
            self.view.workspace.folders(),
            &self.view.search_view.query,
        )?;
        let dismissed = &self.view.search_view.dismissed_files;
        let mut dirty_paths: Vec<PathBuf> = Vec::new();
        let mut skipped = dismissed.clone();
        for group in &self.view.editor_area.model.groups {
            for tab in &group.tabs {
                if self.view.editor_area.is_tab_dirty(tab) && rustcode_platform::is_file_uri(&tab.uri)
                {
                    let p = rustcode_platform::file_uri_to_path(&tab.uri);
                    let matches_workspace_filter = workspace_matching_files
                        .iter()
                        .any(|wf| rustcode_platform::paths_equivalent(wf, &p));
                    let already_skipped = skipped
                        .iter()
                        .any(|s| rustcode_platform::paths_equivalent(s, &p));
                    if matches_workspace_filter && !already_skipped {
                        skipped.insert(p.clone());
                        dirty_paths.push(p);
                    }
                }
            }
        }

        // Capture pre-replace snapshots for cross-file WorkspaceUndoStack before mutating disk/buffers.
        let mut pre_snapshots: Vec<(PathBuf, String)> = Vec::new();
        for wf in &workspace_matching_files {
            if skipped.iter().any(|s| rustcode_platform::paths_equivalent(s, wf)) {
                continue;
            }
            if let Ok(before) = std::fs::read_to_string(wf) {
                pre_snapshots.push((wf.clone(), before));
            }
        }
        for dirty_p in &dirty_paths {
            if let Some(uri) = self.view.editor_area.find_open_tab_uri_for_path(dirty_p) {
                if let Some(ed) = self.view.editor_area.any_editor_for_uri(&uri) {
                    pre_snapshots.push((dirty_p.clone(), ed.text()));
                }
            }
        }

        let mut outcome = replace_in_workspace_with_options(
            self.view.workspace.folders(),
            &self.view.search_view.query,
            &self.view.search_view.replace_text,
            self.view.search_view.preserve_case,
            &skipped,
        )?;
        for modified in &outcome.modified_files {
            self.refresh_open_file_from_disk(&modified.file_path);
        }

        // Safely update open dirty editors in memory without losing unsaved edits on disk.
        for dirty_path in dirty_paths {
            if let Some(dirty_out) = self.try_replace_in_dirty_open_editor(&dirty_path, None)? {
                if dirty_out.replacements > 0 {
                    outcome.files_modified += 1;
                    outcome.total_replacements += dirty_out.replacements;
                    outcome.modified_files.push(dirty_out);
                }
            }
        }

        if !outcome.modified_files.is_empty() {
            let mut undo_changes: Vec<(String, String, String)> = Vec::new();
            for mf in &outcome.modified_files {
                if let Some((_, before)) = pre_snapshots
                    .iter()
                    .find(|(p, _)| rustcode_platform::paths_equivalent(p, &mf.file_path))
                {
                    undo_changes.push((
                        rustcode_platform::path_to_file_uri(&mf.file_path),
                        before.clone(),
                        mf.updated_content.clone(),
                    ));
                }
            }
            self.record_workspace_undo_transaction(
                format!("Replace All '{}'", self.view.search_view.query.query),
                undo_changes,
            );
        }

        self.view.search_view.last_error = None;
        if !outcome.skipped_files.is_empty() {
            let reasons: Vec<&str> = outcome
                .skipped_files
                .iter()
                .map(|(_, r)| r.as_str())
                .collect();
            self.view.notifications.push_builtin_info(
                "builtin:searchReplaceSkipped",
                &reasons.join("\n"),
                &[],
            );
        }
        self.view.search_view.last_replace_result = Some(outcome.clone());
        self.start_workspace_search();
        self.request_scm_refresh();
        Ok(outcome)
    }

    pub fn execute_replace_in_file(
        &mut self,
        path: &Path,
    ) -> Result<Option<ReplaceFileOutcome>, String> {
        self.sync_search_encoding_setting();
        let outcome = if let Some(dirty_out) = self.try_replace_in_dirty_open_editor(path, None)? {
            (dirty_out.replacements > 0).then_some(dirty_out)
        } else {
            let disk_out = replace_in_file(
                path,
                &self.view.search_view.query,
                &self.view.search_view.replace_text,
                self.view.search_view.preserve_case,
            )?;
            if let Some(ref modified) = disk_out {
                self.refresh_open_file_from_disk(&modified.file_path);
            }
            disk_out
        };

        if let Some(ref modified) = outcome {
            self.view.search_view.last_error = None;
            self.view.search_view.last_replace_result = Some(WorkspaceReplaceResult {
                files_modified: 1,
                total_replacements: modified.replacements,
                modified_files: vec![modified.clone()],
                ..Default::default()
            });
            self.request_scm_refresh();
        }
        self.start_workspace_search();
        Ok(outcome)
    }

    pub fn execute_replace_match(
        &mut self,
        path: &Path,
        line: usize,
        start_col: usize,
        end_col: usize,
    ) -> Result<Option<ReplaceFileOutcome>, String> {
        self.sync_search_encoding_setting();
        let outcome = if let Some(dirty_out) =
            self.try_replace_in_dirty_open_editor(path, Some((line, start_col, end_col)))?
        {
            (dirty_out.replacements > 0).then_some(dirty_out)
        } else {
            let disk_out = replace_single_match_in_file(
                path,
                &self.view.search_view.query,
                line,
                start_col,
                end_col,
                &self.view.search_view.replace_text,
                self.view.search_view.preserve_case,
            )?;
            if let Some(ref modified) = disk_out {
                self.refresh_open_file_from_disk(&modified.file_path);
            }
            disk_out
        };

        if let Some(ref modified) = outcome {
            self.view.search_view.last_error = None;
            self.view.search_view.last_replace_result = Some(WorkspaceReplaceResult {
                files_modified: 1,
                total_replacements: modified.replacements,
                modified_files: vec![modified.clone()],
                ..Default::default()
            });
            self.request_scm_refresh();
        }
        self.start_workspace_search();
        Ok(outcome)
    }

    pub fn handle_search_action(&mut self, action: &SearchAction) {
        match action {
            SearchAction::OpenMatch { path, line, col } => {
                self.open_path(path, true);
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.jump_to_position_and_unfold(Position::new(
                        line.saturating_sub(1),
                        *col,
                    ));
                }
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
            }
            SearchAction::ExecuteSearch | SearchAction::Refresh => {
                self.start_workspace_search();
            }
            SearchAction::ExecuteReplace => self.confirm_workspace_replace(),
            SearchAction::ReplaceInFile { path } => {
                if let Err(err) = self.execute_replace_in_file(path) {
                    self.view.search_view.last_error = Some(err);
                }
            }
            SearchAction::ReplaceMatch {
                path,
                line,
                start_col,
                end_col,
            } => {
                if let Err(err) = self.execute_replace_match(path, *line, *start_col, *end_col) {
                    self.view.search_view.last_error = Some(err);
                }
            }
            SearchAction::ClearSearch => {
                if let Some(prev) = self.search_job.take() {
                    prev.cancel();
                }
                self.view.search_view.clear();
            }
            SearchAction::OpenInEditor => {
                self.open_search_results_editor();
            }
            SearchAction::ToggleMatchCase
            | SearchAction::ToggleWholeWord
            | SearchAction::ToggleRegex => {
                if !self.view.search_view.query.query.trim().is_empty() {
                    self.start_workspace_search();
                }
            }
            SearchAction::TogglePreserveCase
            | SearchAction::ToggleReplace
            | SearchAction::ToggleViewMode
            | SearchAction::CollapseAll
            | SearchAction::ExpandAll => {}
        }
    }

    fn resolve_scm_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(backend) = &self.view.scm_view.git_backend {
            backend.root().join(path)
        } else {
            self.view.scm_view.repo.root.join(path)
        }
    }

    pub fn open_scm_diff(&mut self, path: &Path, staged: bool) -> Result<(), String> {
        let full_path = self.resolve_scm_path(path);
        let (original, modified) = if let Some(backend) = &self.view.scm_view.git_backend {
            if staged {
                let orig = backend.show_head(path).ok().flatten().unwrap_or_default();
                let modif = backend
                    .show_stage(path, 0)
                    .ok()
                    .flatten()
                    .or_else(|| std::fs::read_to_string(&full_path).ok())
                    .unwrap_or_default();
                (orig, modif)
            } else {
                let orig = backend
                    .show_stage(path, 0)
                    .ok()
                    .flatten()
                    .or_else(|| backend.show_head(path).ok().flatten())
                    .unwrap_or_default();
                let modif = std::fs::read_to_string(&full_path).unwrap_or_default();
                (orig, modif)
            }
        } else if let Some((orig, modif)) = self.view.scm_view.repo.get_file_diff(path) {
            (orig.to_string(), modif.to_string())
        } else {
            let modif = std::fs::read_to_string(&full_path).unwrap_or_default();
            (String::new(), modif)
        };
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "diff".to_string());
        let title = if staged {
            format!("{} (Index)", file_name)
        } else {
            format!("{} (Working Tree)", file_name)
        };
        let norm_path = path.to_string_lossy().replace('\\', "/");
        let diff_uri = if staged {
            format!("diff://staged/{norm_path}")
        } else {
            format!("diff://{norm_path}")
        };
        self.view
            .editor_area
            .open_diff(&diff_uri, &title, &original, &modified);
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_focus_context_keys();
        self.sync_live_context_keys();
        self.view.sync_scm_status_bar();
        Ok(())
    }

    pub fn handle_scm_action(&mut self, action: &ScmAction) -> Result<(), String> {
        match action {
            ScmAction::StageFile(path) => {
                self.view
                    .scm_view
                    .stage_file(path)
                    .map_err(|e| e.to_string())?;
            }
            ScmAction::UnstageFile(path) => {
                self.view
                    .scm_view
                    .unstage_file(path)
                    .map_err(|e| e.to_string())?;
            }
            ScmAction::StageAll => {
                self.view
                    .scm_view
                    .stage_all()
                    .map_err(|e| e.to_string())?;
            }
            ScmAction::UnstageAll => {
                self.view
                    .scm_view
                    .unstage_all()
                    .map_err(|e| e.to_string())?;
            }
            ScmAction::DiscardChanges(path) => {
                self.view
                    .scm_view
                    .discard_file(path)
                    .map_err(|e| e.to_string())?;
                let abs_path = self.resolve_scm_path(path);
                self.refresh_open_file_from_disk(&abs_path);
            }
            ScmAction::Commit { message } => {
                self.view.scm_view.commit_with_message(message)?;
            }
            ScmAction::OpenMergeEditor(path) => {
                self.open_merge_editor_for_path(path);
            }
            ScmAction::OpenDiff {
                path,
                title,
                original,
                modified,
            } => {
                let norm = path.to_string_lossy().replace('\\', "/");
                let path_str = if title.ends_with("(Index)") {
                    format!("diff://staged/{norm}")
                } else {
                    format!("diff://{norm}")
                };
                self.view
                    .editor_area
                    .open_diff(&path_str, title, original, modified);
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
                let resolved_path = self.resolve_scm_path(path);
                self.configure_diff_editor_for_uri(&path_str, Some(resolved_path));
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
                self.sync_live_context_keys();
            }
            ScmAction::InitializeRepository => {
                if !self.view.scm_view.is_repo_active() {
                    if let Err(err) = self.view.scm_view.initialize_repository() {
                        let msg = err.to_string();
                        self.view.notifications.push_builtin_toast(
                            "builtin:scm.error",
                            rustcode_ext_host::window::NotificationSeverity::Error,
                            &msg,
                            None,
                            &[],
                        );
                        return Err(msg);
                    }
                }
                self.view.notifications.dismiss_local("builtin:scm.error");
            }
            ScmAction::Refresh => {
                self.view
                    .scm_view
                    .refresh_from_git()
                    .map_err(|e| e.to_string())?;
            }
            ScmAction::OpenFolder => {
                self.open_folder_dialog();
            }
            ScmAction::OpenDocs(url) => {
                self.open_scm_external_docs(url);
            }
            ScmAction::PublishToGitHub => {
                self.view.notifications.push_builtin_info(
                    "builtin:scm.publishToGitHub",
                    "To publish to GitHub, initialize a Git repository and add a remote (e.g. `git remote add origin <url>`), or install a GitHub authentication extension.",
                    &[],
                );
            }
            ScmAction::OperationError { message } => {
                self.view.notifications.push_builtin_toast(
                    "builtin:scm.error",
                    rustcode_ext_host::window::NotificationSeverity::Error,
                    message,
                    None,
                    &[],
                );
                return Err(message.clone());
            }
            ScmAction::ExecuteExtCommand { command, arguments } => {
                self.execute_ext_or_builtin_command(command, arguments.clone());
            }
            ScmAction::AcceptExtInput {
                source_control_id,
                value,
            } => {
                self.handle_ext_scm_accept_input(source_control_id, value);
            }
        }
        self.view.scm_view.last_action = None;
        self.view.sync_scm_status_bar();
        self.invalidate_git_caches();
        self.sync_git_blame_and_timeline();
        Ok(())
    }

    fn open_scm_external_docs(&self, url: &str) {
        if let Some(bridge) = &self.language_bridge {
            if bridge.env_manager.open_external(url) {
                return;
            }
        }
        self.view.notifications.push_builtin_info(
            "builtin:scm.docs",
            &format!("Git documentation is available at {url}"),
            &[],
        );
    }

    pub fn handle_terminal_action(&mut self, action: &TerminalAction) -> bool {
        let ok = self.view.terminal_panel.handle_terminal_action(action);
        self.view.terminal_panel.last_action = None;
        self.drain_terminal_panel_events();
        self.sync_editor_terminal_tabs();
        self.poll_terminal_ptys();
        if matches!(action, TerminalAction::CloseTerminal { .. })
            && !self.view.terminal_panel.has_active_terminal()
        {
            self.view.layout.mutate(|l| l.panel_visible = false);
            if self.view.focused_region == FocusedRegion::Panel {
                self.view.focused_region = FocusedRegion::Editor;
            }
        }
        self.sync_focus_context_keys();
        ok
    }

    fn mirror_debug_console_from_session(&mut self) {
        let session_len = self.view.debug_sidebar.session.console_output.len();
        if session_len > self.synced_debug_console_len {
            let new_entries =
                self.view.debug_sidebar.session.console_output[self.synced_debug_console_len..]
                    .to_vec();
            for entry in new_entries {
                self.view
                    .debug_console
                    .append_output(&entry.category, &entry.text);
            }
            self.synced_debug_console_len = session_len;
        }
    }

    fn sync_active_debug_frame_in_editor(&mut self) {
        if !self.view.debug_sidebar.session.is_active {
            self.view
                .editor_area
                .for_each_editor_mut(|_, ed| ed.set_execution_line(None));
            return;
        }
        let frame_opt = self
            .view
            .debug_sidebar
            .session
            .active_frame_id
            .and_then(|fid| {
                self.view
                    .debug_sidebar
                    .session
                    .call_stack
                    .iter()
                    .find(|f| f.id == fid)
                    .cloned()
            })
            .or_else(|| self.view.debug_sidebar.session.call_stack.first().cloned());

        if let Some(frame) = frame_opt {
            if let Some(path_str) = frame.source.as_ref().and_then(|s| s.path.as_deref()) {
                let path = PathBuf::from(path_str);
                self.open_path(&path, true);
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.jump_to_position_and_unfold(Position::new(
                        (frame.line as usize).saturating_sub(1),
                        (frame.column as usize).saturating_sub(1),
                    ));
                    ed.set_execution_line(Some(frame.line as usize));
                }
            }
        }
    }

    fn spawn_dap_state_sync(&self, client: Arc<DapClient>, stopped_thread_id: Option<i64>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let snapshots = Arc::clone(&self.pending_dap_snapshots);
        handle.spawn(async move {
            let Ok(threads) = client.threads().await else {
                return;
            };
            let tid = stopped_thread_id.or_else(|| threads.first().map(|t| t.id));
            let frames = if let Some(id) = tid {
                client.stack_trace(id).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            let first_fid = frames.first().map(|f| f.id);
            let scopes = if let Some(fid) = first_fid {
                client.scopes(fid).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            let mut variables = Vec::new();
            for scope in &scopes {
                if scope.variables_reference > 0 && !scope.expensive {
                    if let Ok(vars) = client.variables(scope.variables_reference).await {
                        variables.push((scope.variables_reference, vars));
                    }
                }
            }
            snapshots.lock().push(PendingDapSnapshot {
                threads,
                frames,
                scopes,
                variables,
                stopped_thread_id: tid,
            });
        });
    }

    pub async fn sync_debug_from_dap(
        &mut self,
        stopped_thread_id: Option<i64>,
    ) -> Result<(), DapError> {
        let Some(client) = self.dap_client.clone() else {
            return Err(DapError::NotRunning);
        };
        self.view
            .debug_sidebar
            .sync_from_dap_client(&client, stopped_thread_id)
            .await?;
        self.view
            .debug_toolbar
            .on_session_started(self.view.debug_sidebar.session.is_paused);
        self.mirror_debug_console_from_session();
        self.sync_active_debug_frame_in_editor();
        Ok(())
    }

    pub async fn start_debug_session(&mut self, config_index: Option<usize>) -> Result<(), String> {
        let no_debug = std::mem::take(&mut self.pending_debug_no_debug);
        if let Some(cfg) = self.pending_dynamic_debug_config.as_mut() {
            if no_debug {
                cfg.extra
                    .insert("noDebug".to_string(), serde_json::json!(true));
            }
            return self.start_debug_session_full(None).await;
        }
        let target_idx = config_index
            .or(self.view.debug_sidebar.active_launch_config_index)
            .unwrap_or(0);
        let prev_no_debug = if no_debug {
            self.view
                .debug_sidebar
                .launch_configurations
                .get_mut(target_idx)
                .map(|cfg| {
                    let prev = cfg
                        .extra
                        .insert("noDebug".to_string(), serde_json::json!(true));
                    (target_idx, prev)
                })
        } else {
            None
        };
        let result = self.start_debug_session_full(config_index).await;
        if let Some((idx, prev)) = prev_no_debug {
            if let Some(cfg) = self.view.debug_sidebar.launch_configurations.get_mut(idx) {
                match prev {
                    Some(val) => {
                        cfg.extra.insert("noDebug".to_string(), val);
                    }
                    None => {
                        cfg.extra.remove("noDebug");
                    }
                }
            }
        }
        result
    }

    #[allow(dead_code)]
    async fn start_debug_session_legacy(
        &mut self,
        config_index: Option<usize>,
    ) -> Result<(), String> {
        if !self.is_workspace_trusted() {
            self.pending_trust_action = Some(PendingTrustAction::RunDebugSession(config_index));
            self.push_restricted_action_prompt("Debugging (launch.json)");
            return Err("Workspace is untrusted (Restricted Mode). Trust the workspace to start debugging.".to_string());
        }
        if let Some(idx) = config_index {
            self.view.debug_sidebar.select_launch_configuration(idx);
        }
        let ws_root = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let active_file = self
            .view
            .editor_area
            .active_editor()
            .and_then(|ed| ed.document.as_ref())
            .and_then(|d| d.read().path.clone());
        let mut var_ctx = LaunchVariableContext::new(&ws_root);
        if let Some(af) = active_file {
            var_ctx = var_ctx.with_active_file(af);
        }

        let resolved_cfg = if let Some(cfg) = self.view.debug_sidebar.active_launch_configuration() {
            cfg.resolve(&var_ctx)
        } else if self.dap_client.is_some() {
            rustcode_protocols::dap::LaunchConfiguration {
                name: "Attached Adapter".to_string(),
                adapter_type: "rustcode".to_string(),
                request: "launch".to_string(),
                program: None,
                args: Vec::new(),
                cwd: Some(ws_root.to_string_lossy().into_owned()),
                env: HashMap::new(),
                stop_on_entry: None,
                pre_launch_task: None,
                extra: serde_json::Map::new(),
            }
        } else {
            return Err("No launch configuration available in .vscode/launch.json".to_string());
        };

        let client = if let Some(existing) = self
            .dap_client
            .as_ref()
            .filter(|c| c.is_running())
            .cloned()
        {
            existing
        } else {
            let adapter_cmd = resolved_cfg
                .extra
                .get("adapterCommand")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| match resolved_cfg.adapter_type.as_str() {
                    "lldb" | "codelldb" => "codelldb".to_string(),
                    "cppdbg" | "gdb" => "gdb".to_string(),
                    "python" | "debugpy" => "python".to_string(),
                    "node" | "pwa-node" => "node".to_string(),
                    other => other.to_string(),
                });
            let adapter_args: Vec<String> = resolved_cfg
                .extra
                .get("adapterArgs")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_else(|| match resolved_cfg.adapter_type.as_str() {
                    "cppdbg" | "gdb" => vec!["-i".to_string(), "dap".to_string()],
                    "python" | "debugpy" => vec!["-m".to_string(), "debugpy.adapter".to_string()],
                    _ => Vec::new(),
                });
            let arg_refs: Vec<&str> = adapter_args.iter().map(|s| s.as_str()).collect();
            let cwd = resolved_cfg
                .cwd
                .as_deref()
                .map(PathBuf::from)
                .or_else(|| Some(ws_root.clone()));
            let spawned = DapClient::spawn_process(&adapter_cmd, &arg_refs, cwd).map_err(|e| {
                let msg = format!("Failed to start debug adapter '{}': {}", adapter_cmd, e);
                self.view.debug_console.append_output("stderr", &format!("{}\n", msg));
                msg
            })?;
            let arc_client = Arc::new(spawned);
            self.attach_dap_client(Arc::clone(&arc_client));
            arc_client
        };

        client
            .initialize(InitializeRequestArguments {
                client_id: Some("rustcode".to_string()),
                client_name: Some("RustCode".to_string()),
                adapter_id: resolved_cfg.adapter_type.clone(),
                lines_start_at1: Some(true),
                columns_start_at1: Some(true),
                path_format: Some("path".to_string()),
                supports_variable_type: Some(true),
            })
            .await
            .map_err(|e| format!("DAP initialize failed: {}", e))?;

        let launch_val =
            serde_json::to_value(&resolved_cfg).map_err(|e| format!("DAP config error: {}", e))?;
        match resolved_cfg.request_kind() {
            Some(LaunchRequestKind::Attach) => client
                .attach(launch_val)
                .await
                .map_err(|e| format!("DAP attach failed: {}", e))?,
            _ => client
                .launch(launch_val)
                .await
                .map_err(|e| format!("DAP launch failed: {}", e))?,
        }

        let bp_entries: Vec<(String, Vec<rustcode_protocols::dap::SourceBreakpoint>)> = self
            .view
            .debug_sidebar
            .session
            .breakpoints
            .iter()
            .map(|(p, bps)| (p.clone(), bps.clone()))
            .collect();
        for (bp_path, bps) in bp_entries {
            let resolved_bp_path = if rustcode_platform::is_file_uri(&bp_path) {
                rustcode_platform::file_uri_to_path(&bp_path)
                    .to_string_lossy()
                    .into_owned()
            } else {
                bp_path
            };
            let _ = client.set_breakpoints(&resolved_bp_path, &bps).await;
        }

        client
            .configuration_done()
            .await
            .map_err(|e| format!("DAP configurationDone failed: {}", e))?;

        self.view.debug_sidebar.on_session_started();
        self.view.debug_toolbar.on_session_started(false);
        self.view
            .debug_console
            .append_output("console", &format!("Started debug session: {}\n", resolved_cfg.name));
        self.drain_pending_dap_events();
        Ok(())
    }

    pub async fn handle_debug_toolbar_action_async(
        &mut self,
        action: &DebugToolbarAction,
    ) -> Result<(), DapError> {
        if let Some(client) = self.dap_client.clone() {
            let res = self
                .view
                .debug_sidebar
                .dispatch_toolbar_action(action, &client)
                .await;
            if matches!(action, DebugToolbarAction::Stop) {
                self.view.debug_sidebar.on_session_terminated();
                self.view.debug_toolbar.on_session_stopped();
                self.view
                    .editor_area
                    .for_each_editor_mut(|_, ed| ed.set_execution_line(None));
            } else {
                self.view
                    .debug_toolbar
                    .set_paused(self.view.debug_sidebar.session.is_paused);
                self.drain_pending_dap_events();
            }
            res
        } else {
            if matches!(action, DebugToolbarAction::Stop) {
                self.view.debug_sidebar.on_session_terminated();
                self.view.debug_toolbar.on_session_stopped();
                self.view
                    .editor_area
                    .for_each_editor_mut(|_, ed| ed.set_execution_line(None));
            }
            Ok(())
        }
    }

    pub fn handle_debug_toolbar_action(&mut self, action: &DebugToolbarAction) {
        if matches!(action, DebugToolbarAction::Stop) {
            if let Some(client) = self.dap_client.clone() {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let _ = client.disconnect(false).await;
                    });
                }
            }
            self.view.debug_sidebar.on_session_terminated();
            self.view.debug_toolbar.on_session_stopped();
            self.view
                .editor_area
                .for_each_editor_mut(|_, ed| ed.set_execution_line(None));
            return;
        }
        let Some(client) = self.dap_client.clone() else {
            return;
        };
        if matches!(action, DebugToolbarAction::Continue) {
            self.view.debug_sidebar.session.is_paused = false;
            self.view.debug_toolbar.set_paused(false);
        } else if matches!(action, DebugToolbarAction::Pause) {
            self.view.debug_sidebar.session.is_paused = true;
            self.view.debug_toolbar.set_paused(true);
        }
        let tid = self
            .view
            .debug_sidebar
            .session
            .active_thread_id
            .or_else(|| {
                self.view
                    .debug_sidebar
                    .session
                    .threads
                    .first()
                    .map(|t| t.id)
            });
        let act = action.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                match act {
                    DebugToolbarAction::Continue => {
                        if let Some(thread_id) = tid {
                            let _ = client.continue_execution(thread_id).await;
                        }
                    }
                    DebugToolbarAction::Pause => {
                        if let Some(thread_id) = tid {
                            let _ = client
                                .send_request(
                                    "pause",
                                    Some(serde_json::json!({ "threadId": thread_id })),
                                )
                                .await;
                        }
                    }
                    DebugToolbarAction::StepOver => {
                        if let Some(thread_id) = tid {
                            let _ = client.next(thread_id).await;
                        }
                    }
                    DebugToolbarAction::StepInto => {
                        if let Some(thread_id) = tid {
                            let _ = client.step_in(thread_id).await;
                        }
                    }
                    DebugToolbarAction::StepOut => {
                        if let Some(thread_id) = tid {
                            let _ = client.step_out(thread_id).await;
                        }
                    }
                    DebugToolbarAction::Restart => {
                        let _ = client.restart().await;
                    }
                    DebugToolbarAction::Stop => {}
                }
            });
        }
    }

    pub async fn handle_debug_view_action_async(
        &mut self,
        action: &DebugViewAction,
    ) -> Result<(), String> {
        match action {
            DebugViewAction::Toolbar(tb) => self
                .handle_debug_toolbar_action_async(tb)
                .await
                .map_err(|e| e.to_string()),
            DebugViewAction::StartDebugging { config_index } => {
                self.start_debug_session(*config_index).await
            }
            DebugViewAction::SelectLaunchConfig(idx) => {
                self.view.debug_sidebar.select_launch_configuration(*idx);
                Ok(())
            }
            DebugViewAction::SelectFrame { path, line, .. } => {
                if let Some(p) = path {
                    self.open_path(&PathBuf::from(p), true);
                    if let Some(ed) = self.view.editor_area.active_editor_mut() {
                        ed.jump_to_position_and_unfold(Position::new(
                            (*line as usize).saturating_sub(1),
                            0,
                        ));
                        ed.set_execution_line(Some(*line as usize));
                    }
                }
                if let Some(client) = self.dap_client.clone() {
                    self.view
                        .debug_sidebar
                        .dispatch_view_action(action, &client)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            }
            DebugViewAction::JumpToBreakpoint { path, line } => {
                self.open_path(&PathBuf::from(path), true);
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.jump_to_position_and_unfold(Position::new(
                        (*line as usize).saturating_sub(1),
                        0,
                    ));
                }
                Ok(())
            }
            DebugViewAction::ToggleBreakpoint { .. }
            | DebugViewAction::EvaluateExpression { .. } => {
                if let Some(client) = self.dap_client.clone() {
                    self.view
                        .debug_sidebar
                        .dispatch_view_action(action, &client)
                        .await
                        .map_err(|e| e.to_string())?;
                    self.mirror_debug_console_from_session();
                }
                Ok(())
            }
            DebugViewAction::ToggleVariables
            | DebugViewAction::ToggleCallStack
            | DebugViewAction::ToggleBreakpoints => Ok(()),
        }
    }

    pub fn handle_debug_view_action(&mut self, action: &DebugViewAction) {
        match action {
            DebugViewAction::Toolbar(tb) => self.handle_debug_toolbar_action(tb),
            DebugViewAction::SelectLaunchConfig(idx) => {
                self.view.debug_sidebar.select_launch_configuration(*idx);
            }
            DebugViewAction::SelectFrame {
                frame_id,
                path,
                line,
            } => {
                if let Some(p) = path {
                    self.open_path(&PathBuf::from(p), true);
                    if let Some(ed) = self.view.editor_area.active_editor_mut() {
                        ed.jump_to_position_and_unfold(Position::new(
                            (*line as usize).saturating_sub(1),
                            0,
                        ));
                        ed.set_execution_line(Some(*line as usize));
                    }
                }
                self.view.debug_sidebar.session.active_frame_id = Some(*frame_id);
                if let Some(client) = self.dap_client.clone() {
                    let fid = *frame_id;
                    let snapshots = Arc::clone(&self.pending_dap_snapshots);
                    let threads = self.view.debug_sidebar.session.threads.clone();
                    let frames = self.view.debug_sidebar.session.call_stack.clone();
                    let tid = self.view.debug_sidebar.session.active_thread_id;
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            if let Ok(scopes) = client.scopes(fid).await {
                                let mut variables = Vec::new();
                                for scope in &scopes {
                                    if scope.variables_reference > 0 && !scope.expensive {
                                        if let Ok(vars) =
                                            client.variables(scope.variables_reference).await
                                        {
                                            variables.push((scope.variables_reference, vars));
                                        }
                                    }
                                }
                                snapshots.lock().push(PendingDapSnapshot {
                                    threads,
                                    frames,
                                    scopes,
                                    variables,
                                    stopped_thread_id: tid,
                                });
                            }
                        });
                    }
                }
            }
            DebugViewAction::JumpToBreakpoint { path, line } => {
                self.open_path(&PathBuf::from(path), true);
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.jump_to_position_and_unfold(Position::new(
                        (*line as usize).saturating_sub(1),
                        0,
                    ));
                }
            }
            DebugViewAction::ToggleBreakpoint { path, .. } => {
                if let Some(client) = self.dap_client.clone() {
                    let bps = self
                        .view
                        .debug_sidebar
                        .session
                        .breakpoints
                        .get(path)
                        .cloned()
                        .unwrap_or_default();
                    let resolved = if rustcode_platform::is_file_uri(path) {
                        rustcode_platform::file_uri_to_path(path)
                            .to_string_lossy()
                            .into_owned()
                    } else {
                        path.clone()
                    };
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let _ = client.set_breakpoints(&resolved, &bps).await;
                        });
                    }
                }
            }
            DebugViewAction::EvaluateExpression { expression } => {
                if let Some(client) = self.dap_client.clone() {
                    let expr = expression.clone();
                    let frame_id = self.view.debug_sidebar.session.active_frame_id;
                    let events = Arc::clone(&self.pending_dap_events);
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            if let Ok(body) = client.evaluate(&expr, frame_id).await {
                                events.lock().push(DapMessage::Event {
                                    seq: 0,
                                    event: "output".to_string(),
                                    body: Some(serde_json::json!({
                                        "category": "console",
                                        "output": format!("{}\n", body.result),
                                    })),
                                });
                            }
                        });
                    }
                }
            }
            DebugViewAction::StartDebugging { config_index } => {
                if let Some(idx) = config_index {
                    self.view.debug_sidebar.select_launch_configuration(*idx);
                } else if !self.view.debug_sidebar.session.is_active {
                    // The Run and Debug button with nothing configured explains what is missing.
                    self.prompt_if_debugging_not_configured(false);
                }
            }
            DebugViewAction::ToggleVariables
            | DebugViewAction::ToggleCallStack
            | DebugViewAction::ToggleBreakpoints => {}
        }
    }

    fn drain_pending_dap_events(&mut self) {
        let events: Vec<DapMessage> = {
            let mut guard = self.pending_dap_events.lock();
            std::mem::take(&mut *guard)
        };
        for msg in events {
            let event_name = match &msg {
                DapMessage::Event { event, .. } => event.as_str(),
                _ => "",
            };
            self.view.debug_sidebar.apply_dap_event(&msg);
            match event_name {
                "stopped" => {
                    self.view.debug_toolbar.on_session_started(true);
                    let tid = match &msg {
                        DapMessage::Event {
                            body: Some(val), ..
                        } => serde_json::from_value::<StoppedEventBody>(val.clone())
                            .ok()
                            .and_then(|b| b.thread_id),
                        _ => None,
                    };
                    if let Some(client) = self.dap_client.clone() {
                        self.spawn_dap_state_sync(client, tid);
                    }
                }
                "continued" => {
                    self.view
                        .debug_toolbar
                        .set_paused(self.view.debug_sidebar.session.is_paused);
                    if !self.view.debug_sidebar.session.is_paused {
                        self.view
                            .editor_area
                            .for_each_editor_mut(|_, ed| ed.set_execution_line(None));
                    }
                }
                "terminated" | "exited" => {
                    self.view.debug_toolbar.on_session_stopped();
                    self.view
                        .editor_area
                        .for_each_editor_mut(|_, ed| ed.set_execution_line(None));
                }
                _ => {}
            }
        }

        let snapshots: Vec<PendingDapSnapshot> = {
            let mut guard = self.pending_dap_snapshots.lock();
            std::mem::take(&mut *guard)
        };
        for snap in snapshots {
            self.view.debug_sidebar.apply_threads(snap.threads);
            self.view.debug_sidebar.session.is_active = true;
            self.view.debug_sidebar.session.is_paused = true;
            if snap.stopped_thread_id.is_some() {
                self.view.debug_sidebar.session.active_thread_id = snap.stopped_thread_id;
            }
            self.view.debug_sidebar.apply_stack_frames(snap.frames);
            self.view.debug_sidebar.apply_scopes(snap.scopes);
            self.view.debug_sidebar.session.variables.clear();
            for (vref, vars) in snap.variables {
                self.view.debug_sidebar.apply_variables(vref, vars);
            }
            self.view.debug_toolbar.on_session_started(true);
            self.sync_active_debug_frame_in_editor();
        }
        self.mirror_debug_console_from_session();
    }

    fn active_editor_uri_and_lang(&self) -> Option<(String, String)> {
        let tab = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()?;
        let uri = tab.uri.clone();
        let lang = self
            .view
            .editor_area
            .active_editor()
            .and_then(|ed| ed.document.as_ref())
            .map(|doc| doc.read().language_id.clone())
            .unwrap_or_else(|| "plaintext".to_string());
        Some((uri, lang))
    }

    fn convert_lsp_completion_item(item: LspCompletionItem) -> CompletionItem {
        let kind = item.kind.map(|k| match k {
            LspCompletionKind::Text => EditorCompletionKind::Text,
            LspCompletionKind::Method => EditorCompletionKind::Method,
            LspCompletionKind::Function => EditorCompletionKind::Function,
            LspCompletionKind::Constructor => EditorCompletionKind::Constructor,
            LspCompletionKind::Field => EditorCompletionKind::Field,
            LspCompletionKind::Variable => EditorCompletionKind::Variable,
            LspCompletionKind::Class => EditorCompletionKind::Class,
            LspCompletionKind::Interface | LspCompletionKind::TypeParameter => {
                EditorCompletionKind::Interface
            }
            LspCompletionKind::Module => EditorCompletionKind::Module,
            LspCompletionKind::Property => EditorCompletionKind::Property,
            LspCompletionKind::Keyword | LspCompletionKind::Operator => EditorCompletionKind::Keyword,
            LspCompletionKind::Snippet => EditorCompletionKind::Snippet,
            LspCompletionKind::Struct => EditorCompletionKind::Struct,
            LspCompletionKind::Enum | LspCompletionKind::EnumMember => EditorCompletionKind::Enum,
            LspCompletionKind::Constant | LspCompletionKind::Value => EditorCompletionKind::Constant,
            LspCompletionKind::File | LspCompletionKind::Folder => EditorCompletionKind::File,
            LspCompletionKind::Reference => EditorCompletionKind::Reference,
            LspCompletionKind::Unit | LspCompletionKind::Color | LspCompletionKind::Event => {
                EditorCompletionKind::Text
            }
        });
        // A single-line `textEdit` says which text the item replaces (it may start before the
        // word being typed) and, per LSP, its `newText` wins over `insertText`.
        let (replace_start, insert_text) = match item.text_edit {
            Some(edit) if edit.range.start.line == edit.range.end.line => (
                Some(Position::new(
                    edit.range.start.line as usize,
                    edit.range.start.character as usize,
                )),
                Some(edit.new_text),
            ),
            _ => (None, item.insert_text),
        };
        CompletionItem {
            label: item.label,
            kind,
            detail: item.detail,
            documentation: item.documentation,
            insert_text,
            filter_text: item.filter_text,
            sort_text: item.sort_text,
            replace_start,
            command: item.command.map(|c| c.command),
        }
    }

    fn apply_lsp_hover_to_editor(
        &mut self,
        uri: &str,
        position: Position,
        hover: Option<Hover>,
    ) -> bool {
        let mut applied = false;
        self.view.editor_area.for_active_editor_for_uri_mut(uri, |ed| {
            if let Some(h) = &hover {
                if h.contents.value.trim().is_empty() {
                    ed.clear_lsp_hover();
                } else {
                    let range = h
                        .range
                        .map(|r| {
                            Range::new(
                                Position::new(r.start.line as usize, r.start.character as usize),
                                Position::new(r.end.line as usize, r.end.character as usize),
                            )
                        })
                        .or(Some(Range::new(position, position)));
                    ed.set_lsp_hover(
                        Some(LspHoverInfo {
                            contents: h.contents.value.clone(),
                            range,
                            position,
                        }),
                        None,
                    );
                    applied = true;
                }
            } else {
                ed.clear_lsp_hover();
            }
        });
        applied
    }

    pub fn navigate_to_definition_locations(&mut self, locations: &[LspLocation]) -> bool {
        let Some(loc) = locations.first() else {
            return false;
        };
        let target_pos = Position::new(
            loc.range.start.line as usize,
            loc.range.start.character as usize,
        );
        let target_path = rustcode_platform::file_uri_to_path(&loc.uri);
        let active_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());
        let same_file = active_uri.as_deref().is_some_and(|cur| {
            cur == loc.uri
                || rustcode_platform::paths_equivalent(
                    &rustcode_platform::file_uri_to_path(cur),
                    &target_path,
                )
        });

        if !same_file {
            if let Some(existing_uri) = self
                .view
                .editor_area
                .find_open_tab_uri_for_path(&target_path)
            {
                let title = target_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("untitled")
                    .to_string();
                self.open_file(&existing_uri, &title, "", false);
            } else if target_path.exists() {
                self.open_path(&target_path, false);
            } else {
                let title = target_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("untitled")
                    .to_string();
                self.open_file(&loc.uri, &title, "", false);
            }
        }

        if let Some(editor) = self.view.editor_area.active_editor_mut() {
            editor.jump_to_position_and_unfold(target_pos);
        }
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_focus_context_keys();
        true
    }

    pub async fn request_hover_at(&mut self, pos: Position) -> bool {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return false;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return false;
        };
        let hover = bridge
            .request_hover(
                &uri,
                &lang_id,
                LspPosition::new(pos.line as u32, pos.column as u32),
            )
            .await;
        self.apply_lsp_hover_to_editor(&uri, pos, hover)
    }

    pub async fn go_to_definition_at(&mut self, pos: Position) -> bool {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return false;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return false;
        };
        let locs = bridge
            .request_definition(
                &uri,
                &lang_id,
                LspPosition::new(pos.line as u32, pos.column as u32),
            )
            .await;
        self.navigate_to_definition_locations(&locs)
    }

    pub async fn request_completions_at(
        &mut self,
        pos: Position,
        trigger_char: Option<char>,
    ) -> usize {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return 0;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return 0;
        };
        let items = bridge
            .request_completions(
                &uri,
                &lang_id,
                LspPosition::new(pos.line as u32, pos.column as u32),
                trigger_char,
            )
            .await;
        let count = items.len();
        if count > 0 {
            let converted: Vec<CompletionItem> = items
                .into_iter()
                .map(Self::convert_lsp_completion_item)
                .collect();
            self.view.editor_area.for_active_editor_for_uri_mut(&uri, |ed| {
                ed.merge_lsp_completions(converted, pos, trigger_char);
            });
        }
        count
    }

    fn trigger_hover_at(&mut self, uri: String, lang_id: String, pos: Position) {
        let has_lsp = self.language_bridge.as_ref().is_some_and(|b| {
            b.lsp_manager.get_client(&lang_id).is_some()
                || !b
                    .provider_registry
                    .get_providers_for_language(ProviderType::Hover, &lang_id)
                    .is_empty()
        });
        if !has_lsp {
            self.trigger_builtin_hover_fallback(&uri, &lang_id, pos);
            return;
        }
        let Some(bridge) = self.language_bridge.clone() else {
            self.trigger_builtin_hover_fallback(&uri, &lang_id, pos);
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.trigger_builtin_hover_fallback(&uri, &lang_id, pos);
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        handle.spawn(async move {
            let hover = bridge
                .request_hover(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            queue.lock().push(PendingLspResult::Hover {
                uri,
                position: pos,
                hover,
            });
        });
    }

    /// VS Code's message for a navigation that found nothing: "No definition found for 'add'".
    fn no_result_message(&self, kind: &str, pos: Position) -> String {
        let word = self
            .view
            .editor_area
            .active_editor()
            .map(|ed| ed.word_at_position(pos))
            .unwrap_or_default();
        if word.is_empty() {
            format!("No {kind} found")
        } else {
            format!("No {kind} found for '{word}'")
        }
    }

    fn queue_no_result(&self, uri: String, position: Position, message: String) {
        self.pending_lsp_results.lock().push(PendingLspResult::NoResult {
            uri,
            position,
            message,
        });
        if let Some(cb) = &self.wake_callback {
            cb();
        }
    }

    fn show_no_result_message(&mut self, uri: &str, position: Position, message: String) {
        let active_uri = self.active_editor_uri_and_lang().map(|(u, _)| u);
        if active_uri.as_deref() != Some(uri) {
            return;
        }
        if let Some(editor) = self.view.editor_area.active_editor_mut() {
            if editor.primary_position() == position {
                editor.show_inline_message(message);
            }
        }
    }

    fn trigger_go_to_definition_at(&self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let no_result = self.no_result_message("definition", pos);
        let (Some(bridge), Ok(handle)) = (
            self.language_bridge.clone(),
            tokio::runtime::Handle::try_current(),
        ) else {
            self.queue_no_result(uri, pos, no_result);
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        let wake = self.wake_callback.clone();
        handle.spawn(async move {
            let locations = bridge
                .request_definition(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            if locations.is_empty() {
                queue.lock().push(PendingLspResult::NoResult {
                    uri,
                    position: pos,
                    message: no_result,
                });
                if let Some(cb) = &wake {
                    cb();
                }
            } else {
                queue
                    .lock()
                    .push(PendingLspResult::Definition { locations });
                if let Some(cb) = wake {
                    cb();
                }
            }
        });
    }

    pub fn trigger_peek_definition_at(&self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let no_result = self.no_result_message("definition", pos);
        let (Some(bridge), Ok(handle)) = (
            self.language_bridge.clone(),
            tokio::runtime::Handle::try_current(),
        ) else {
            self.queue_no_result(uri, pos, no_result);
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        let wake = self.wake_callback.clone();
        handle.spawn(async move {
            let locations = bridge
                .request_definition(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            if locations.is_empty() {
                queue.lock().push(PendingLspResult::NoResult {
                    uri,
                    position: pos,
                    message: no_result,
                });
                if let Some(cb) = &wake {
                    cb();
                }
            } else {
                queue.lock().push(PendingLspResult::PeekDefinition {
                    uri,
                    anchor_line: pos.line,
                    locations,
                });
                if let Some(cb) = wake {
                    cb();
                }
            }
        });
    }

    /// Trigger code actions / quick fixes (`Ctrl+.` / `Cmd+.` / Context Menu) asynchronously
    /// via LSP & extension providers, falling back to already-loaded `pending_code_actions`
    /// when offline or outside a Tokio runtime.
    pub fn trigger_quick_fixes(&mut self) {
        let Some(tab) = self.view.editor_area.model.current_group_ref().active_tab() else {
            let _ = self.show_quick_fixes_palette();
            return;
        };
        let uri = tab.uri.clone();
        let (lang_id, range) = if let Some(ed) = self.view.editor_area.active_editor() {
            let lang = ed
                .document
                .as_ref()
                .map(|doc| doc.read().language_id.clone())
                .unwrap_or_else(|| "*".to_string());
            let sel = ed.cursor_state.primary();
            let start = sel.anchor.min(sel.active);
            let end = sel.anchor.max(sel.active);
            let range = LspRange::new(
                LspPosition::new(start.line as u32, start.column as u32),
                LspPosition::new(end.line as u32, end.column as u32),
            );
            (lang, range)
        } else {
            (
                "*".to_string(),
                LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0)),
            )
        };

        if let Some(bridge) = self.language_bridge.clone() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let queue = Arc::clone(&self.pending_lsp_results);
                let wake = self.wake_callback.clone();
                handle.spawn(async move {
                    let diags = bridge.get_diagnostics(&uri);
                    let context = CodeActionContext::new(diags);
                    let actions = bridge
                        .request_code_actions(&uri, &lang_id, range, context)
                        .await;
                    queue
                        .lock()
                        .push(PendingLspResult::CodeActions { uri, actions });
                    if let Some(cb) = wake {
                        cb();
                    }
                });
                return;
            }
        }

        let _ = self.show_quick_fixes_palette();
    }

    pub fn trigger_signature_help_at(&self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        handle.spawn(async move {
            let help = bridge
                .request_signature_help(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            queue.lock().push(PendingLspResult::SignatureHelp {
                uri,
                position: pos,
                help,
            });
        });
    }

    pub fn trigger_references_at(&self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let no_result = self.no_result_message("references", pos);
        let (Some(bridge), Ok(handle)) = (
            self.language_bridge.clone(),
            tokio::runtime::Handle::try_current(),
        ) else {
            self.queue_no_result(uri, pos, no_result);
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        let wake = self.wake_callback.clone();
        handle.spawn(async move {
            let locations = bridge
                .request_references(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                    true,
                )
                .await;
            if locations.is_empty() {
                queue.lock().push(PendingLspResult::NoResult {
                    uri,
                    position: pos,
                    message: no_result,
                });
                if let Some(cb) = &wake {
                    cb();
                }
            } else {
                queue.lock().push(PendingLspResult::PeekLocations {
                    uri,
                    anchor_line: pos.line,
                    kind: PeekKind::References,
                    title: format!("References ({})", locations.len()),
                    locations,
                });
            }
        });
    }

    pub fn trigger_implementation_at(&self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let no_result = self.no_result_message("implementation", pos);
        let (Some(bridge), Ok(handle)) = (
            self.language_bridge.clone(),
            tokio::runtime::Handle::try_current(),
        ) else {
            self.queue_no_result(uri, pos, no_result);
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        let wake = self.wake_callback.clone();
        handle.spawn(async move {
            let locations = bridge
                .request_implementation(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            if locations.is_empty() {
                queue.lock().push(PendingLspResult::NoResult {
                    uri,
                    position: pos,
                    message: no_result,
                });
                if let Some(cb) = &wake {
                    cb();
                }
            } else {
                queue.lock().push(PendingLspResult::PeekLocations {
                    uri,
                    anchor_line: pos.line,
                    kind: PeekKind::Implementations,
                    title: format!("Implementations ({})", locations.len()),
                    locations,
                });
            }
        });
    }

    pub fn trigger_type_definition_at(&self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let no_result = self.no_result_message("type definition", pos);
        let (Some(bridge), Ok(handle)) = (
            self.language_bridge.clone(),
            tokio::runtime::Handle::try_current(),
        ) else {
            self.queue_no_result(uri, pos, no_result);
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        let wake = self.wake_callback.clone();
        handle.spawn(async move {
            let locations = bridge
                .request_type_definition(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            if locations.is_empty() {
                queue.lock().push(PendingLspResult::NoResult {
                    uri,
                    position: pos,
                    message: no_result,
                });
                if let Some(cb) = &wake {
                    cb();
                }
            } else {
                queue.lock().push(PendingLspResult::PeekLocations {
                    uri,
                    anchor_line: pos.line,
                    kind: PeekKind::TypeDefinitions,
                    title: format!("Type Definitions ({})", locations.len()),
                    locations,
                });
            }
        });
    }

    pub fn trigger_prepare_rename_at(&mut self, pos: Position) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            self.notify_not_renameable();
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.notify_not_renameable();
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        handle.spawn(async move {
            let prepared = bridge
                .prepare_rename(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            queue.lock().push(PendingLspResult::PrepareRename {
                uri,
                position: pos,
                prepared,
            });
        });
    }

    /// VS Code's message when Rename Symbol finds nothing it can rename.
    fn notify_not_renameable(&self) {
        self.view.notifications.push_builtin_info(
            "editor.rename.notRenameable",
            "The element can't be renamed.",
            &[],
        );
    }

    /// Open the rename box once the providers have answered, or say why not.
    fn apply_rename_preparation(
        &mut self,
        uri: &str,
        position: Position,
        prepared: rustcode_ext_host::provider::RenamePreparation,
    ) {
        use rustcode_ext_host::provider::RenamePreparation;
        let Some(editor) = self.view.editor_area.any_editor_for_uri(uri) else {
            return;
        };
        let seed = match prepared {
            RenamePreparation::Ready(res) => res.placeholder.unwrap_or_else(|| {
                let start = &res.range.start;
                let end = &res.range.end;
                if start.line == end.line {
                    editor
                        .text()
                        .lines()
                        .nth(start.line as usize)
                        .map(|line| {
                            line.chars()
                                .skip(start.character as usize)
                                .take(end.character.saturating_sub(start.character) as usize)
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            }),
            RenamePreparation::WordAtPosition => editor.word_at_position(position),
            RenamePreparation::NotRenameable => String::new(),
        };
        if seed.is_empty() {
            self.notify_not_renameable();
            return;
        }
        self.view.editor_area.for_active_editor_for_uri_mut(uri, |ed| {
            ed.start_rename(position, seed);
        });
    }

    pub fn trigger_rename_at(&self, pos: Position, new_name: String, preview: bool) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        handle.spawn(async move {
            let edit = bridge
                .request_rename(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                    &new_name,
                )
                .await;
            queue.lock().push(PendingLspResult::RenameEdit {
                new_name,
                preview,
                edit,
            });
        });
    }

    pub fn trigger_call_hierarchy_at(&self, pos: Position, mode: HierarchyMode) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        handle.spawn(async move {
            let items = bridge
                .request_call_hierarchy_prepare(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            if let Some(root) = items.into_iter().next() {
                if matches!(mode, HierarchyMode::CallOutgoing) {
                    let outgoing = bridge.request_call_hierarchy_outgoing(&lang_id, &root).await;
                    queue.lock().push(PendingLspResult::CallHierarchy {
                        mode: HierarchyMode::CallOutgoing,
                        root: Some(root),
                        incoming: Vec::new(),
                        outgoing,
                    });
                } else {
                    let incoming = bridge.request_call_hierarchy_incoming(&lang_id, &root).await;
                    queue.lock().push(PendingLspResult::CallHierarchy {
                        mode: HierarchyMode::CallIncoming,
                        root: Some(root),
                        incoming,
                        outgoing: Vec::new(),
                    });
                }
            }
        });
    }

    pub fn trigger_type_hierarchy_at(&self, pos: Position, mode: HierarchyMode) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        handle.spawn(async move {
            let items = bridge
                .request_type_hierarchy_prepare(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                )
                .await;
            if let Some(root) = items.into_iter().next() {
                let relatives = if matches!(mode, HierarchyMode::TypeSubtypes) {
                    bridge.request_type_hierarchy_subtypes(&lang_id, &root).await
                } else {
                    bridge
                        .request_type_hierarchy_supertypes(&lang_id, &root)
                        .await
                };
                queue.lock().push(PendingLspResult::TypeHierarchy {
                    mode,
                    root: Some(root),
                    relatives,
                });
            }
        });
    }

    pub fn trigger_document_annotations(&self, uri: &str, lang_id: &str, line_count: u32) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let has_lsp = bridge.lsp_manager.get_client(lang_id).is_some();
        let has_sem = has_lsp
            || !bridge
                .provider_registry
                .get_providers_for_language(ProviderType::SemanticTokens, lang_id)
                .is_empty();
        let has_inlay = has_lsp
            || !bridge
                .provider_registry
                .get_providers_for_language(ProviderType::InlayHints, lang_id)
                .is_empty();
        let has_lens = has_lsp
            || !bridge
                .provider_registry
                .get_providers_for_language(ProviderType::CodeLens, lang_id)
                .is_empty();
        let has_links = has_lsp
            || !bridge
                .provider_registry
                .get_providers_for_language(ProviderType::DocumentLink, lang_id)
                .is_empty();
        if !has_sem && !has_inlay && !has_lens && !has_links {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        let uri_owned = uri.to_string();
        let lang_owned = lang_id.to_string();
        let end_line = line_count.max(1);
        handle.spawn(async move {
            if has_sem {
                let tokens = bridge.request_semantic_tokens(&uri_owned, &lang_owned).await;
                if !tokens.is_empty() {
                    queue.lock().push(PendingLspResult::SemanticTokens {
                        uri: uri_owned.clone(),
                        tokens,
                    });
                }
            }
            if has_inlay {
                let range = LspRange::new(LspPosition::new(0, 0), LspPosition::new(end_line, 0));
                let hints = bridge.request_inlay_hints(&uri_owned, &lang_owned, range).await;
                if !hints.is_empty() {
                    queue.lock().push(PendingLspResult::InlayHints {
                        uri: uri_owned.clone(),
                        hints,
                    });
                }
            }
            if has_lens {
                let lenses = bridge.request_code_lenses(&uri_owned, &lang_owned).await;
                if !lenses.is_empty() {
                    queue.lock().push(PendingLspResult::CodeLenses {
                        uri: uri_owned.clone(),
                        lenses,
                    });
                }
            }
            if has_links {
                let links = bridge.request_document_links(&uri_owned, &lang_owned).await;
                if !links.is_empty() {
                    queue.lock().push(PendingLspResult::DocumentLinks {
                        uri: uri_owned,
                        links,
                    });
                }
            }
        });
    }

    fn trigger_completions_at(&mut self, pos: Position, trigger_char: Option<char>) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let has_lsp = self.language_bridge.as_ref().is_some_and(|b| {
            b.lsp_manager.get_client(&lang_id).is_some()
                || !b
                    .provider_registry
                    .get_providers_for_language(ProviderType::Completion, &lang_id)
                    .is_empty()
        });
        if !has_lsp {
            self.trigger_builtin_completions_fallback(&uri, &lang_id, pos, trigger_char);
            return;
        }
        let Some(bridge) = self.language_bridge.clone() else {
            self.trigger_builtin_completions_fallback(&uri, &lang_id, pos, trigger_char);
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.trigger_builtin_completions_fallback(&uri, &lang_id, pos, trigger_char);
            return;
        };
        let queue = Arc::clone(&self.pending_lsp_results);
        handle.spawn(async move {
            let items = bridge
                .request_completions(
                    &uri,
                    &lang_id,
                    LspPosition::new(pos.line as u32, pos.column as u32),
                    trigger_char,
                )
                .await;
            if !items.is_empty() {
                queue.lock().push(PendingLspResult::Completions {
                    uri,
                    position: pos,
                    trigger_char,
                    items,
                });
            }
        });
    }

    fn formatting_options_for_uri(&self, uri: &str) -> FormattingOptions {
        let path_opt = if rustcode_platform::is_file_uri(uri) || !uri.contains("://") {
            Some(rustcode_platform::file_uri_to_path(uri))
        } else {
            None
        };
        let tab_size = self
            .config
            .get_for_resource::<u32>("editor.tabSize", path_opt.as_deref())
            .unwrap_or(4);
        let insert_spaces = self
            .config
            .get_for_resource::<bool>("editor.insertSpaces", path_opt.as_deref())
            .unwrap_or(true);
        FormattingOptions::new(tab_size, insert_spaces)
    }

    fn trigger_format_active_document(&self, save_after: bool) {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return;
        };
        let Some(bridge) = self.language_bridge.clone() else {
            if !save_after {
                self.notify_no_formatter(&lang_id);
            }
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let options = self.formatting_options_for_uri(&uri);
        let queue = Arc::clone(&self.pending_lsp_results);
        handle.spawn(async move {
            let edits = bridge.request_formatting(&uri, &lang_id, options).await;
            if !edits.is_empty() || save_after {
                queue.lock().push(PendingLspResult::Formatting {
                    uri,
                    edits,
                    save_after,
                });
            } else if !bridge.has_document_formatter(&uri, &lang_id) {
                queue.lock().push(PendingLspResult::NoFormatter {
                    language_id: lang_id,
                });
            }
        });
    }

    /// VS Code's message when Format Document has no formatter for the language.
    fn notify_no_formatter(&self, language_id: &str) {
        self.view.notifications.push_builtin_info(
            "editor.noFormatter",
            &format!("There is no formatter for '{language_id}' files installed."),
            &[],
        );
    }

    fn apply_lsp_text_edits_to_uri(&mut self, uri: &str, edits: Vec<LspTextEdit>) -> bool {
        if edits.is_empty() {
            return false;
        }
        let range_edits: Vec<RangeEdit> = edits
            .into_iter()
            .map(|e| RangeEdit {
                range: Range::new(
                    Position::new(e.range.start.line as usize, e.range.start.character as usize),
                    Position::new(e.range.end.line as usize, e.range.end.character as usize),
                ),
                new_text: e.new_text,
            })
            .collect();
        let applied = self.view.editor_area.apply_text_edits(uri, &range_edits);
        if applied {
            self.sync_document_lifecycle();
            self.sync_configuration();
        }
        applied
    }

    fn build_peek_items(&self, locations: &[LspLocation]) -> Vec<PeekLocationItem> {
        locations
            .iter()
            .map(|loc| {
                let path = rustcode_platform::file_uri_to_path(&loc.uri);
                let resolved_uri = self
                    .view
                    .editor_area
                    .find_open_tab_uri_for_path(&path)
                    .unwrap_or_else(|| loc.uri.clone());
                let text = if let Some(ed) = self.view.editor_area.any_editor_for_uri(&resolved_uri) {
                    Some(ed.text())
                } else {
                    std::fs::read_to_string(&path).ok()
                };
                let match_line = loc.range.start.line as usize;
                let preview_lines: Vec<(usize, String)> = if let Some(src) = text {
                    let lines: Vec<&str> = src.lines().collect();
                    let start = match_line.saturating_sub(1);
                    let end = (match_line + 2).min(lines.len());
                    (start..end)
                        .map(|idx| (idx, lines[idx].to_string()))
                        .collect()
                } else {
                    Vec::new()
                };
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&loc.uri);
                let display_path = format!(
                    "{}:{}:{}",
                    file_name,
                    loc.range.start.line + 1,
                    loc.range.start.character + 1
                );
                PeekLocationItem {
                    uri: loc.uri.clone(),
                    display_path,
                    range: Range::new(
                        Position::new(loc.range.start.line as usize, loc.range.start.character as usize),
                        Position::new(loc.range.end.line as usize, loc.range.end.character as usize),
                    ),
                    preview_lines,
                    preview_match_line: match_line,
                }
            })
            .collect()
    }

    fn convert_signature_help(help: SignatureHelp) -> (Vec<SignatureEntry>, usize, usize) {
        let active_sig = help.active_signature.unwrap_or(0) as usize;
        let active_param = help.active_parameter.unwrap_or(0) as usize;
        let signatures = help
            .signatures
            .into_iter()
            .map(|sig| {
                let parameters = sig
                    .parameters
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| {
                        let (label, label_offsets) = match p.label {
                            ParameterLabel::Simple(s) => (s, None),
                            ParameterLabel::Offsets([s, e]) => {
                                let label_str = sig
                                    .label
                                    .chars()
                                    .skip(s as usize)
                                    .take((e.saturating_sub(s)) as usize)
                                    .collect();
                                (label_str, Some((s as usize, e as usize)))
                            }
                        };
                        SignatureParamInfo {
                            label,
                            label_offsets,
                            documentation: p.documentation.map(|d| d.value),
                        }
                    })
                    .collect();
                SignatureEntry {
                    label: sig.label,
                    documentation: sig.documentation.map(|d| d.value),
                    parameters,
                    active_parameter: sig.active_parameter.map(|v| v as usize),
                }
            })
            .collect();
        (signatures, active_sig, active_param)
    }

    fn drain_pending_lsp_results(&mut self) {
        let results: Vec<PendingLspResult> = {
            let mut guard = self.pending_lsp_results.lock();
            std::mem::take(&mut *guard)
        };
        for item in results {
            match item {
                PendingLspResult::Hover {
                    uri,
                    position,
                    hover,
                } => {
                    self.apply_lsp_hover_to_editor(&uri, position, hover);
                }
                PendingLspResult::NoResult {
                    uri,
                    position,
                    message,
                } => {
                    self.show_no_result_message(&uri, position, message);
                }
                PendingLspResult::Definition { locations } => {
                    self.navigate_to_definition_locations(&locations);
                }
                PendingLspResult::DefinitionAside { locations } => {
                    self.navigate_to_definition_aside(&locations);
                }
                PendingLspResult::Completions {
                    uri,
                    position,
                    trigger_char,
                    items,
                } => {
                    let converted: Vec<CompletionItem> = items
                        .into_iter()
                        .map(Self::convert_lsp_completion_item)
                        .collect();
                    self.view.editor_area.for_active_editor_for_uri_mut(&uri, |ed| {
                        ed.merge_lsp_completions(converted, position, trigger_char);
                    });
                }
                PendingLspResult::Formatting {
                    uri,
                    edits,
                    save_after,
                } => {
                    self.apply_lsp_text_edits_to_uri(&uri, edits);
                    if save_after {
                        let _ = self.save_active_file_without_format();
                    }
                }
                PendingLspResult::NoFormatter { language_id } => {
                    self.notify_no_formatter(&language_id);
                }
                PendingLspResult::SignatureHelp {
                    uri,
                    position,
                    help,
                } => {
                    let converted = help.map(Self::convert_signature_help);
                    self.view.editor_area.for_active_editor_for_uri_mut(&uri, |ed| {
                        ed.set_signature_help(converted, position);
                    });
                }
                PendingLspResult::PeekLocations {
                    uri,
                    anchor_line,
                    kind,
                    title,
                    locations,
                } => {
                    if kind != PeekKind::References && locations.len() == 1 {
                        self.navigate_to_definition_locations(&locations);
                    } else {
                        let items = self.build_peek_items(&locations);
                        self.view.editor_area.for_active_editor_for_uri_mut(&uri, |ed| {
                            ed.open_peek_view(kind, title, anchor_line, items);
                        });
                    }
                }
                PendingLspResult::PeekDefinition {
                    uri,
                    anchor_line,
                    locations,
                } => {
                    let items = self.build_peek_items(&locations);
                    let title = format!("Definitions ({})", locations.len());
                    self.view.editor_area.for_active_editor_for_uri_mut(&uri, |ed| {
                        ed.open_peek_view(PeekKind::References, title, anchor_line, items);
                    });
                }
                PendingLspResult::CodeActions { uri, actions } => {
                    let active_matches = self
                        .view
                        .editor_area
                        .model
                        .current_group_ref()
                        .active_tab()
                        .map(|t| t.uri == uri)
                        .unwrap_or(false);
                    if !active_matches {
                        continue;
                    }
                    if !actions.is_empty() {
                        self.pending_code_actions = actions;
                        let _ = self.show_quick_fixes_palette();
                    } else if !self.pending_code_actions.is_empty() {
                        let _ = self.show_quick_fixes_palette();
                    } else {
                        self.view.notifications.push_builtin_info(
                            "builtin:quickFix",
                            "No code actions available.",
                            &[],
                        );
                    }
                }
                PendingLspResult::FilteredCodeActions {
                    uri,
                    kind_prefix,
                    auto_apply_first,
                    empty_message,
                    actions,
                } => {
                    let active_matches = self
                        .view
                        .editor_area
                        .model
                        .current_group_ref()
                        .active_tab()
                        .map(|t| t.uri == uri)
                        .unwrap_or(false);
                    if !active_matches {
                        continue;
                    }
                    self.present_filtered_code_actions(
                        actions,
                        &kind_prefix,
                        auto_apply_first,
                        empty_message,
                    );
                }
                PendingLspResult::PrepareRename {
                    uri,
                    position,
                    prepared,
                } => {
                    self.apply_rename_preparation(&uri, position, prepared);
                }
                PendingLspResult::RenameEdit {
                    new_name,
                    preview,
                    edit,
                } => {
                    if let Some(ws_edit) = edit {
                        if preview {
                            self.preview_workspace_edit(format!("Rename -> {}", new_name), ws_edit);
                        } else {
                            self.apply_workspace_edit_with_undo(
                                format!("Rename -> {}", new_name),
                                &ws_edit,
                            );
                        }
                    }
                }
                PendingLspResult::SemanticTokens { uri, tokens } => {
                    let spans: Vec<SemanticTokenSpan> = tokens
                        .into_iter()
                        .map(|t| SemanticTokenSpan {
                            line: t.line as usize,
                            start_utf16: t.start_char as usize,
                            length_utf16: t.length as usize,
                            token_type: t.token_type,
                            modifiers: t.modifiers,
                        })
                        .collect();
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        ed.set_semantic_tokens(spans.clone());
                    });
                }
                PendingLspResult::InlayHints { uri, hints } => {
                    let editor_hints: Vec<EditorInlayHint> = hints
                        .into_iter()
                        .map(|h| EditorInlayHint {
                            position: Position::new(
                                h.position.line as usize,
                                h.position.character as usize,
                            ),
                            label: h.label.display_text(),
                            is_type: matches!(h.kind, Some(InlayHintKind::Type) | None),
                            padding_left: h.padding_left.unwrap_or(false),
                            padding_right: h.padding_right.unwrap_or(false),
                            tooltip: h.tooltip.map(|m| m.value),
                            color_swatch: None,
                        })
                        .collect();
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        ed.set_inlay_hints(editor_hints.clone());
                    });
                }
                PendingLspResult::CodeLenses { uri, lenses } => {
                    let editor_lenses: Vec<EditorCodeLens> = lenses
                        .into_iter()
                        .map(|l| EditorCodeLens {
                            line: l.range.start.line as usize,
                            title: l
                                .command
                                .as_ref()
                                .map(|c| c.title.clone())
                                .unwrap_or_default(),
                            command: l.command.as_ref().map(|c| c.command.clone()),
                            arguments: l.command.and_then(|c| c.arguments).unwrap_or_default(),
                        })
                        .collect();
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        ed.set_code_lenses(editor_lenses.clone());
                    });
                }
                PendingLspResult::DocumentLinks { uri, links } => {
                    let editor_links: Vec<EditorDocumentLink> = links
                        .into_iter()
                        .filter_map(|l| {
                            let target = l.target?;
                            Some(EditorDocumentLink {
                                range: Range::new(
                                    Position::new(
                                        l.range.start.line as usize,
                                        l.range.start.character as usize,
                                    ),
                                    Position::new(
                                        l.range.end.line as usize,
                                        l.range.end.character as usize,
                                    ),
                                ),
                                target,
                                tooltip: l.tooltip,
                            })
                        })
                        .collect();
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        ed.set_document_links(editor_links.clone());
                    });
                }
                PendingLspResult::CallHierarchy {
                    mode,
                    root,
                    incoming,
                    outgoing,
                } => {
                    if let Some(root_item) = root {
                        if matches!(mode, HierarchyMode::CallOutgoing) {
                            self.view
                                .hierarchy_view
                                .set_call_outgoing(root_item, outgoing);
                        } else {
                            self.view
                                .hierarchy_view
                                .set_call_incoming(root_item, incoming);
                        }
                        self.view.layout.mutate(|l| {
                            l.sidebar_visible = true;
                            l.active_sidebar_view = "workbench.view.hierarchy".to_string();
                        });
                    }
                }
                PendingLspResult::TypeHierarchy {
                    mode,
                    root,
                    relatives,
                } => {
                    if let Some(root_item) = root {
                        self.view
                            .hierarchy_view
                            .set_type_hierarchy(mode, root_item, relatives);
                        self.view.layout.mutate(|l| {
                            l.sidebar_visible = true;
                            l.active_sidebar_view = "workbench.view.hierarchy".to_string();
                        });
                    }
                }
            }
        }
    }

    fn save_active_file_without_format(&mut self) -> bool {
        let active_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());
        if let Some(ref uri) = active_uri {
            // Editable DiffEditorView save -> write modified side to backing file & sync open editor.
            if self.view.editor_area.diff_editors.contains_key(uri) {
                return self.save_active_diff_editor();
            }
            // Live SearchEditorView save -> serialize `.code-search` document to backing path.
            if let Some(se) = self.view.search_editors.get_mut(uri) {
                if rustcode_platform::is_file_uri(uri) {
                    let target = rustcode_platform::file_uri_to_path(uri);
                    let serialized = se.doc.serialize();
                    if self.file_system.write_atomic_sync(&target, &serialized).is_ok() {
                        self.record_local_history_snapshot(
                            &target,
                            &serialized,
                            Some("Search Editor Saved"),
                        );
                        return true;
                    }
                }
                return false;
            }
            // Editable 3-Way MergeEditorView save -> reconcile result editor & write to file_path.
            if let Some(mv) = self.view.editor_area.merge_editors.get_mut(uri) {
                let _ = mv.reconcile_result_editor_edits();
                let target = mv.model.file_path.clone();
                let text = mv.result_editor.text();
                if self.file_system.write_atomic_sync(&target, &text).is_ok() {
                    self.record_local_history_snapshot(&target, &text, Some("Merge Saved"));
                    let _ = self.refresh_open_file_from_disk(&target);
                    self.sync_active_editor_git_gutter();
                    return true;
                }
                return false;
            }
            self.apply_will_save_edits_sync(uri, 1);
            if let Some(bridge) = self.language_bridge.clone() {
                if bridge.vfs_manager.has_file_system_scheme(uri) {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
                            let content = self
                                .view
                                .editor_area
                                .any_editor_for_uri(uri)
                                .map(|e| e.text())
                                .unwrap_or_default();
                            let uri_owned = uri.clone();
                            let write_res = tokio::task::block_in_place(|| {
                                handle.block_on(bridge.vfs_manager.request_write_file(
                                    &bridge.rpc_bridge,
                                    &uri_owned,
                                    content.as_bytes(),
                                    true,
                                    true,
                                ))
                            });
                            if write_res.is_ok() {
                                self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
                                    if let Some(doc) = &ed.document {
                                        let mut d = doc.write();
                                        d.is_dirty = false;
                                        d.saved_version_id = d.version_id;
                                    }
                                });
                                self.view.editor_area.sync_dirty_states();
                                bridge.did_save_document_sync(uri);
                                self.sync_document_lifecycle();
                                return true;
                            }
                            return false;
                        }
                    }
                }
            }
        }
        let save_result = self.view.editor_area.save_active_file(&self.file_system);
        if let Err(err) = &save_result {
            self.prompt_unencodable_save(err, active_uri.as_deref());
        }
        let saved = save_result.is_ok();
        if saved {
            if let Some(uri) = active_uri {
                self.backup_service.remove_backup(&uri);
                if let Some(nb) = self.view.editor_area.notebooks.get_mut(&uri) {
                    nb.mark_saved_baseline();
                    self.drain_notebook_lsp_sync_events();
                }
                self.notify_testing_file_saved(&uri);
                self.validate_json_document_if_applicable(&uri);
                let saved_info = self
                    .view
                    .editor_area
                    .any_editor_for_uri(&uri)
                    .map(|ed| {
                        let lang = ed
                            .document
                            .as_ref()
                            .map(|d| d.read().language_id.clone());
                        let path = ed
                            .document
                            .as_ref()
                            .and_then(|d| d.read().path.clone())
                            .or_else(|| {
                                rustcode_platform::is_file_uri(&uri)
                                    .then(|| rustcode_platform::file_uri_to_path(&uri))
                            });
                        (lang, path, ed.text())
                    });
                let (lang_opt, saved_path_opt, saved_text) = match saved_info {
                    Some((l, p, t)) => (l, p, t),
                    None => (None, None, String::new()),
                };
                if let Some(saved_path) = saved_path_opt {
                    self.record_local_history_snapshot(&saved_path, &saved_text, Some("File Saved"));
                }
                if let Some(bridge) = &self.language_bridge {
                    bridge.did_save_document_sync(&uri);
                    if let Some(lang) = lang_opt {
                        if let Some(client) = bridge.lsp_manager.get_client(&lang) {
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                let uri_owned = uri.clone();
                                let text_owned = saved_text;
                                handle.spawn(async move {
                                    let _ = client.did_save(&uri_owned, Some(&text_owned)).await;
                                });
                            }
                        }
                    }
                }
                self.refresh_builtin_language_intel_for_uri(&uri);
                self.sync_active_editor_outline();
                self.sync_active_editor_git_gutter();
                self.sync_live_status_bar_items();
            }
            self.sync_document_lifecycle();
        }
        saved
    }

    pub fn with_language_bridge(mut self, bridge: Arc<LanguageFeatureBridge>) -> Self {
        self.set_language_bridge(bridge);
        self
    }

    pub fn set_language_bridge(&mut self, bridge: Arc<LanguageFeatureBridge>) {
        let env_mgr = Arc::new(bridge.env_var_manager().clone());
        self.view
            .terminal_panel
            .set_env_var_manager(Some(Arc::clone(&env_mgr)));
        self.task_runner.set_env_var_manager(Some(env_mgr));
        if let Some(root) = self.view.workspace.folders().first() {
            let ws_uri = rustcode_platform::path_to_file_uri(&root.path);
            self.view
                .terminal_panel
                .set_workspace_scope(Some(ws_uri.clone()));
            self.task_runner.set_workspace_scope(Some(ws_uri));
        }
        self.view
            .extensions_view
            .set_profiler(Arc::clone(bridge.profiler()));
        self.language_bridge = Some(bridge);
        self.log_to_main_channel(&format!(
            "[info] RustCode {} started.",
            env!("CARGO_PKG_VERSION")
        ));
        self.reset_bridge_sync_state();
        self.sync_bridge_state();
        self.ensure_lsp_for_open_documents();
    }

    fn execute_command_from_dispatch(&self, cmd_id: &str) {
        self.execute_command_from_dispatch_with_args(cmd_id, None);
    }

    pub(super) fn execute_command_from_dispatch_with_args(
        &self,
        cmd_id: &str,
        args: Option<serde_json::Value>,
    ) {
        *self.command_sink.suppress_command.lock() = Some(cmd_id.to_string());
        let _guard = SuppressCommandGuard {
            slot: &self.command_sink.suppress_command,
        };
        let _ = self.commands.execute(cmd_id, args);
    }

    /// Run a command chosen in a native menu, as a title bar menu entry would.
    pub fn run_menu_command(&mut self, command_id: &str) {
        self.execute_command_from_dispatch(command_id);
        self.handle_builtin_command_effects(command_id);
        self.sync_focus_context_keys();
    }

    pub fn drain_pending_command_effects(&mut self) {
        let _ = self.drain_pending_command_effects_returning();
    }

    fn drain_pending_command_effects_returning(&mut self) -> Vec<String> {
        let cmds: Vec<String> = {
            let mut guard = self.command_sink.pending_commands.lock();
            std::mem::take(&mut *guard)
        };
        for cmd in &cmds {
            self.handle_builtin_command_effects(cmd);
        }
        cmds
    }

    /// Builds a `Scene` for the given logical window size without submitting to a surface.
    pub fn build_scene(&self, size: Size) -> Scene {
        self.sync_for_render();
        let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        let theme_styles = self.theme_styles();
        let mut scene = Scene::new();

        self.view
            .render(bounds, &theme_styles, &self.font_metrics, &mut scene);
        scene
    }

    /// Synchronizes bounds, z-order visibility, occlusion, and OS focus for all editor,
    /// split, sidebar, Simple Browser, and PDF Preview webviews.
    pub fn sync_webview_presentation(
        &mut self,
        bounds: Rect,
        window_visible: bool,
        force_bounds: bool,
    ) {
        self.sync_webview_occlusion_and_presentation(bounds, window_visible, force_bounds);
    }

    /// Renders the workbench window into the given render surface and returns the display list.
    pub fn render(&self, surface: &mut dyn RenderSurface) -> Scene {
        let scene = self.build_scene(surface.size());
        surface.render_scene(&scene);
        scene
    }

    /// Primary event router mapping keyboard chords and mouse events to editor edits or commands.
    pub fn dispatch_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let started = std::time::Instant::now();
        let result = self.route_event(event, bounds);
        if !matches!(event, InputEvent::MouseMove(_)) {
            self.observe_navigation();
            self.sync_persisted_breakpoints();
        }
        // Suggestions, parameter hints and hover live in the focused view only (N2).
        let editor_focused = self.view.focused_region == FocusedRegion::Editor;
        self.view.editor_area.sync_editor_popup_owner(editor_focused);
        // Only the kind of input: key events would otherwise spell out what was typed.
        let kind = match event {
            InputEvent::KeyDown(_) | InputEvent::ImeCommit(_) => "key input",
            InputEvent::MouseDown(_) | InputEvent::MouseUp(_) => "mouse click",
            InputEvent::MouseMove(_) => "mouse move",
            InputEvent::ScrollWheel(_) => "scroll",
            _ => "input",
        };
        report_slow(kind, started);
        result
    }

    /// Returns `true` when any editor or view currently has an active animation in progress.
    pub fn has_active_animations(&self) -> bool {
        let mut active = false;
        for ed in self.view.editor_area.editors.values() {
            if ed.has_active_smooth_scroll() {
                active = true;
                break;
            }
        }
        if !active {
            for ed in self.view.editor_area.split_editors.values() {
                if ed.has_active_smooth_scroll() {
                    active = true;
                    break;
                }
            }
        }
        active
    }

    /// Step running animations (smooth scrolling) for one 60 Hz frame. Returns `true` while
    /// another frame is needed.
    pub fn advance_animations(&mut self) -> bool {
        self.advance_animations_dt(1.0 / 60.0)
    }

    /// Frame-rate-independent animation step for elapsed duration `dt_secs`. Returns `true`
    /// while another frame is needed, and `false` once all animations have cleanly settled.
    pub fn advance_animations_dt(&mut self, dt_secs: f32) -> bool {
        let mut moving = false;
        self.view.editor_area.for_each_editor_mut(|_, editor| {
            moving |= editor.advance_smooth_scroll_dt(dt_secs);
        });
        moving
    }

    fn route_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if matches!(event, InputEvent::ScrollWheel(_)) {
            let smooth = self
                .config
                .get::<bool>("editor.smoothScrolling")
                .unwrap_or(false);
            self.view.editor_area.for_each_editor_mut(|_, editor| {
                editor.smooth_scrolling = smooth;
            });
        }
        let drained_cmds = self.drain_pending_command_effects_returning();
        let just_activated_sidebar_cmd = drained_cmds
            .iter()
            .any(|c| c.starts_with("workbench.view."));

        if let Some(pending_action) = self.view.last_action.take() {
            self.handle_workbench_action(pending_action, event, bounds);
        }

        self.sync_focus_context_keys();
        self.sync_menu_preconditions();

        if self.editor_picker_quick_navigate && !self.is_recent_editors_picker_open() {
            self.editor_picker_quick_navigate = false;
            self.sync_live_context_keys();
        }

        // Release of `Ctrl` while in `Ctrl+Tab` quick-navigate mode accepts the highlighted editor.
        if let InputEvent::KeyUp(key_ev) = event {
            if self.editor_picker_quick_navigate
                && !key_ev.modifiers.ctrl
                && self.accept_quick_navigate_editor_picker(bounds)
            {
                return EventResult::Consumed;
            }
        }

        // The terminal's shell list closes on Escape and on any click outside it.
        if self.view.terminal_panel.dismiss_profile_dropdown_for(event) {
            return EventResult::Consumed;
        }

        let no_blocking_popup = !self.view.notifications.has_modal()
            && !self.view.is_explorer_input_active()
            && !self.view.context_menu.is_open
            && !self.view.activity_bar.is_popup_open()
            && !self.view.status_bar.has_overlay_open()
            && !self.view.peek_hierarchy.is_open
            && !self.view.gutter_diff_peek.is_open
            && !self.view.title_bar.is_dropdown_open()
            && !self.view.editor_area.is_breadcrumb_picker_open();

        // While the Quick Open editor picker (`Ctrl+Tab` / `showAllEditors`) is open, allow
        // picker-navigation keybindings (`quickOpenNavigateNext/PreviousInEditorPicker` and
        // `closeQuickOpen`) to resolve without letting arbitrary workbench shortcuts hijack typing.
        if no_blocking_popup && self.is_editors_picker_open() {
            if let InputEvent::KeyDown(key_ev) = event {
                if key_ev.modifiers.ctrl || key_ev.modifiers.meta || key_ev.modifiers.alt {
                    match self.resolve_keybinding_with_scan_code(&key_ev.to_key_combo()) {
                        rustcode_platform::keybindings::KeyDispatchResult::Command {
                            command: cmd_id,
                            ..
                        } if matches!(
                            cmd_id.as_str(),
                            "workbench.action.quickOpenNavigateNextInEditorPicker"
                                | "workbench.action.quickOpenNavigatePreviousInEditorPicker"
                                | "workbench.action.closeQuickOpen"
                        ) =>
                        {
                            if self.is_command_enabled(&cmd_id) {
                                self.execute_command_from_dispatch(&cmd_id);
                                self.handle_builtin_command_effects(&cmd_id);
                                if cmd_id == "workbench.action.closeQuickOpen" {
                                    self.editor_picker_quick_navigate = false;
                                } else if key_ev.modifiers.ctrl
                                    && self.is_recent_editors_picker_open()
                                {
                                    self.editor_picker_quick_navigate = true;
                                }
                                self.sync_all();
                                self.sync_live_status_bar_items();
                            }
                            return EventResult::Consumed;
                        }
                        rustcode_platform::keybindings::KeyDispatchResult::MoreChords { .. } => {
                            self.keybindings.clear_pending_chords();
                        }
                        _ => {}
                    }
                }
            }
        }

        // 1. If key down, check Zen Mode double-Esc & keybindings evaluation first
        // (unless modal overlay, popup menu, statusbar picker, or explorer inline input is open)
        if !self.view.is_command_palette_open && !self.view.is_prompt_open() && no_blocking_popup {
            if let InputEvent::KeyDown(key_ev) = event {
                let is_plain_escape = key_ev.key == rustcode_platform::render::KeyCode::Escape
                    && !key_ev.modifiers.ctrl
                    && !key_ev.modifiers.alt
                    && !key_ev.modifiers.shift
                    && !key_ev.modifiers.meta;
                let defer_escape_to_accessible_diff_viewer = is_plain_escape
                    && self.view.focused_region == FocusedRegion::Editor
                    && self.view.editor_area.is_accessible_diff_viewer_visible()
                    && self.keybindings.pending_chord_sequence().is_empty();
                if self.view.layout.zen_mode
                    && is_plain_escape
                    && !defer_escape_to_accessible_diff_viewer
                    && self.handle_zen_mode_escape()
                {
                    return EventResult::Consumed;
                }
                let is_fn_key = matches!(
                    key_ev.key,
                    rustcode_platform::render::KeyCode::F1
                        | rustcode_platform::render::KeyCode::F2
                        | rustcode_platform::render::KeyCode::F3
                        | rustcode_platform::render::KeyCode::F4
                        | rustcode_platform::render::KeyCode::F5
                        | rustcode_platform::render::KeyCode::F6
                        | rustcode_platform::render::KeyCode::F7
                        | rustcode_platform::render::KeyCode::F8
                        | rustcode_platform::render::KeyCode::F9
                        | rustcode_platform::render::KeyCode::F10
                        | rustcode_platform::render::KeyCode::F11
                        | rustcode_platform::render::KeyCode::F12
                );
                let suppress_for_ext_search = self.view.is_extensions_search_focused()
                    && !is_fn_key
                    && (((key_ev.modifiers.ctrl || key_ev.modifiers.meta)
                        && !key_ev.modifiers.alt
                        && ((!key_ev.modifiers.shift
                            && matches!(
                                key_ev.key,
                                rustcode_platform::render::KeyCode::Char(
                                    'a' | 'A' | 'c' | 'C' | 'v' | 'V' | 'x' | 'X'
                                ) | rustcode_platform::render::KeyCode::Backspace
                                    | rustcode_platform::render::KeyCode::Delete
                            ))
                            || matches!(
                                key_ev.key,
                                rustcode_platform::render::KeyCode::ArrowLeft
                                    | rustcode_platform::render::KeyCode::ArrowRight
                            )))
                        || (!key_ev.modifiers.ctrl
                            && !key_ev.modifiers.alt
                            && !key_ev.modifiers.meta));
                let terminal_focused = self.is_terminal_focused();
                let skip_keybindings_for_shell =
                    terminal_focused && self.terminal_send_keybindings_to_shell();
                if !suppress_for_ext_search
                    && !skip_keybindings_for_shell
                    && !defer_escape_to_accessible_diff_viewer
                {
                    // Like VS Code, once a chord has started in the terminal every key goes
                    // to the keybinding service, not the shell.
                    let in_terminal_chord = terminal_focused
                        && !self.keybindings.pending_chord_sequence().is_empty();
                    match self.resolve_keybinding_with_scan_code(&key_ev.to_key_combo()) {
                        rustcode_platform::keybindings::KeyDispatchResult::Command {
                            command: cmd_id,
                            args,
                        } => {
                            let defer_cancel_anchor_to_editor_widget =
                                cmd_id == "editor.action.cancelSelectionAnchor"
                                    && is_plain_escape
                                    && self.view.editor_area.active_editor().is_some_and(|ed| {
                                        ed.context_menu.is_visible
                                            || ed.rename_input.is_visible
                                            || ed.peek_view.is_visible
                                            || ed.autocomplete.is_visible
                                            || ed.signature_help.is_visible
                                            || ed
                                                .snippet_session
                                                .as_ref()
                                                .is_some_and(|s| !s.finished)
                                    });
                            if !defer_cancel_anchor_to_editor_widget
                                && (!terminal_focused
                                    || in_terminal_chord
                                    || self.terminal_should_skip_shell(&cmd_id))
                            {
                                if self.is_command_enabled(&cmd_id) {
                                    if let Some(arg_val) = args {
                                        let arg_vec = match arg_val {
                                            serde_json::Value::Array(arr) => arr,
                                            other => vec![other],
                                        };
                                        self.execute_ext_or_builtin_command(&cmd_id, arg_vec);
                                    } else {
                                        self.execute_command_from_dispatch(&cmd_id);
                                        self.handle_builtin_command_effects(&cmd_id);
                                    }
                                    if key_ev.modifiers.ctrl
                                        && matches!(
                                            cmd_id.as_str(),
                                            "workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup"
                                                | "workbench.action.quickOpenLeastRecentlyUsedEditorInGroup"
                                                | "workbench.action.quickOpenNavigateNextInEditorPicker"
                                                | "workbench.action.quickOpenNavigatePreviousInEditorPicker"
                                        )
                                        && self.is_recent_editors_picker_open()
                                    {
                                        self.editor_picker_quick_navigate = true;
                                    }
                                    self.sync_live_context_keys();
                                    self.sync_all();
                                    self.sync_live_status_bar_items();
                                }
                                return EventResult::Consumed;
                            }
                        }
                        rustcode_platform::keybindings::KeyDispatchResult::MoreChords {
                            pending,
                        } => {
                            if !terminal_focused
                                || (!is_plain_escape
                                    && self.terminal_captures_chord_prefix(&pending))
                            {
                                return EventResult::Consumed;
                            }
                            self.keybindings.clear_pending_chords();
                        }
                        rustcode_platform::keybindings::KeyDispatchResult::NoMatch => {
                            if in_terminal_chord {
                                // An unknown second key ends the chord; it never reaches the shell.
                                return EventResult::Consumed;
                            }
                        }
                    }
                }
            }
        }

        // 1b. `Tab` after an Emmet abbreviation in HTML/CSS expands it, as in VS Code.
        if let InputEvent::KeyDown(key_ev) = event {
            if key_ev.key == rustcode_platform::render::KeyCode::Tab
                && !key_ev.modifiers.ctrl
                && !key_ev.modifiers.alt
                && !key_ev.modifiers.meta
                && !key_ev.modifiers.shift
                && !self.tab_focus_mode
                && self.view.focused_region == FocusedRegion::Editor
                && !self.view.is_command_palette_open
                && !self.view.is_prompt_open()
                && no_blocking_popup
                && self.try_expand_emmet_on_tab()
            {
                return EventResult::Consumed;
            }
        }

        // 2. Route event to workbench view hierarchy
        self.sync_terminal_pty_mode();
        if let Some(ed) = self.view.editor_area.active_editor_mut() {
            ed.set_tab_focus_mode(self.tab_focus_mode);
        }
        let before_edit_stamp = if self.view.focused_region == FocusedRegion::Editor
            && !matches!(
                event,
                InputEvent::MouseMove(_) | InputEvent::ScrollWheel(_) | InputEvent::KeyUp(_)
            ) {
            self.active_editor_buffer_stamp()
        } else {
            None
        };
        let mut res = self.view.handle_event(event, bounds);
        if let Some((before_ptr, before_rev)) = before_edit_stamp {
            if let Some((after_ptr, after_rev)) = self.active_editor_buffer_stamp() {
                if before_ptr == after_ptr && after_rev != before_rev {
                    self.record_active_edit_location_fast();
                }
            }
        }
        if self.editor_picker_quick_navigate && !self.is_recent_editors_picker_open() {
            self.editor_picker_quick_navigate = false;
            self.sync_live_context_keys();
        }
        if res == EventResult::Ignored && self.tab_focus_mode {
            if let InputEvent::KeyDown(key_ev) = event {
                if key_ev.key == rustcode_platform::render::KeyCode::Tab
                    && !key_ev.modifiers.ctrl
                    && !key_ev.modifiers.alt
                    && !key_ev.modifiers.meta
                {
                    self.focus_adjacent_part(!key_ev.modifiers.shift);
                    res = EventResult::Consumed;
                }
            }
        }
        let _ = self.flush_pending_settings_writes();

        // Preserve sidebar visibility if a sidebar view command was just drained on the same click
        if just_activated_sidebar_cmd
            && matches!(event, InputEvent::MouseDown(_))
            && matches!(
                self.view.activity_bar.last_action,
                Some(crate::activitybar::ActivityBarAction::ToggleSidebar)
            )
            && matches!(self.view.last_action, Some(WorkbenchAction::SidebarToggled(false)))
        {
            self.view.layout.mutate(|l| l.sidebar_visible = true);
            self.view.last_action = None;
        }

        // 3. Update context keys from focused region
        self.sync_focus_context_keys();

        // 3b. Poll EditorView actions (GoToDefinition, FormatDocument, OpenCommandPalette, Hover, M1 actions)
        let editor_action = self
            .view
            .editor_area
            .active_editor_mut()
            .and_then(|ed| ed.take_last_action());
        if let Some(ed_act) = editor_action {
            match ed_act {
                EditorAction::GoToDefinition(pos) => {
                    self.trigger_go_to_definition_at(pos);
                }
                EditorAction::FormatDocument => {
                    self.trigger_format_active_document(false);
                }
                EditorAction::OpenCommandPalette => {
                    self.open_command_palette();
                }
                EditorAction::HoverRequested(pos) => {
                    if let Some((uri, lang)) = self.active_editor_uri_and_lang() {
                        self.trigger_hover_at(uri, lang, pos);
                    }
                }
                EditorAction::TriggerSignatureHelp(pos) => {
                    self.trigger_signature_help_at(pos);
                }
                EditorAction::PeekReferences(pos) => {
                    self.trigger_references_at(pos);
                }
                EditorAction::GoToImplementation(pos) => {
                    self.trigger_implementation_at(pos);
                }
                EditorAction::GoToTypeDefinition(pos) => {
                    self.trigger_type_definition_at(pos);
                }
                EditorAction::StartRename(pos) => {
                    self.trigger_prepare_rename_at(pos);
                }
                EditorAction::RenameConfirm {
                    position,
                    new_name,
                    preview,
                } => {
                    self.trigger_rename_at(position, new_name, preview);
                }
                EditorAction::PeekNavigate { uri, range } => {
                    let loc = LspLocation {
                        uri,
                        range: LspRange::new(
                            LspPosition::new(range.start.line as u32, range.start.column as u32),
                            LspPosition::new(range.end.line as u32, range.end.column as u32),
                        ),
                    };
                    self.navigate_to_definition_locations(&[loc]);
                }
                EditorAction::ExecuteCodeLens { command, arguments } => {
                    if command.starts_with("merge-conflict.")
                        || command.starts_with("merge.")
                        || command.starts_with("mergeEditor.")
                    {
                        let conflict_id = arguments
                            .first()
                            .and_then(|v| v.as_u64())
                            .map(|n| n as usize);
                        self.handle_merge_command(&command, conflict_id);
                    } else if let Some(bridge) = &self.language_bridge {
                        if bridge.is_js_command(&command) {
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                let b = Arc::clone(bridge);
                                handle.spawn(async move {
                                    let _ = b.request_execute_command(&command, arguments).await;
                                });
                            }
                        } else {
                            let arg_val = (!arguments.is_empty())
                                .then_some(serde_json::Value::Array(arguments));
                            self.execute_command_from_dispatch_with_args(&command, arg_val);
                            self.handle_builtin_command_effects(&command);
                        }
                    } else {
                        let arg_val =
                            (!arguments.is_empty()).then_some(serde_json::Value::Array(arguments));
                        self.execute_command_from_dispatch_with_args(&command, arg_val);
                        self.handle_builtin_command_effects(&command);
                    }
                }
                EditorAction::OpenDocumentLink { target } => {
                    if rustcode_platform::is_file_uri(&target) || Path::new(&target).exists() {
                        let p = rustcode_platform::file_uri_to_path(&target);
                        self.open_path(&p, false);
                    } else if let Some(bridge) = &self.language_bridge {
                        let _ = bridge.env_manager.open_external(&target);
                    }
                }
                EditorAction::ShowCallHierarchy(pos) => {
                    self.trigger_call_hierarchy_at(pos, HierarchyMode::CallIncoming);
                }
                EditorAction::ShowTypeHierarchy(pos) => {
                    self.trigger_type_hierarchy_at(pos, HierarchyMode::TypeSupertypes);
                }
                EditorAction::ExecuteCommand(cmd) => {
                    self.execute_command_from_dispatch(&cmd);
                    self.handle_builtin_command_effects(&cmd);
                }
            }
        }

        if let InputEvent::MouseMove(mm) = event {
            let hover_pos = self
                .view
                .editor_area
                .active_editor()
                .and_then(|ed| ed.hover_request_position());
            match (self.active_editor_uri_and_lang(), hover_pos) {
                (Some((uri, lang)), Some(pos)) => {
                    if self.last_hover_request.as_ref() != Some(&(uri.clone(), pos)) {
                        self.last_hover_request = Some((uri.clone(), pos));
                        if self.view.debug_sidebar.session.is_active
                            && self.view.debug_sidebar.session.is_paused
                        {
                            let expr = self
                                .view
                                .editor_area
                                .active_editor()
                                .and_then(|ed| {
                                    let line = ed.buffer.read().get_line_content(pos.line)?;
                                    let chars: Vec<char> = line.chars().collect();
                                    let col = pos.column.min(chars.len());
                                    let is_ident =
                                        |c: char| c.is_alphanumeric() || c == '_' || c == '.';
                                    let mut start = col;
                                    while start > 0 && is_ident(chars[start - 1]) {
                                        start -= 1;
                                    }
                                    let mut end = col;
                                    while end < chars.len() && is_ident(chars[end]) {
                                        end += 1;
                                    }
                                    (end > start)
                                        .then(|| chars[start..end].iter().collect::<String>())
                                })
                                .unwrap_or_default();
                            if !expr.is_empty() {
                                self.trigger_debug_hover_eval(&expr, mm.position);
                            }
                        } else {
                            self.trigger_hover_at(uri, lang, pos);
                        }
                    }
                }
                _ => {
                    if self.last_hover_request.is_some() {
                        self.last_hover_request = None;
                        self.view.debug_hover.hide();
                        if let Some(ed) = self.view.editor_area.active_editor_mut() {
                            let had_hover = ed.lsp_hover.is_some();
                            ed.clear_lsp_hover();
                            if had_hover {
                                res = EventResult::Consumed;
                            }
                        }
                    }
                }
            }
        } else if let InputEvent::KeyDown(key_ev) = event {
            if self.view.focused_region == FocusedRegion::Editor
                && !key_ev.modifiers.ctrl
                && !key_ev.modifiers.alt
                && !key_ev.modifiers.meta
            {
                if let crate::workbench_view::FocusedRegion::Editor = self.view.focused_region {
                    if let Some((_uri, lang)) = self.active_editor_uri_and_lang() {
                        let typed_char = match key_ev.key {
                            rustcode_platform::render::KeyCode::Char(c) => Some(c),
                            rustcode_platform::render::KeyCode::Enter => Some('\n'),
                            _ => key_ev
                                .text
                                .as_deref()
                                .and_then(|t| t.chars().next()),
                        };
                        let is_trigger = typed_char.is_some_and(|ch| {
                            self.language_bridge.as_ref().is_some_and(|b| {
                                b.lsp_manager.get_trigger_characters(&lang).contains(&ch)
                            }) || matches!(ch, '.' | ':' | '<' | '/')
                        });
                        if is_trigger {
                            if let Some(pos) = self
                                .view
                                .editor_area
                                .active_editor()
                                .map(|ed| ed.primary_position())
                            {
                                self.trigger_completions_at(pos, typed_char);
                            }
                        } else if typed_char.is_some_and(|ch| ch.is_alphanumeric() || ch == '_') {
                            // editor.quickSuggestions: ask the language service when a word starts
                            // (or the list is closed), like VS Code; typing on filters the list.
                            let quick = self.view.editor_area.active_editor().and_then(|ed| {
                                let (_, word) = ed.completion_word_before_cursor();
                                let starts_word = word.chars().count() == 1;
                                (ed.quick_suggestions_enabled
                                    && ed.quick_suggest_allowed_at_cursor()
                                    && (starts_word || !ed.autocomplete.is_visible))
                                    .then(|| ed.primary_position())
                            });
                            if let Some(pos) = quick {
                                self.trigger_completions_at(pos, None);
                            }
                        }
                        if matches!(typed_char, Some('(') | Some(',')) {
                            if let Some(pos) = self
                                .view
                                .editor_area
                                .active_editor()
                                .map(|ed| ed.primary_position())
                            {
                                self.trigger_signature_help_at(pos);
                            }
                        } else if typed_char == Some(')') {
                            if let Some(ed) = self.view.editor_area.active_editor_mut() {
                                ed.clear_signature_help();
                            }
                        }
                        if let Some(ch) = typed_char {
                            if matches!(ch, '}' | ';' | '\n') {
                                if let Some(pos) = self
                                    .view
                                    .editor_area
                                    .active_editor()
                                    .map(|ed| ed.primary_position())
                                {
                                    self.trigger_on_type_formatting(pos, ch);
                                }
                            }
                            if matches!(
                                lang.as_str(),
                                "html" | "xml" | "javascriptreact" | "typescriptreact"
                            ) && (ch.is_alphanumeric() || matches!(ch, '<' | '>'))
                            {
                                if let Some(pos) = self
                                    .view
                                    .editor_area
                                    .active_editor()
                                    .map(|ed| ed.primary_position())
                                {
                                    self.trigger_linked_editing_at(pos);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 3c. Drain Phase 4/5/6 live widget actions (StatusBar picker, Git Gutter Peek,
        // Peek Hierarchy, Problems, Explorer Extended, Search Editor, Disassembly/Memory,
        // Format Selection, Diff Hunk actions, Settings Open JSON, Keybindings, SCM, DAP)
        if let Some(picker_res) = self.view.status_bar.take_picker_result() {
            self.handle_status_bar_picker_result(picker_res);
        }
        if let Some(line_1based) = self.view.pending_git_gutter_peek_line.take() {
            self.open_gutter_diff_peek_at_line(line_1based);
        }
        if let Some(peek_act) = self.view.peek_hierarchy.take_last_action() {
            self.handle_peek_hierarchy_action(peek_act);
        }
        if let Some(gutter_act) = self.view.gutter_diff_peek.last_action.take() {
            self.handle_gutter_diff_peek_action(gutter_act);
        }
        if let Some(prob_act) = self.view.problems_panel.last_action.take() {
            self.handle_problems_action(prob_act);
        }
        // Settings gear menu: Copy Setting ID / Copy Setting as JSON.
        for settings_view in self.view.editor_area.settings_views.values_mut() {
            if let Some(text) = settings_view.pending_clipboard_text.take() {
                let _ = self.clipboard_backend.write_text(&text);
            }
        }
        if let Some(ext_act) = self.view.explorer.last_extended_action.take() {
            self.handle_explorer_extended_action(ext_act);
        }
        if let Some(active_uri) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
        {
            if let Some(se_act) = self
                .view
                .search_editors
                .get_mut(&active_uri)
                .and_then(|se| se.take_last_action())
            {
                self.handle_search_editor_action(&active_uri, se_act);
            }
            if let Some(disasm_act) = self
                .view
                .disassembly_views
                .get_mut(&active_uri)
                .and_then(|dv| dv.last_action.take())
            {
                match disasm_act {
                    crate::debug::views::DisassemblyAction::ToggleAddressBreakpoint {
                        address,
                        enabled,
                    } => {
                        if let Some(client) = self.dap_client.clone() {
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                let bps = if enabled {
                                    serde_json::json!([{ "instructionReference": address }])
                                } else {
                                    serde_json::json!([])
                                };
                                handle.spawn(async move {
                                    let _ = client
                                        .send_request(
                                            "setInstructionBreakpoints",
                                            Some(serde_json::json!({ "breakpoints": bps })),
                                        )
                                        .await;
                                });
                            }
                        }
                    }
                    crate::debug::views::DisassemblyAction::SelectInstruction { .. } => {}
                    crate::debug::views::DisassemblyAction::Refresh { memory_reference } => {
                        self.open_disassembly_view(&memory_reference);
                    }
                }
            }
            if let Some(mem_act) = self
                .view
                .memory_views
                .get_mut(&active_uri)
                .and_then(|mv| mv.last_action.take())
            {
                match mem_act {
                    crate::debug::views::MemoryViewAction::WriteMemory {
                        memory_reference,
                        offset,
                        base64_data,
                        ..
                    } => {
                        if let Some(client) = self.dap_client.clone() {
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                handle.spawn(async move {
                                    let _ = client
                                        .write_memory(
                                            &memory_reference,
                                            Some(offset),
                                            &base64_data,
                                            None,
                                        )
                                        .await;
                                });
                            }
                        }
                    }
                    crate::debug::views::MemoryViewAction::ReadMemory {
                        memory_reference,
                        offset,
                        count,
                    } => {
                        if let Some(client) = self.dap_client.clone() {
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                let queue = Arc::clone(&self.pending_dap_async_results);
                                handle.spawn(async move {
                                    if let Ok(resp) = client
                                        .read_memory(&memory_reference, Some(offset), count)
                                        .await
                                    {
                                        queue.lock().push(
                                            phase6_dev_git::PendingDapAsyncResult::MemoryRead {
                                                memory_reference,
                                                response: resp,
                                            },
                                        );
                                    }
                                });
                            }
                        }
                    }
                }
            }
        }
        if let Some(fmt_range) = self
            .view
            .editor_area
            .active_editor_mut()
            .and_then(|ed| ed.take_format_selection_request())
        {
            self.trigger_range_formatting(fmt_range);
        }
        self.sync_active_diff_editor_actions();
        self.process_settings_ui_open_json_requests();
        self.process_keybindings_extended_actions();
        self.drain_scm_extended_actions();
        self.drain_hierarchy_lazy_requests();
        self.drain_terminal_panel_events();
        self.sync_editor_terminal_tabs();
        self.drain_testing_extended_actions();
        self.poll_dap_extended();

        if let Some(search_act) = self.view.search_view.last_action.take() {
            self.handle_search_action(&search_act);
        }

        // 4. Process any actions emitted by views
        let had_view_action = if let Some(action) = self.view.last_action.take() {
            self.handle_workbench_action(action, event, bounds);
            true
        } else {
            false
        };

        let is_high_freq_nav = matches!(event, InputEvent::MouseMove(_))
            || (matches!(event, InputEvent::ScrollWheel(_)) && !had_view_action);
        if !is_high_freq_nav {
            if bounds.is_finite_positive() {
                let regions = self.view.compute_regions(bounds);
                if self.view.layout.panel_visible && self.view.layout.active_panel_tab == "terminal"
                {
                    let panel_content = self.view.panel_content_rect(regions.panel);
                    self.view.terminal_panel.resize_to_bounds(panel_content);
                }
                self.sync_webview_presentation(bounds, true, false);
            }
            self.poll_runtime_events();
        }
        if self.config.revision() != self.synced_config_revision {
            self.sync_configuration();
        }
        if !is_high_freq_nav {
            self.sync_window_title();
            self.sync_active_editor_outline();
        }

        res
    }

    fn handle_workbench_action(
        &mut self,
        action: WorkbenchAction,
        event: &InputEvent,
        bounds: Rect,
    ) {
        match action {
            WorkbenchAction::ExecuteCommand(cmd) => {
                if self.view.command_palette_history.first() == Some(&cmd) {
                    self.persist_command_palette_history();
                }
                if !self.handle_quick_open_dynamic_command(&cmd) {
                    self.execute_command_from_dispatch(&cmd);
                    self.handle_builtin_command_effects(&cmd);
                }
                self.sync_focus_context_keys();
                self.sync_live_status_bar_items();
            }
            WorkbenchAction::OpenFile(path) => {
                let keep_sidebar_focus = self.view.focused_region
                    == crate::workbench_view::FocusedRegion::Sidebar
                    // The explorer opens on release, other sidebar views on press.
                    && matches!(event, InputEvent::MouseDown(_) | InputEvent::MouseUp(_))
                    && !matches!(
                        self.view.layout.active_sidebar_view.as_str(),
                        "search" | "workbench.view.search"
                    );
                let uri = self
                    .view
                    .editor_area
                    .find_open_tab_uri_for_path(&path)
                    .unwrap_or_else(|| rustcode_platform::path_to_file_uri(&path));
                let title = path.file_name().map_or("untitled", |n| n.to_str().unwrap_or(""));
                // Already open in the view, so this must not pin a preview tab. Opening
                // by keyboard does pin; `open_file` never demotes a pinned tab.
                let is_preview = !matches!(event, InputEvent::KeyDown(_));
                self.open_decoded_file(&uri, title, &path, is_preview);
                if keep_sidebar_focus {
                    self.view.focused_region =
                        crate::workbench_view::FocusedRegion::Sidebar;
                }
                self.sync_focus_context_keys();
            }
            WorkbenchAction::JumpToDiagnostic { uri, line, column } => {
                let path = rustcode_platform::file_uri_to_path(&uri);
                let target_uri = if !uri.contains("://") && !path.is_absolute() {
                    uri.clone()
                } else {
                    self.view
                        .editor_area
                        .find_open_tab_uri_for_path(&path)
                        .unwrap_or_else(|| uri.clone())
                };
                let title = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("untitled");
                self.open_decoded_file(&target_uri, title, &path, true);
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.jump_to_position_and_unfold(Position::new(line, column));
                    if let Some(diags) = self
                        .view
                        .problems_panel
                        .files
                        .get(&uri)
                        .or_else(|| self.view.problems_panel.files.get(&target_uri))
                    {
                        editor.set_diagnostics(diags.clone());
                    }
                }
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
            }
            WorkbenchAction::SidebarToggled(_) => {}
            WorkbenchAction::OpenRecentFolder(path) => self.request_open_folder(&path),
            WorkbenchAction::KeybindingsAction(act) => self.handle_keybindings_action(act),
            WorkbenchAction::SearchAction(act) => self.handle_search_action(&act),
            WorkbenchAction::RemoteViewAction(act) => self.handle_remote_view_action(act),
            WorkbenchAction::SecondarySidebarToggled(_) => {}
            WorkbenchAction::PanelToggled(_) => {}
            WorkbenchAction::TitleBarAction(act) => match act {
                TitleBarAction::CloseWindow => {
                    self.pending_window_close_request = true;
                }
                TitleBarAction::MinimizeWindow => {
                    self.pending_window_minimize_request = true;
                }
                TitleBarAction::MaximizeOrRestoreWindow => {
                    self.pending_window_maximize_toggle_request = true;
                }
                TitleBarAction::DragWindow => {
                    self.pending_window_drag_request = true;
                }
                TitleBarAction::ExecuteCommand(cmd) => {
                    self.execute_command_from_dispatch(&cmd);
                    self.handle_builtin_command_effects(&cmd);
                    self.sync_focus_context_keys();
                }
                TitleBarAction::TogglePrimarySidebar
                | TitleBarAction::ToggleSecondarySidebar
                | TitleBarAction::TogglePanel => {}
            },
            WorkbenchAction::ContextMenuCommand {
                command,
                context_path,
            } => {
                let location = self.view.context_menu.location.clone();
                let context_tab = self.view.context_menu.take_context_tab();
                if location == "explorer/context" {
                    if let Some(p) = &context_path {
                        self.view.explorer.model.selected_path = Some(p.clone());
                    }
                }
                self.active_tab_context_target = context_tab;
                self.active_context_path = context_path;
                self.active_context_menu_location = Some(location);
                self.execute_command_from_dispatch(&command);
                self.handle_builtin_command_effects(&command);
                self.active_tab_context_target = None;
                self.active_context_path = None;
                self.active_context_menu_location = None;
                self.view.editor_area.clear_context_menu_tab();
                self.view.scm_view.clear_context_target();
                self.sync_focus_context_keys();
            }
            WorkbenchAction::OpenDiff {
                path,
                title,
                original,
                modified,
            } => {
                let norm = path.to_string_lossy().replace('\\', "/");
                let path_str = if title.ends_with("(Index)") {
                    format!("diff://staged/{norm}")
                } else {
                    format!("diff://{norm}")
                };
                if !self.view.editor_area.diff_editors.contains_key(&path_str) {
                    self.view
                        .editor_area
                        .open_diff(&path_str, &title, &original, &modified);
                    self.view
                        .editor_area
                        .sync_breadcrumbs(Some(&self.view.workspace));
                }
                let resolved_path = self.resolve_scm_path(&path);
                self.configure_diff_editor_for_uri(&path_str, Some(resolved_path));
                self.view.sync_scm_status_bar();
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
                self.sync_live_status_bar_items();
            }
            WorkbenchAction::DebugToolbar(tb) => {
                self.handle_debug_toolbar_action(&tb);
            }
            WorkbenchAction::DebugAction(act) => {
                self.handle_debug_view_action(&act);
            }
            WorkbenchAction::ScmAction(act) => {
                match &act {
                    ScmAction::DiscardChanges(p) => {
                        let abs_path = self.resolve_scm_path(p);
                        self.refresh_open_file_from_disk(&abs_path);
                        self.invalidate_git_caches();
                        self.sync_git_blame_and_timeline();
                    }
                    ScmAction::OpenMergeEditor(p) => {
                        self.open_merge_editor_for_path(p);
                    }
                    ScmAction::InitializeRepository => {
                        self.view.notifications.dismiss_local("builtin:scm.error");
                        self.invalidate_git_caches();
                        self.sync_git_blame_and_timeline();
                    }
                    ScmAction::Commit { .. }
                    | ScmAction::StageFile(_)
                    | ScmAction::UnstageFile(_)
                    | ScmAction::StageAll
                    | ScmAction::UnstageAll
                    | ScmAction::Refresh => {
                        self.invalidate_git_caches();
                        self.sync_git_blame_and_timeline();
                    }
                    ScmAction::OpenFolder => {
                        self.open_folder_dialog();
                    }
                    ScmAction::OpenDocs(url) => {
                        self.open_scm_external_docs(url);
                    }
                    ScmAction::PublishToGitHub => {
                        self.view.notifications.push_builtin_info(
                            "builtin:scm.publishToGitHub",
                            "To publish to GitHub, initialize a Git repository and add a remote (e.g. `git remote add origin <url>`), or install a GitHub authentication extension.",
                            &[],
                        );
                    }
                    ScmAction::OperationError { message } => {
                        self.view.notifications.push_builtin_toast(
                            "builtin:scm.error",
                            rustcode_ext_host::window::NotificationSeverity::Error,
                            message,
                            None,
                            &[],
                        );
                    }
                    ScmAction::OpenDiff { .. } => {}
                    ScmAction::ExecuteExtCommand { command, arguments } => {
                        self.execute_ext_or_builtin_command(command, arguments.clone());
                    }
                    ScmAction::AcceptExtInput {
                        source_control_id,
                        value,
                    } => {
                        self.handle_ext_scm_accept_input(source_control_id, value);
                    }
                }
                self.view.sync_scm_status_bar();
            }
            WorkbenchAction::ExtensionsAction(act) => {
                self.handle_extensions_action(&act);
            }
            WorkbenchAction::ExtensionDetailAction(act) => {
                self.handle_extension_detail_action(&act);
            }
            WorkbenchAction::OutputAction(act) => {
                self.handle_output_action(act);
            }
            WorkbenchAction::TerminalAction(act) => {
                let needs_exec = match &act {
                    TerminalAction::NewTerminal { id } | TerminalAction::SplitTerminal { id } => {
                        id.is_empty() || self.view.terminal_panel.manager.terminal(id).is_none()
                    }
                    TerminalAction::CloseTerminal { id } => {
                        id.is_empty() || self.view.terminal_panel.manager.terminal(id).is_some()
                    }
                    TerminalAction::SelectTab { .. }
                    | TerminalAction::FocusPane { .. }
                    | TerminalAction::ClearTerminal { .. } => true,
                    TerminalAction::CommandExecuted { .. } => false,
                };
                if needs_exec {
                    self.view.terminal_panel.handle_terminal_action(&act);
                    self.view.terminal_panel.last_action = None;
                }
                if let TerminalAction::CloseTerminal { ref id } = act {
                    if let Some(ext_id) = self
                        .ext_terminal_map
                        .iter()
                        .find(|(_, lid)| *lid == id)
                        .map(|(eid, _)| eid.clone())
                    {
                        self.ext_terminal_map.remove(&ext_id);
                        if let Some(bridge) = &self.language_bridge {
                            bridge.terminal_manager.dispose_terminal(&ext_id);
                        }
                    }
                    if !self.view.terminal_panel.has_active_terminal() {
                        self.view.layout.mutate(|l| l.panel_visible = false);
                        if self.view.focused_region == FocusedRegion::Panel {
                            self.view.focused_region = FocusedRegion::Editor;
                        }
                    }
                }
                if self.view.layout.panel_visible
                    && self.view.layout.active_panel_tab == "terminal"
                    && bounds.is_finite_positive()
                {
                    let regions = self.view.compute_regions(bounds);
                    let panel_content = self.view.panel_content_rect(regions.panel);
                    self.view.terminal_panel.resize_to_bounds(panel_content);
                }
                self.poll_terminal_ptys();
                self.sync_focus_context_keys();
            }
            WorkbenchAction::NotificationAction(act) => {
                self.handle_notification_action(act);
            }
            WorkbenchAction::PromptAction(act) => {
                match &act {
                    PromptUiAction::SubmitQuickPick { id, value }
                        if id == "builtin:configureLocale" =>
                    {
                        if let Some(lang_id) = value
                            .get("languageId")
                            .or_else(|| value.get("description"))
                            .and_then(|v| v.as_str())
                        {
                            let write_res = if let Some(argv_path) = &self.argv_path {
                                write_argv_locale(argv_path, lang_id)
                            } else {
                                Ok(())
                            };
                            match write_res {
                                Ok(()) => {
                                    let msg = self.localizer.localize(
                                        "configureLocale.restartNotice",
                                        "Display language set to '{0}'. Restart RustCode to apply changes.",
                                        &[lang_id],
                                    );
                                    self.view.announce_live(msg.clone());
                                    self.view.notifications.push_builtin_info(
                                        "builtin:configureLocaleRestart",
                                        &msg,
                                        &[],
                                    );
                                }
                                Err(err) => {
                                    self.view.notifications.push_builtin_info(
                                        "builtin:configureLocaleError",
                                        &err,
                                        &[],
                                    );
                                }
                            }
                        }
                        return;
                    }
                    PromptUiAction::SubmitInputBox { id, value }
                        if id == commands::KEYBINDING_INPUT =>
                    {
                        self.apply_keybinding(value);
                        return;
                    }
                    PromptUiAction::SubmitQuickPick { id, value }
                        if id.starts_with("builtin:") =>
                    {
                        if id == commands::RECENT_EDITORS_PICK {
                            self.editor_picker_quick_navigate = false;
                        }
                        self.handle_workbench_pick(id, value);
                        self.sync_live_context_keys();
                        return;
                    }
                    PromptUiAction::SelectQuickPickItem { id, item, .. }
                        if id == commands::COLOR_THEME_PICK =>
                    {
                        self.preview_color_theme(item);
                        return;
                    }
                    PromptUiAction::Cancel { id } if id == commands::COLOR_THEME_PICK => {
                        self.cancel_color_theme_preview();
                        return;
                    }
                    PromptUiAction::Cancel { id } if id.starts_with("builtin:") => {
                        if id == commands::RECENT_EDITORS_PICK {
                            self.editor_picker_quick_navigate = false;
                        }
                        return;
                    }
                    _ => {}
                }
                let is_local = match &act {
                    PromptUiAction::SubmitQuickPick { id, .. }
                    | PromptUiAction::SelectQuickPickItem { id, .. }
                    | PromptUiAction::SubmitInputBox { id, .. }
                    | PromptUiAction::ValidateInput { id, .. }
                    | PromptUiAction::QuickInputValueChanged { id, .. }
                    | PromptUiAction::Cancel { id } => id.starts_with("local:"),
                };
                let is_quick_input = match &act {
                    PromptUiAction::SubmitQuickPick { id, .. }
                    | PromptUiAction::SelectQuickPickItem { id, .. }
                    | PromptUiAction::SubmitInputBox { id, .. }
                    | PromptUiAction::ValidateInput { id, .. }
                    | PromptUiAction::QuickInputValueChanged { id, .. }
                    | PromptUiAction::Cancel { id } => id.starts_with("qi:"),
                };
                if is_local {
                    self.handle_local_prompt_action(act);
                } else if is_quick_input {
                    if let Some(bridge) = &self.language_bridge {
                        match act {
                            PromptUiAction::QuickInputValueChanged { id, value } => {
                                let raw_id = id.trim_start_matches("qi:");
                                bridge.window_manager.emit_quick_input_event(
                                    &bridge.rpc_bridge,
                                    raw_id,
                                    "didChangeValue",
                                    serde_json::json!({ "value": value }),
                                );
                            }
                            PromptUiAction::SelectQuickPickItem { id, item, .. } => {
                                let raw_id = id.trim_start_matches("qi:");
                                bridge.window_manager.emit_quick_input_event(
                                    &bridge.rpc_bridge,
                                    raw_id,
                                    "didChangeActive",
                                    serde_json::json!({ "items": [item] }),
                                );
                            }
                            PromptUiAction::SubmitQuickPick { id, value } => {
                                let raw_id = id.trim_start_matches("qi:");
                                let items = if value.is_array() {
                                    value
                                } else {
                                    serde_json::json!([value])
                                };
                                bridge.window_manager.emit_quick_input_event(
                                    &bridge.rpc_bridge,
                                    raw_id,
                                    "didChangeSelection",
                                    serde_json::json!({ "items": items }),
                                );
                                bridge.window_manager.emit_quick_input_event(
                                    &bridge.rpc_bridge,
                                    raw_id,
                                    "didAccept",
                                    serde_json::json!({}),
                                );
                            }
                            PromptUiAction::SubmitInputBox { id, value } => {
                                let raw_id = id.trim_start_matches("qi:");
                                bridge.window_manager.emit_quick_input_event(
                                    &bridge.rpc_bridge,
                                    raw_id,
                                    "didChangeValue",
                                    serde_json::json!({ "value": value }),
                                );
                                bridge.window_manager.emit_quick_input_event(
                                    &bridge.rpc_bridge,
                                    raw_id,
                                    "didAccept",
                                    serde_json::json!({}),
                                );
                            }
                            PromptUiAction::Cancel { id } => {
                                let raw_id = id.trim_start_matches("qi:");
                                bridge.window_manager.emit_quick_input_event(
                                    &bridge.rpc_bridge,
                                    raw_id,
                                    "didHide",
                                    serde_json::json!({}),
                                );
                            }
                            PromptUiAction::ValidateInput { .. } => {}
                        }
                    }
                } else if let Some(bridge) = &self.language_bridge {
                    match act {
                        PromptUiAction::SubmitQuickPick { id, value } => {
                            let _ = bridge.window_manager.respond_prompt(&id, Some(value));
                        }
                        PromptUiAction::SelectQuickPickItem {
                            client_id, item, ..
                        } => {
                            if let Some(cid) = client_id {
                                bridge.notify_quick_pick_item_selected(&cid, item);
                            }
                        }
                        PromptUiAction::SubmitInputBox { id, value } => {
                            let _ = bridge
                                .window_manager
                                .respond_prompt(&id, Some(serde_json::Value::String(value)));
                        }
                        PromptUiAction::ValidateInput {
                            id,
                            client_id,
                            value,
                        } => {
                            if let Some(cid) = client_id {
                                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                    let bridge_clone = Arc::clone(bridge);
                                    let overlay_weak = self.view.prompt_overlay.weak_state();
                                    handle.spawn(async move {
                                        if let Ok(val_opt) =
                                            bridge_clone.request_validate_input(&cid, &value).await
                                        {
                                            let msg = val_opt.and_then(|v| match v {
                                                serde_json::Value::String(s)
                                                    if !s.is_empty() =>
                                                {
                                                    Some(s)
                                                }
                                                serde_json::Value::Object(obj) => obj
                                                    .get("message")
                                                    .and_then(|m| m.as_str())
                                                    .filter(|s| !s.is_empty())
                                                    .map(ToString::to_string),
                                                _ => None,
                                            });
                                            if let Some(state_arc) = overlay_weak.upgrade() {
                                                let mut guard = state_arc.write();
                                                if let Some(active) = guard.as_mut() {
                                                    if active.id == id {
                                                        active.set_validation_message(msg);
                                                    }
                                                }
                                            }
                                        }
                                    });
                                }
                            }
                        }
                        PromptUiAction::QuickInputValueChanged { .. } => {}
                        PromptUiAction::Cancel { id } => {
                            let _ = bridge.window_manager.cancel_prompt(&id);
                        }
                    }
                }
            }
            WorkbenchAction::TestingAction(act) => match act {
                TestingAction::RunAll => {
                    let controllers = self
                        .language_bridge
                        .as_ref()
                        .map(|bridge| bridge.test_manager.list_controllers())
                        .unwrap_or_default();
                    if controllers.iter().all(|c| c.items.is_empty()) {
                        // VS Code's Run All Tests says so instead of doing nothing.
                        self.view.notifications.push_builtin_info(
                            "builtin:testingNoTests",
                            "No tests found in this workspace. You may need to install a test \
                             provider extension",
                            &[],
                        );
                    } else if let Some(bridge) = &self.language_bridge {
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            for ctrl in controllers {
                                let b = Arc::clone(bridge);
                                let cid = ctrl.id;
                                handle.spawn(async move {
                                    let _ = b
                                        .request_run_tests(&cid, serde_json::json!({}))
                                        .await;
                                });
                            }
                        }
                    }
                }
                TestingAction::RunController(controller_id) => {
                    if let Some(bridge) = &self.language_bridge {
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            let b = Arc::clone(bridge);
                            handle.spawn(async move {
                                let _ = b
                                    .request_run_tests(&controller_id, serde_json::json!({}))
                                    .await;
                            });
                        }
                    }
                }
                TestingAction::OpenUri(_)
                | TestingAction::SelectItem(_)
                | TestingAction::FindTestExtensions => {}
            },
            WorkbenchAction::ExplorerAction(act) => match act {
                ExplorerAction::ExpandContributedItem {
                    view_id,
                    element_id,
                } => {
                    self.fetch_contributed_tree_children(&view_id, Some(element_id));
                }
                ExplorerAction::ExecuteContributedCommand { command, arguments } => {
                    let arg_val = if arguments.is_empty() {
                        None
                    } else {
                        Some(serde_json::Value::Array(arguments.clone()))
                    };
                    if let Some(bridge) = &self.language_bridge {
                        if bridge.is_js_command(&command) {
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                let b = Arc::clone(bridge);
                                handle.spawn(async move {
                                    let _ = b.request_execute_command(&command, arguments).await;
                                });
                            }
                        } else {
                            self.execute_command_from_dispatch_with_args(&command, arg_val);
                            self.handle_builtin_command_effects(&command);
                        }
                    } else {
                        self.execute_command_from_dispatch_with_args(&command, arg_val);
                        self.handle_builtin_command_effects(&command);
                    }
                }
                ExplorerAction::Moved { from, to } => {
                    self.view.editor_area.rename_tab(&from, &to);
                    self.notify_did_rename_files(&[(from, to)]);
                    self.sync_focus_context_keys();
                }
                ExplorerAction::SelectTimelineCommit { file_path, commit } => {
                    self.open_timeline_commit_diff(&file_path, &commit);
                }
                ExplorerAction::ActivateEditor(uri) => {
                    self.activate_uri(&uri);
                    self.sync_focus_context_keys();
                }
                ExplorerAction::CloseEditor(uri) => {
                    if self.activate_uri(&uri) {
                        self.handle_builtin_command_effects("workbench.action.closeActiveEditor");
                    }
                }
                ExplorerAction::ShowViewMenu(pos) => self.view.open_explorer_view_menu(pos),
                ExplorerAction::CreateFile(path) | ExplorerAction::CreateFolder(path) => {
                    self.notify_did_create_files(&[path]);
                }
                ExplorerAction::Renamed { old_path, new_path } => {
                    self.notify_did_rename_files(&[(old_path, new_path)]);
                }
                ExplorerAction::Deleted(path) => {
                    self.notify_did_delete_files(&[path]);
                }
                ExplorerAction::OpenFile(_) | ExplorerAction::ToggleDir(_) => {}
            },
            WorkbenchAction::MergeEditor(act) => {
                if let MergeEditorAction::CompleteMerge { .. } = act {
                    self.complete_active_merge_editor();
                }
            }
            WorkbenchAction::HierarchyAction(act) => match act {
                HierarchyAction::NavigateTo { uri, range } => {
                    let loc = LspLocation {
                        uri,
                        range: LspRange::new(
                            LspPosition::new(range.start.line as u32, range.start.column as u32),
                            LspPosition::new(range.end.line as u32, range.end.column as u32),
                        ),
                    };
                    self.navigate_to_definition_locations(&[loc]);
                }
                HierarchyAction::SwitchMode(next_mode) => {
                    if let Some(bridge) = self.language_bridge.clone() {
                        let lang = self
                            .active_editor_uri_and_lang()
                            .map(|(_, l)| l)
                            .unwrap_or_else(|| "rust".to_string());
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            let queue = Arc::clone(&self.pending_lsp_results);
                            if next_mode.is_call() {
                                if let Some(root) = self.view.hierarchy_view.raw_call_root.clone() {
                                    handle.spawn(async move {
                                        if matches!(next_mode, HierarchyMode::CallOutgoing) {
                                            let outgoing = bridge
                                                .request_call_hierarchy_outgoing(&lang, &root)
                                                .await;
                                            queue.lock().push(PendingLspResult::CallHierarchy {
                                                mode: HierarchyMode::CallOutgoing,
                                                root: Some(root),
                                                incoming: Vec::new(),
                                                outgoing,
                                            });
                                        } else {
                                            let incoming = bridge
                                                .request_call_hierarchy_incoming(&lang, &root)
                                                .await;
                                            queue.lock().push(PendingLspResult::CallHierarchy {
                                                mode: HierarchyMode::CallIncoming,
                                                root: Some(root),
                                                incoming,
                                                outgoing: Vec::new(),
                                            });
                                        }
                                    });
                                }
                            } else if let Some(root) = self.view.hierarchy_view.raw_type_root.clone()
                            {
                                handle.spawn(async move {
                                    let relatives = if matches!(next_mode, HierarchyMode::TypeSubtypes) {
                                        bridge
                                            .request_type_hierarchy_subtypes(&lang, &root)
                                            .await
                                    } else {
                                        bridge
                                            .request_type_hierarchy_supertypes(&lang, &root)
                                            .await
                                    };
                                    queue.lock().push(PendingLspResult::TypeHierarchy {
                                        mode: next_mode,
                                        root: Some(root),
                                        relatives,
                                    });
                                });
                            }
                        }
                    }
                }
            },
            WorkbenchAction::RefactorPreviewAction(act) => match act {
                RefactorPreviewAction::ApplySelected => {
                    if let Some(filtered) = self.view.refactor_preview.filtered_workspace_edit() {
                        let title = self.view.refactor_preview.title.clone();
                        self.view.refactor_preview.close();
                        self.apply_workspace_edit_with_undo(title, &filtered);
                    } else {
                        self.view.refactor_preview.close();
                    }
                }
                RefactorPreviewAction::Cancel => {
                    self.view.refactor_preview.close();
                }
            },
            WorkbenchAction::TrustAction(act) => match act {
                TrustManagerAction::GrantWorkspace => {
                    let _ = self.grant_workspace_trust();
                }
                TrustManagerAction::RevokeWorkspace => {
                    let _ = self.revoke_workspace_trust();
                }
                TrustManagerAction::AddFolder(_) | TrustManagerAction::RemoveFolder(_) => {
                    self.sync_workspace_trust();
                }
            },
            WorkbenchAction::DismissTrustBanner => {
                self.dismiss_trust_banner();
            }
        }
    }

    fn handle_extensions_action(&mut self, action: &ExtensionsViewAction) {
        match action {
            ExtensionsViewAction::Install {
                namespace,
                name,
                version,
            } => {
                let id = ExtensionInstaller::extension_id(namespace, name);
                if self.background_marketplace || self.view.extensions_view.installer.is_none() {
                    self.request_extension_install(namespace, name, version.as_deref(), false);
                } else {
                    self.register_extension_contributions_by_id(&id);
                    if let Some(inst) = &self.view.extensions_view.installer {
                        if let Some(loaded) = inst
                            .list_installed()
                            .into_iter()
                            .find(|e| e.id().eq_ignore_ascii_case(&id))
                        {
                            self.pending_installed_extensions.push(loaded);
                        }
                    }
                    self.sync_open_extension_detail_state(&id);
                }
            }
            ExtensionsViewAction::Enable { id } => {
                self.register_extension_contributions_by_id(id);
                self.sync_open_extension_detail_state(id);
            }
            ExtensionsViewAction::Disable { id } | ExtensionsViewAction::Uninstall { id } => {
                self.extension_disposables.remove(&id.to_ascii_lowercase());
                self.queue_extension_deactivation(id.clone());
                self.sync_open_extension_detail_state(id);
            }
            ExtensionsViewAction::OpenDetail(id) | ExtensionsViewAction::SelectExtension(id) => {
                self.open_extension_detail_tab(id, None, None);
            }
            ExtensionsViewAction::InstallVsix => {
                self.handle_builtin_command_effects("workbench.extensions.action.installVSIX");
            }
            ExtensionsViewAction::TogglePreRelease(id) => {
                let next = !self
                    .view
                    .extensions_view
                    .pre_release_ids
                    .contains(&id.to_ascii_lowercase());
                self.view.extensions_view.mark_pre_release(id, next);
            }
            ExtensionsViewAction::UpdateExtension(id) => {
                if let Some((ns, name)) = id.split_once('.') {
                    let ver = self
                        .view
                        .extensions_view
                        .available_updates
                        .get(&id.to_ascii_lowercase())
                        .cloned();
                    self.request_extension_install(ns, name, ver.as_deref(), false);
                } else {
                    self.view.extensions_view.mark_installing(id, false);
                    self.view.extensions_view.status_message =
                        Some(format!("Invalid extension identifier: {}", id));
                    self.sync_open_extension_detail_state(id);
                }
            }
            ExtensionsViewAction::InstallRecommended(id) => {
                if let Some((ns, name)) = id.split_once('.') {
                    self.request_extension_install(ns, name, None, false);
                }
            }
            ExtensionsViewAction::ExecuteSearch(query) => {
                self.request_marketplace_search(query);
            }
            ExtensionsViewAction::Refresh => {
                self.view.extensions_view.refresh_installed();
                self.hydrate_installed_extension_icons();
                self.marketplace_jobs.clear_attempted_icon_fetches();
                if self.background_marketplace {
                    let q = self.view.extensions_view.search_query.clone();
                    self.request_marketplace_search(&q);
                }
            }
            ExtensionsViewAction::CheckForUpdates => {
                self.request_extension_update_check();
            }
            ExtensionsViewAction::Search(_) => {}
        }
    }

    fn register_extension_contributions_by_id(&mut self, id: &str) {
        let Some(installer) = self.view.extensions_view.installer.clone() else {
            return;
        };
        if !installer.is_enabled(id) {
            return;
        }
        let installed = installer.list_installed();
        if let Some(ext) = installed.into_iter().find(|ext| {
            ExtensionInstaller::extension_id(&ext.manifest.publisher, &ext.manifest.name)
                .eq_ignore_ascii_case(id)
        }) {
            self.extension_disposables.remove(&id.to_ascii_lowercase());
            // Pass `None` for theme_service so hot-installing a theme extension NEVER
            // overwrites the user's currently active color theme! Themes, grammars, keybindings,
            // configuration, and all other contributions are registered via
            // `apply_loaded_extension_contributions` below.
            if let Ok((_, store)) = installer.register_contributions(
                &ext,
                &self.commands,
                None,
                |_lang, _path| Ok(()),
            ) {
                self.extension_disposables
                    .insert(id.to_ascii_lowercase(), store);
            }
            self.apply_loaded_extension_contributions(&ext);
        }
    }

    pub fn handle_builtin_command_effects(&mut self, command_id: &str) {
        self.sync_terminal_pty_mode();
        if self.handle_terminal_wiring_command(command_id)
            || self.handle_testing_wiring_command(command_id)
            || self.handle_webview_wiring_command(command_id)
            || self.handle_menu_command(command_id)
        {
            return;
        }
        match command_id {
            "workbench.action.toggleSidebar" | "workbench.action.toggleSidebarVisibility" => {
                self.view.toggle_sidebar();
            }
            "workbench.action.togglePanel" => {
                self.view.toggle_panel();
            }
            "workbench.action.terminal.toggleTerminal" => {
                if self.view.layout.panel_visible
                    && self.view.layout.active_panel_tab == "terminal"
                {
                    self.view.layout.mutate(|l| l.panel_visible = false);
                    if self.view.focused_region == FocusedRegion::Panel {
                        self.view.focused_region = FocusedRegion::Editor;
                    }
                    self.view.last_action = Some(WorkbenchAction::PanelToggled(false));
                } else {
                    let default_cwd = self
                        .view
                        .workspace
                        .folders()
                        .first()
                        .map(|f| f.path.clone());
                    self.view.layout.set_panel_tab("terminal");
                    self.view.terminal_panel.ensure_default_terminal(default_cwd);
                    self.view.terminal_panel.is_focused = true;
                    self.view.focused_region = FocusedRegion::Panel;
                    self.view.last_action = Some(WorkbenchAction::PanelToggled(true));
                }
            }
            "workbench.action.terminal.focus" => {
                let default_cwd = self
                    .view
                    .workspace
                    .folders()
                    .first()
                    .map(|f| f.path.clone());
                self.view.layout.set_panel_tab("terminal");
                self.view.terminal_panel.ensure_default_terminal(default_cwd);
                self.view.terminal_panel.is_focused = true;
                self.view.focused_region = FocusedRegion::Panel;
            }
            "workbench.action.terminal.new" => {
                let default_cwd = self
                    .view
                    .workspace
                    .folders()
                    .first()
                    .map(|f| f.path.clone());
                self.view.layout.set_panel_tab("terminal");
                self.view
                    .terminal_panel
                    .create_terminal(Some("sh"), None, default_cwd);
                self.view.focused_region = FocusedRegion::Panel;
            }
            "workbench.action.terminal.split" => {
                self.view.layout.set_panel_tab("terminal");
                self.view.terminal_panel.split_active_terminal();
                self.view.focused_region = FocusedRegion::Panel;
            }
            "workbench.action.terminal.kill" => {
                self.view.terminal_panel.kill_active_terminal();
                if !self.view.terminal_panel.has_active_terminal() {
                    self.view.layout.mutate(|l| l.panel_visible = false);
                    if self.view.focused_region == FocusedRegion::Panel {
                        self.view.focused_region = FocusedRegion::Editor;
                    }
                }
            }
            "workbench.action.output.toggleOutput" => {
                if self.view.layout.panel_visible && self.view.layout.active_panel_tab == "output" {
                    self.view.layout.mutate(|l| l.panel_visible = false);
                    if self.view.focused_region == FocusedRegion::Panel {
                        self.view.focused_region = FocusedRegion::Editor;
                    }
                    self.view.last_action = Some(WorkbenchAction::PanelToggled(false));
                } else {
                    self.view.layout.set_panel_tab("output");
                    self.view.focused_region = FocusedRegion::Panel;
                    self.view.last_action = Some(WorkbenchAction::PanelToggled(true));
                }
            }
            "workbench.action.output.clearOutput" => {
                self.sync_output_channels();
                if let Some(id) = self.view.output_panel.clear_active() {
                    if let Some(bridge) = &self.language_bridge {
                        if bridge.output_manager.clear(&id).is_ok() {
                            let _ = bridge.output_manager.take_pending_events();
                            self.synced_output_revision = bridge.output_manager.revision();
                        }
                    }
                }
            }
            "workbench.action.problems.focus" => {
                self.view.layout.mutate(|l| {
                    l.panel_visible = true;
                    l.set_panel_tab("problems");
                });
                self.view.focused_region = FocusedRegion::Panel;
            }
            "workbench.action.showCommands" => {
                self.open_command_palette();
            }
            "workbench.action.quickOpen" => {
                self.open_quick_open_files();
            }
            "workbench.action.showAllSymbols" => {
                self.open_quick_open_symbols();
            }
            "workbench.action.gotoLine" => {
                self.open_goto_line();
            }
            "workbench.action.gotoSymbol" => {
                self.open_goto_symbol();
            }
            "actions.find" => {
                self.view.focused_region = FocusedRegion::Editor;
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.open_find();
                }
                self.sync_focus_context_keys();
            }
            "editor.action.startFindReplaceAction" => {
                self.view.focused_region = FocusedRegion::Editor;
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.open_replace();
                }
                self.sync_focus_context_keys();
            }
            "workbench.action.findInFiles" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "search".to_string();
                    l.sidebar_visible = true;
                });
                self.view.activity_bar.set_active_index(1);
                self.view.search_view.is_replace_expanded = false;
                self.view.search_view.focused_input = SearchInputFocus::Query;
                self.view.search_view.select_all_in_focused_input();
                self.view.focused_region = crate::workbench_view::FocusedRegion::Sidebar;
            }
            "workbench.action.replaceInFiles" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "search".to_string();
                    l.sidebar_visible = true;
                });
                self.view.activity_bar.set_active_index(1);
                self.view.search_view.is_replace_expanded = true;
                self.view.search_view.focused_input = if self.view.search_view.query.query.is_empty()
                {
                    SearchInputFocus::Query
                } else {
                    SearchInputFocus::Replace
                };
                self.view.search_view.select_all_in_focused_input();
                self.view.focused_region = crate::workbench_view::FocusedRegion::Sidebar;
            }
            "workbench.view.explorer" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "workbench.view.explorer".to_string();
                    l.sidebar_visible = true;
                });
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.activity_bar.set_active_index(0);
            }
            "workbench.view.search" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "search".to_string();
                    l.sidebar_visible = true;
                });
                self.view.search_view.focused_input = SearchInputFocus::Query;
                self.view.search_view.select_all_in_focused_input();
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.activity_bar.set_active_index(1);
            }
            "workbench.view.scm" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "scm".to_string();
                    l.sidebar_visible = true;
                });
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.activity_bar.set_active_index(2);
                self.request_scm_refresh();
            }
            "workbench.view.debug" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "debug".to_string();
                    l.sidebar_visible = true;
                });
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.activity_bar.set_active_index(3);
            }
            "workbench.view.extensions" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "extensions".to_string();
                    l.sidebar_visible = true;
                });
                self.view.focused_region = crate::workbench_view::FocusedRegion::Sidebar;
                self.view.activity_bar.set_active_index(4);
                self.view.extensions_view.focus_search(true);
            }
            "workbench.extensions.action.showInstalledExtensions" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "extensions".to_string();
                    l.sidebar_visible = true;
                });
                self.view.focused_region = crate::workbench_view::FocusedRegion::Sidebar;
                self.view.activity_bar.set_active_index(4);
                self.view.extensions_view.apply_search_query("");
                self.view.extensions_view.installed_collapsed = false;
                self.view.extensions_view.refresh_installed();
            }
            "workbench.view.testing" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "workbench.view.testing".to_string();
                    l.sidebar_visible = true;
                });
                self.queue_activation_event("onView:workbench.view.testing");
                self.view.focused_region = FocusedRegion::Sidebar;
                if self.view.activity_bar.model.items.len() > 5 {
                    self.view.activity_bar.set_active_index(5);
                }
            }
            "workbench.action.accounts" => {
                self.show_accounts_quick_pick();
            }
            "workbench.action.files.openFile" | "workbench.action.openFile" => {
                self.open_file_dialog();
            }
            "workbench.action.files.openFolder" | "workbench.action.openFolder" => {
                self.open_folder_dialog();
            }
            "workbench.action.files.save" => {
                self.save_active_file();
            }
            "workbench.action.files.saveAs" | "workbench.action.saveAs" => {
                self.save_active_file_as();
            }
            "workbench.action.files.newUntitledFile" => {
                self.new_untitled_file();
            }
            "workbench.action.files.revert" => {
                self.revert_active_file();
            }
            "workbench.action.openSettings" => {
                self.open_settings();
            }
            "workbench.trust.manage" => {
                self.open_trust_manager();
            }
            "workbench.trust.grant" => {
                let _ = self.grant_workspace_trust();
            }
            "workbench.trust.learnMore" => {
                let _ = self.open_external_url("https://aka.ms/vscode-workspace-trust");
            }
            "workbench.action.importVSCodeSettings" => {
                self.pending_migration_requests.push("prompt".to_string());
            }
            "editor.action.toggleWordWrap" => {
                let wrapped = self
                    .config
                    .get::<String>("editor.wordWrap")
                    .is_some_and(|mode| mode != "off");
                let next = if wrapped { "off" } else { "on" };
                let _ = self.config.update(
                    "editor.wordWrap",
                    serde_json::json!(next),
                    rustcode_platform::configuration::ConfigurationTarget::User,
                );
                self.sync_configuration();
            }
            "editor.action.toggleMinimap" => {
                let enabled = self
                    .config
                    .get::<bool>("editor.minimap.enabled")
                    .unwrap_or(true);
                let _ = self.config.update(
                    "editor.minimap.enabled",
                    serde_json::json!(!enabled),
                    rustcode_platform::configuration::ConfigurationTarget::User,
                );
                self.sync_configuration();
            }
            "workbench.action.closeAllEditors" => self.close_all_editors(),
            "update.checkForUpdate" | "update.restartToUpdate" | "update.showReleaseNotes" => {
                self.pending_update_requests.push(command_id.to_string());
            }
            "workbench.trust.revoke" => {
                let _ = self.revoke_workspace_trust();
            }
            "workbench.action.files.newUntitledNotebook" => {
                self.new_untitled_notebook();
            }
            "notebook.cell.execute" => {
                if let Some(nb) = self.view.editor_area.active_notebook_mut() {
                    nb.execute_active_cell();
                }
                self.view.editor_area.sync_dirty_states();
            }
            "notebook.execute" => {
                if let Some(nb) = self.view.editor_area.active_notebook_mut() {
                    nb.execute_all_cells();
                }
                self.view.editor_area.sync_dirty_states();
            }
            "workbench.action.closeActiveEditor" => {
                if self.active_tab_context_target.is_some() {
                    if let Some(target) = self.context_tab_pair() {
                        self.close_editor_at_target(Some(target));
                    }
                } else {
                    self.close_active_editor_or_empty_group();
                }
                self.sync_live_context_keys();
            }
            "workbench.action.splitEditor" => {
                if self.active_context_menu_location.as_deref() == Some("explorer/context") {
                    if let Some(path) = self
                        .active_context_path
                        .clone()
                        .or_else(|| self.view.explorer.model.selected_path.clone())
                        .filter(|p| p.is_file())
                    {
                        self.view.editor_area.split_right();
                        self.open_path(&path, false);
                        self.view.focused_region = FocusedRegion::Editor;
                        self.view
                            .editor_area
                            .sync_breadcrumbs(Some(&self.view.workspace));
                        self.wire_clipboard_on_open_editors();
                        return;
                    }
                }
                self.split_target_or_active_in_direction(crate::editor_area::GroupDirection::Right);
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
            }
            "workbench.action.splitEditorDown" => {
                self.split_target_or_active_in_direction(crate::editor_area::GroupDirection::Down);
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
            }
            "workbench.action.focusPreviousGroup" => {
                self.view.editor_area.focus_previous_group();
                self.view.focused_region = FocusedRegion::Editor;
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
            }
            "workbench.action.focusNextGroup" => {
                self.view.editor_area.focus_next_group();
                self.view.focused_region = FocusedRegion::Editor;
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
            }
            "workbench.action.focusFirstEditorGroup" => {
                self.view.editor_area.focus_first_editor_group();
                self.view.focused_region = FocusedRegion::Editor;
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
            }
            "workbench.action.focusSecondEditorGroup" => {
                // VS Code creates the second group when there is only one.
                self.focus_editor_group_at(1);
                self.view
                    .editor_area
                    .sync_breadcrumbs(Some(&self.view.workspace));
            }
            "workbench.action.closeEditorsInGroup" => {
                let group_id = self.active_tab_context_target.as_ref().map(|t| t.group_id);
                self.close_all_editors_in_group(group_id);
            }
            "undo" | "editor.action.undo" => {
                let before = self.active_editor_buffer_stamp();
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.undo();
                }
                if let (Some((bp, br)), Some((ap, ar))) =
                    (before, self.active_editor_buffer_stamp())
                {
                    if bp == ap && ar != br {
                        self.record_active_edit_location_fast();
                    }
                }
                self.view.editor_area.sync_dirty_states();
                self.sync_document_lifecycle();
            }
            "redo" | "editor.action.redo" => {
                let before = self.active_editor_buffer_stamp();
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.redo();
                }
                if let (Some((bp, br)), Some((ap, ar))) =
                    (before, self.active_editor_buffer_stamp())
                {
                    if bp == ap && ar != br {
                        self.record_active_edit_location_fast();
                    }
                }
                self.view.editor_area.sync_dirty_states();
                self.sync_document_lifecycle();
            }
            "editor.action.triggerSuggest" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.trigger_suggest(None);
                }
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_completions_at(pos, None);
                }
            }
            "editor.action.commentLine" => {
                let before = self.active_editor_buffer_stamp();
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.toggle_line_comment();
                }
                if let (Some((bp, br)), Some((ap, ar))) =
                    (before, self.active_editor_buffer_stamp())
                {
                    if bp == ap && ar != br {
                        self.record_active_edit_location_fast();
                    }
                }
                self.view.editor_area.sync_dirty_states();
                self.sync_document_lifecycle();
            }
            "editor.action.revealDefinition" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_go_to_definition_at(pos);
                }
            }
            "editor.action.insertCursorAbove" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.insert_cursor_above();
                }
            }
            "editor.action.insertCursorBelow" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.insert_cursor_below();
                }
            }
            "editor.action.addSelectionToNextFindMatch" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.add_selection_to_next_find_match();
                }
            }
            "editor.fold" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.fold_at_cursor();
                }
            }
            "editor.unfold" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.unfold_at_cursor();
                }
            }
            "editor.foldAll" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.fold_all();
                }
            }
            "editor.unfoldAll" => {
                if let Some(editor) = self.view.editor_area.active_editor_mut() {
                    editor.unfold_all();
                }
            }
            "editor.action.formatDocument" => {
                self.trigger_format_active_document(false);
            }
            "editor.action.quickFix" => {
                self.trigger_quick_fixes();
            }
            "editor.action.triggerParameterHints" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_signature_help_at(pos);
                }
            }
            "editor.action.referenceSearch.trigger" | "editor.action.goToReferences" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_references_at(pos);
                }
            }
            "editor.action.peekDefinition" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_peek_definition_at(pos);
                }
            }
            "editor.action.goToImplementation" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_implementation_at(pos);
                }
            }
            "editor.action.goToTypeDefinition" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_type_definition_at(pos);
                }
            }
            "editor.action.rename" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_prepare_rename_at(pos);
                }
            }
            "editor.action.showCallHierarchy" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_call_hierarchy_at(pos, HierarchyMode::CallIncoming);
                }
            }
            "editor.action.showTypeHierarchy" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.primary_position())
                {
                    self.trigger_type_hierarchy_at(pos, HierarchyMode::TypeSupertypes);
                }
            }
            "workbench.action.undoWorkspaceEdit" => {
                self.undo_last_workspace_edit();
            }
            "workbench.action.toggleAuxiliaryBar" => {
                self.view.layout.toggle_secondary_sidebar();
                self.view.last_action = Some(WorkbenchAction::SecondarySidebarToggled(
                    self.view.layout.secondary_sidebar_visible,
                ));
            }
            "workbench.action.positionPanelBottom" => {
                self.view
                    .layout
                    .set_panel_position(crate::layout::PanelPosition::Bottom);
            }
            "workbench.action.positionPanelLeft" => {
                self.view
                    .layout
                    .set_panel_position(crate::layout::PanelPosition::Left);
            }
            "workbench.action.positionPanelRight" => {
                self.view
                    .layout
                    .set_panel_position(crate::layout::PanelPosition::Right);
            }
            "workbench.action.toggleZenMode" => {
                self.toggle_zen_mode();
            }
            "workbench.action.zoomIn" => {
                self.view.layout.zoom_in();
            }
            "workbench.action.zoomOut" => {
                self.view.layout.zoom_out();
            }
            "workbench.action.zoomReset" => {
                self.view.layout.zoom_reset();
            }
            "workbench.action.toggleMenuBar" => {
                self.view.layout.toggle_title_bar();
            }
            "workbench.action.toggleFullScreen" => {
                self.pending_window_fullscreen_toggle_request = true;
                self.is_fullscreen = !self.is_fullscreen;
            }
            "workbench.action.quit" => {
                self.pending_quit_request = true;
            }
            "workbench.action.newWindow" => {
                self.pending_new_window_request = true;
            }
            "workbench.action.closeOtherEditors" => {
                let target = self.context_tab_pair();
                if self.active_tab_context_target.is_some() && target.is_none() {
                    return;
                }
                self.close_other_editors_in_group(target);
            }
            "explorer.view.toggleOpenEditors" => {
                self.view.explorer.show_open_editors = !self.view.explorer.show_open_editors;
            }
            "explorer.view.toggleFolders" => {
                self.view.explorer.show_folders = !self.view.explorer.show_folders;
            }
            "explorer.view.toggleTimeline" => {
                self.view.explorer.show_timeline = !self.view.explorer.show_timeline;
            }
            "explorer.newFile" => {
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.explorer.start_new_file();
            }
            "explorer.newFolder" => {
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.explorer.start_new_folder();
            }
            "explorer.rename" | "renameFile" => {
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.explorer.start_rename();
            }
            "explorer.delete" | "deleteFile" => {
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.explorer.start_delete();
            }
            "filesExplorer.cut" | "filesExplorer.copy" => {
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view
                    .explorer
                    .copy_selected(command_id == "filesExplorer.cut");
            }
            "filesExplorer.paste" => {
                self.view.focused_region = FocusedRegion::Sidebar;
                self.view.explorer.paste_entry();
            }
            "openInTerminal" => {
                let cwd = self.view.explorer.resolve_target_dir();
                self.view.layout.mutate(|l| {
                    l.panel_visible = true;
                    l.set_panel_tab("terminal");
                });
                self.view.terminal_panel.create_terminal(None, None, cwd);
                self.view.focused_region = FocusedRegion::Panel;
            }
            "explorer.openWith" => {
                self.show_open_with_picker();
            }
            "files.openTimeline" => {
                self.open_timeline_for_explorer_file();
            }
            "selectForCompare" => {
                self.view.explorer.compare_source = self
                    .active_context_path
                    .clone()
                    .or_else(|| self.view.explorer.model.selected_path.clone())
                    .filter(|p| p.is_file());
            }
            "compareFiles" => {
                let target = self
                    .active_context_path
                    .clone()
                    .or_else(|| self.view.explorer.model.selected_path.clone());
                if let (Some(left), Some(right)) = (self.view.explorer.compare_source.clone(), target) {
                    self.compare_files(&left, &right);
                }
            }
            cmd if cmd.starts_with("quickfix:") || cmd.starts_with("codeaction:") => {
                if let Some(idx_str) = cmd.strip_prefix("quickfix:").or_else(|| cmd.strip_prefix("codeaction:")) {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.apply_code_action_by_index(idx);
                    }
                }
            }
            "workbench.extensions.action.installVSIX" => {
                let path = self.file_dialog_backend.pick_open_file(&FileDialogOptions {
                    title: Some("Install from VSIX".to_string()),
                    filters: vec![("VSIX Packages".to_string(), vec!["vsix".to_string()])],
                    ..Default::default()
                });
                if let Some(vsix_path) = path {
                    if let Some(installer) = self.view.extensions_view.installer.clone() {
                        match installer.install_from_vsix_file(&vsix_path) {
                            Ok(loaded) => {
                                let ext_id = loaded.id();
                                self.view.extensions_view.refresh_installed();
                                self.view.extensions_view.status_message =
                                    Some(format!("Installed VSIX {}", ext_id));
                                self.register_extension_contributions_by_id(&ext_id);
                                self.pending_installed_extensions.push(loaded);
                                self.sync_open_extension_detail_state(&ext_id);
                            }
                            Err(e) => {
                                self.view.extensions_view.status_message =
                                    Some(format!("VSIX install failed: {}", e));
                            }
                        }
                    }
                }
            }
            "workbench.extensions.action.showRecommendedExtensions" => {
                self.view.layout.mutate(|l| {
                    l.active_sidebar_view = "extensions".to_string();
                    l.sidebar_visible = true;
                });
                self.view.focused_region = FocusedRegion::Sidebar;
                if let Some(first_ws) = self.view.workspace.folders().first() {
                    if let Ok(recs) =
                        WorkspaceExtensionsRecommendations::load_from_workspace(&first_ws.path)
                    {
                        self.view
                            .extensions_view
                            .set_recommended_extensions(recs.recommendations.clone());
                        if let Some(first_rec) = recs.recommendations.first() {
                            self.view.extensions_view.apply_search_query(first_rec);
                        }
                    }
                }
            }
            "workbench.extensions.action.checkForUpdates" => {
                self.request_extension_update_check();
            }
            "workbench.action.showRuntimeExtensions" => {
                let report = if let Some(bridge) = &self.language_bridge {
                    bridge.profiler.format_running_extensions_report()
                } else {
                    "Extension host bridge not attached.".to_string()
                };
                self.open_file("rustcode://running-extensions", "Running Extensions", &report, false);
            }
            "workbench.action.restartExtensionHost" => {
                self.pending_ext_host_restart_request = true;
            }
            "workbench.profiles.actions.exportProfile" => {
                let active_id = self.profile_manager.active_profile_id().to_string();
                let ext_entries: Vec<rustcode_platform::profiles::ProfileExtensionEntry> = self
                    .view
                    .extensions_view
                    .installed
                    .iter()
                    .map(|e| rustcode_platform::profiles::ProfileExtensionEntry {
                        id: e.id.clone(),
                        version: Some(e.version.clone()),
                        enabled: e.enabled,
                    })
                    .collect();
                self.profile_manager.capture_current_into_active(
                    &self.config,
                    Some(&self.keybindings),
                    ext_entries,
                    Default::default(),
                );
                if let Ok(exported) = self.profile_manager.export_code_profile(&active_id) {
                    self.open_file(
                        &format!("rustcode://profile/{}.code-profile", active_id),
                        &format!("{}.code-profile", active_id),
                        &exported,
                        false,
                    );
                }
            }
            "workbench.action.remote.showMenu"
            | "remote-wsl.connect"
            | "remote-wsl.connectUsingDistro"
            | "remote-wsl.reopenFolderInWsl"
            | "remote-ssh.connectToHost"
            | "remote-ssh.respondAuthPrompt"
            | "remote-containers.reopenInContainer"
            | "remote-containers.rebuildContainer"
            | "remote-containers.rebuildContainerWithoutCache"
            | "remote-containers.openCompose"
            | "remote-containers.attachToRunningContainer"
            | "workbench.action.remote.connectToTunnel"
            | "remote.extensions.installRemote"
            | "workbench.action.remote.close"
            | "remote.tunnel.forwardCommandPalette"
            | "~remote.forwardedPorts.focus" => {
                self.handle_remote_command(command_id);
            }
            "workbench.action.tasks.runTask"
            | "workbench.action.tasks.build"
            | "workbench.action.tasks.test"
            | "workbench.action.tasks.terminate"
            | "workbench.action.tasks.restartTask"
            | "workbench.action.tasks.reRunTask"
            | "workbench.action.tasks.configureTaskRunner"
            | "workbench.action.tasks.configureDefaultBuildTask" => {
                self.handle_task_command(command_id);
            }
            "git.init"
            | "git.refresh"
            | "git.checkout"
            | "git.branch"
            | "git.deleteBranch"
            | "git.createTag"
            | "git.deleteTag"
            | "git.stash"
            | "git.stashIncludeUntracked"
            | "git.stashPop"
            | "git.stashApply"
            | "git.stashDrop"
            | "git.toggleInlineBlame" => {
                self.handle_git_command(command_id);
            }
            "merge-conflict.accept.current"
            | "merge-conflict.accept.incoming"
            | "merge-conflict.accept.both"
            | "merge-conflict.accept.all-current"
            | "merge-conflict.accept.all-incoming"
            | "merge-conflict.next"
            | "merge-conflict.previous"
            | "merge-conflict.compare"
            | "merge.openMergeEditor"
            | "mergeEditor.acceptMerge" => {
                self.handle_merge_command(command_id, None);
            }
            "editor.action.accessibilityHelp" => {
                let help = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.accessibility_help_text())
                    .unwrap_or_else(|| {
                        "RustCode Accessibility Help: Alt+F1 opens this help. Ctrl+Shift+P opens Command Palette, Ctrl+B toggles Sidebar, Ctrl+J toggles Panel.".to_string()
                    });
                self.view.announce_live(help.clone());
                self.view
                    .notifications
                    .push_builtin_info("builtin:accessibilityHelp", &help, &[]);
            }
            "editor.action.accessibleView" => {
                self.open_accessible_view();
            }
            "editor.action.accessibleViewNext" => {
                if self.accessible_view.show_next_item() {
                    if let Some(summary) = self.accessible_view.screen_reader_summary() {
                        self.view.announce_live(summary);
                    }
                }
            }
            "editor.action.accessibleViewPrevious" => {
                if self.accessible_view.show_previous_item() {
                    if let Some(summary) = self.accessible_view.screen_reader_summary() {
                        self.view.announce_live(summary);
                    }
                }
            }
            "editor.action.accessibleViewClose" => {
                let _ = self.accessible_view.close();
                self.context_keys.set_bool("accessibleViewIsShown", false);
            }
            "workbench.action.installCommandLine" => {
                if let Ok(exe) = std::env::current_exe() {
                    let cfg = rustcode_platform::os_ux::MacOsPathInstallConfig::new(exe);
                    match rustcode_platform::os_ux::install_macos_cli_in_path(&cfg) {
                        Ok(link) => {
                            self.view.notifications.push_builtin_info(
                                "builtin:installCli",
                                &format!("Shell command 'rustcode' installed at '{}'.", link.display()),
                                &[],
                            );
                        }
                        Err(err) => {
                            self.view.notifications.push_builtin_info(
                                "builtin:installCli",
                                &format!("Could not install 'rustcode' command: {err}"),
                                &[],
                            );
                        }
                    }
                }
            }
            "workbench.action.uninstallCommandLine" => {
                if let Ok(exe) = std::env::current_exe() {
                    let cfg = rustcode_platform::os_ux::MacOsPathInstallConfig::new(exe);
                    match rustcode_platform::os_ux::uninstall_macos_cli_from_path(&cfg) {
                        Ok(true) => {
                            self.view.notifications.push_builtin_info(
                                "builtin:uninstallCli",
                                "Shell command 'rustcode' uninstalled from PATH.",
                                &[],
                            );
                        }
                        Ok(false) => {
                            self.view.notifications.push_builtin_info(
                                "builtin:uninstallCli",
                                "Shell command 'rustcode' is not currently installed in PATH.",
                                &[],
                            );
                        }
                        Err(err) => {
                            self.view.notifications.push_builtin_info(
                                "builtin:uninstallCli",
                                &format!("Could not uninstall 'rustcode' command: {err}"),
                                &[],
                            );
                        }
                    }
                }
            }
            "workbench.action.toggleHighContrast" => {
                if let Ok(new_theme_name) = self.theme.toggle_high_contrast(&self.config) {
                    let active_theme = self.theme.resolved_theme_for_config(&self.config);
                    self.view.editor_area.set_theme_on_all_views(&active_theme);
                    self.last_synced_theme_key = Some(self.current_theme_sync_key());
                    self.view
                        .announce_live(format!("Color theme switched to {}", new_theme_name));
                }
            }
            "workbench.action.configureLocale" => {
                let current_loc = self.localizer.locale();
                let items: Vec<serde_json::Value> = self
                    .localizer
                    .available_language_packs()
                    .into_iter()
                    .map(|pack| {
                        let detail = if pack.language_id == current_loc {
                            format!("{} (current)", pack.language_name)
                        } else {
                            pack.language_name.clone()
                        };
                        serde_json::json!({
                            "label": pack.localized_language_name,
                            "description": pack.language_id,
                            "detail": detail,
                            "languageId": pack.language_id,
                        })
                    })
                    .collect();
                self.view.prompt_overlay.open_builtin_quick_pick(
                    "builtin:configureLocale",
                    Some(
                        self.localizer
                            .t("configureLocale.title", "Configure Display Language"),
                    ),
                    Some(self.localizer.t(
                        "configureLocale.placeholder",
                        "Select Display Language (requires restart)",
                    )),
                    items,
                );
                self.sync_focus_context_keys();
            }
            _ => {
                self.handle_workbench_command(command_id);
            }
        }
    }

    fn format_command_palette_label(cmd_id: &str) -> String {
        if let Some(title) = commands::command_title(cmd_id) {
            return title.to_string();
        }
        match cmd_id {
            "workbench.action.tasks.runTask" => "Tasks: Run Task".to_string(),
            "workbench.action.tasks.build" => "Tasks: Run Build Task".to_string(),
            "workbench.action.tasks.test" => "Tasks: Run Test Task".to_string(),
            "workbench.action.tasks.terminate" => "Tasks: Terminate Task".to_string(),
            "workbench.action.tasks.restartTask" => "Tasks: Restart Running Task".to_string(),
            "workbench.action.tasks.reRunTask" => "Tasks: Rerun Last Task".to_string(),
            "workbench.action.tasks.configureTaskRunner" => "Tasks: Configure Task".to_string(),
            "workbench.action.tasks.configureDefaultBuildTask" => {
                "Tasks: Configure Default Build Task".to_string()
            }
            "git.init" => "Git: Initialize Repository".to_string(),
            "git.refresh" => "Git: Refresh".to_string(),
            "git.checkout" => "Git: Checkout to...".to_string(),
            "git.branch" => "Git: Create Branch...".to_string(),
            "git.deleteBranch" => "Git: Delete Branch...".to_string(),
            "git.createTag" => "Git: Create Tag".to_string(),
            "git.deleteTag" => "Git: Delete Tag".to_string(),
            "git.stash" => "Git: Stash".to_string(),
            "git.stashIncludeUntracked" => "Git: Stash (Include Untracked)".to_string(),
            "git.stashPop" => "Git: Pop Stash...".to_string(),
            "git.stashApply" => "Git: Apply Stash...".to_string(),
            "git.stashDrop" => "Git: Drop Stash...".to_string(),
            "git.toggleInlineBlame" => "Git: Toggle Current Line Blame".to_string(),
            "merge-conflict.accept.current" => "Merge Conflict: Accept Current".to_string(),
            "merge-conflict.accept.incoming" => "Merge Conflict: Accept Incoming".to_string(),
            "merge-conflict.accept.both" => "Merge Conflict: Accept Both".to_string(),
            "merge-conflict.accept.all-current" => "Merge Conflict: Accept All Current".to_string(),
            "merge-conflict.accept.all-incoming" => "Merge Conflict: Accept All Incoming".to_string(),
            "merge-conflict.next" => "Merge Conflict: Next Conflict".to_string(),
            "merge-conflict.previous" => "Merge Conflict: Previous Conflict".to_string(),
            "merge-conflict.compare" => "Merge Conflict: Compare Current Conflict".to_string(),
            "merge.openMergeEditor" => "Merge: Open Merge Editor".to_string(),
            "mergeEditor.acceptMerge" => "Merge Editor: Complete Merge".to_string(),
            "workbench.view.extensions" => "View: Show Extensions".to_string(),
            "workbench.extensions.action.showInstalledExtensions" => {
                "Extensions: Show Installed".to_string()
            }
            "workbench.extensions.action.installVSIX" => {
                "Extensions: Install from VSIX...".to_string()
            }
            "workbench.extensions.action.checkForUpdates" => {
                "Check for Updates (Extensions)".to_string()
            }
            "workbench.extensions.action.showRecommendedExtensions" => {
                "Extensions: Show Recommendations".to_string()
            }
            "workbench.action.showRuntimeExtensions" => {
                "Developer: Show Running Extensions".to_string()
            }
            "workbench.action.restartExtensionHost" => {
                "Developer: Restart Extension Host".to_string()
            }
            "workbench.profiles.actions.exportProfile" => {
                "Profiles: Export Profile".to_string()
            }
            "workbench.profiles.actions.switchProfile" => {
                "Profiles: Switch Profile".to_string()
            }
            "editor.action.startFindReplaceAction" => "Find and Replace".to_string(),
            "editor.action.accessibilityHelp" => "Show Accessibility Help".to_string(),
            "editor.action.accessibleView" => "Open Accessible View".to_string(),
            "editor.action.accessibleViewNext" => "Accessible View: Show Next".to_string(),
            "editor.action.accessibleViewPrevious" => "Accessible View: Show Previous".to_string(),
            "editor.action.accessibleViewClose" => "Accessible View: Close".to_string(),
            "workbench.action.installCommandLine" => {
                "Shell Command: Install 'rustcode' command in PATH".to_string()
            }
            "workbench.action.uninstallCommandLine" => {
                "Shell Command: Uninstall 'rustcode' command from PATH".to_string()
            }
            "workbench.action.toggleHighContrast" => {
                "Preferences: Toggle High Contrast Theme".to_string()
            }
            "workbench.action.configureLocale" => "Configure Display Language".to_string(),
            "workbench.trust.manage" => "Workspaces: Manage Workspace Trust".to_string(),
            "workbench.trust.grant" => "Workspaces: Trust Workspace".to_string(),
            "workbench.trust.revoke" => "Workspaces: Revoke Workspace Trust".to_string(),
            "update.checkForUpdate" => "Check for Updates...".to_string(),
            "workbench.action.importVSCodeSettings" => {
                "Preferences: Import Settings from VS Code...".to_string()
            }
            "editor.action.toggleWordWrap" => "View: Toggle Word Wrap".to_string(),
            "editor.action.toggleMinimap" => "View: Toggle Minimap".to_string(),
            "workbench.action.closeAllEditors" => "View: Close All Editors".to_string(),
            "update.restartToUpdate" => "Restart to Update".to_string(),
            "update.showReleaseNotes" => "Show Release Notes".to_string(),
            id if crate::remote::remote_command_title(id).is_some() => {
                crate::remote::remote_command_title(id).unwrap_or(id).to_string()
            }
            _ => humanize_command_id(cmd_id),
        }
    }

    fn active_document_symbol_items(&self) -> Vec<PaletteItem> {
        let Some(editor) = self.view.editor_area.active_editor() else {
            return Vec::new();
        };
        let file_path = editor
            .document
            .as_ref()
            .and_then(|d| d.read().path.clone())
            .or_else(|| {
                self.view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .map(|t| rustcode_platform::file_uri_to_path(&t.uri))
            });
        let Some(path) = file_path else {
            return Vec::new();
        };
        let content = editor.text();
        let symbols = crate::search::search_document_symbols(&content, &path);
        symbols
            .into_iter()
            .map(|s| {
                PaletteItem::document_symbol(
                    s.name,
                    s.container_name,
                    s.location.range.start.line as usize + 1,
                    s.location.range.start.character as usize + 1,
                )
            })
            .collect()
    }

    pub fn open_command_palette(&mut self) {
        self.open_quick_input_with_mode(crate::quickinput::QuickInputMode::Command);
    }

    pub fn open_quick_open_files(&mut self) {
        self.open_quick_input_with_mode(crate::quickinput::QuickInputMode::File);
    }

    pub fn open_quick_open_symbols(&mut self) {
        self.trigger_lsp_workspace_symbols("");
        self.open_quick_input_with_mode(crate::quickinput::QuickInputMode::WorkspaceSymbol);
    }

    pub fn open_goto_line(&mut self) {
        self.open_quick_input_with_mode(crate::quickinput::QuickInputMode::Line);
    }

    pub fn open_goto_symbol(&mut self) {
        self.open_quick_input_with_mode(crate::quickinput::QuickInputMode::DocumentSymbol);
    }

    pub fn open_file(&mut self, uri: &str, title: &str, content: &str, is_preview: bool) {
        if crate::webview::is_simple_browser_uri(uri) {
            self.open_simple_browser(Some(uri));
            return;
        }
        if crate::webview::is_pdf_path(uri) && rustcode_platform::is_file_uri(uri) {
            let path = rustcode_platform::file_uri_to_path(uri);
            if path.is_file() && self.open_pdf_file(&path, is_preview) {
                return;
            }
        }
        if let Some(nb) = self.find_matching_notebook_contribution(uri).cloned() {
            self.queue_activation_event(format!("onNotebook:{}", nb.notebook_type));
            self.queue_activation_event(format!("onNotebookSerializer:{}", nb.notebook_type));
        }
        if let Some(contrib) = self.find_matching_custom_editor(uri) {
            self.queue_activation_event(format!("onCustomEditor:{}", contrib.view_type));
            if let Some(bridge) = self.language_bridge.clone() {
                let existing_session = bridge
                    .custom_editor_manager
                    .find_session_by_uri(uri, Some(&contrib.view_type))
                    .filter(|session| {
                        let valid = bridge
                            .webview_manager
                            .get_panel(&session.panel_id)
                            .is_some_and(|p| !p.is_disposed);
                        if !valid {
                            bridge
                                .custom_editor_manager
                                .close_session(&session.id, Some(&bridge.webview_manager));
                        }
                        valid
                    });
                let session = existing_session.unwrap_or_else(|| {
                    bridge.custom_editor_manager.open_session(
                        None,
                        &contrib.view_type,
                        uri,
                        Some(title),
                        Some(&bridge.webview_manager),
                    )
                });
                let (panel_html, options) = bridge
                    .webview_manager
                    .get_panel(&session.panel_id)
                    .map(|p| (p.html, p.options))
                    .unwrap_or_else(|| (String::new(), WebviewOptions::default()));
                let html = if panel_html.is_empty() {
                    let display = if contrib.display_name.is_empty() {
                        contrib.view_type.as_str()
                    } else {
                        contrib.display_name.as_str()
                    };
                    format!("<h1>{}</h1><p>Custom Editor: {}</p>", title, display)
                } else {
                    panel_html
                };
                self.view.editor_area.open_custom_editor(
                    uri,
                    title,
                    &contrib.view_type,
                    &session.panel_id,
                    &html,
                    options,
                    Some((*bridge.webview_manager).clone()),
                    is_preview,
                );
                self.sync_custom_editors();
                self.sync_webviews();
            } else {
                let panel_id = format!("custom_editor:{}", uri);
                let display = if contrib.display_name.is_empty() {
                    contrib.view_type.as_str()
                } else {
                    contrib.display_name.as_str()
                };
                let html = format!("<h1>{}</h1><p>Custom Editor: {}</p>", title, display);
                self.view.editor_area.open_custom_editor(
                    uri,
                    title,
                    &contrib.view_type,
                    &panel_id,
                    &html,
                    WebviewOptions::default(),
                    None,
                    is_preview,
                );
            }
        } else {
            self.view
                .editor_area
                .open_file(uri, title, content, is_preview);
            if let Some(preview) = self.view.editor_area.markdown_previews.get_mut(uri) {
                preview.set_theme(self.theme.resolved_theme_for_config(&self.config));
            }
            self.sync_closed_webview_panels();
        }
        self.view.focused_region = crate::workbench_view::FocusedRegion::Editor;
        // Times each follow-up step so a slow click names its cause on stderr.
        let mut lap = std::time::Instant::now();
        let mut step = |name: &str| {
            report_slow(name, lap);
            lap = std::time::Instant::now();
        };
        if let Some(lang_id) =
            self.detect_contributed_language_for_file(uri, content.lines().next())
        {
            let theme = self.theme.current().clone();
            let registry = Arc::clone(&self.view.editor_area.grammar_registry);
            self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
                ed.set_language(&lang_id, theme.clone(), &registry);
                if let Some(doc) = &ed.document {
                    doc.write().language_id = lang_id.clone();
                }
            });
        }
        self.sync_editor_language_and_snippets(uri);
        step("open: language and snippets");
        self.apply_decorations_to_open_editors();
        self.apply_comments_to_open_editors();
        step("open: decorations and comments");
        self.validate_json_document_if_applicable(uri);
        step("open: JSON validation");
        self.refresh_builtin_language_intel_for_uri(uri);
        step("open: built-in language intel");
        self.sync_focus_context_keys();
        self.sync_configuration();
        step("open: configuration sync");
        self.wire_clipboard_on_open_editors();
        self.sync_document_lifecycle();
        step("open: document lifecycle");
        if let Some((opened_uri, opened_lang)) = self.active_editor_uri_and_lang() {
            self.ensure_lsp_for_language_and_open(&opened_uri, &opened_lang);
        }
        step("open: language server start");
        self.sync_diagnostics();
        step("open: diagnostics");
        self.sync_active_editor_outline();
        step("open: outline");
        self.sync_active_editor_git_gutter();
        step("open: git gutter");
        self.sync_live_context_keys();
        self.sync_window_title();
        self.sync_live_status_bar_items();
        step("open: context keys, title and status bar");
    }

    pub fn save_active_file(&mut self) -> bool {
        if self.active_needs_save_as() {
            return self.save_active_file_as();
        }
        let active_path = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .and_then(|t| {
                if rustcode_platform::is_file_uri(&t.uri) || !t.uri.contains("://") {
                    Some(rustcode_platform::file_uri_to_path(&t.uri))
                } else {
                    None
                }
            });
        let format_on_save = self
            .config
            .get_for_resource::<bool>("editor.formatOnSave", active_path.as_deref())
            .unwrap_or(false);
        if format_on_save && self.language_bridge.is_some() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
                    let handle_clone = handle.clone();
                    let _ = tokio::task::block_in_place(|| {
                        handle_clone.block_on(tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            self.format_active_document(),
                        ))
                    });
                } else {
                    self.trigger_format_active_document(true);
                }
            }
        }
        self.last_blame_disk_check = None;
        self.save_active_file_without_format()
    }

    pub async fn save_active_file_async(&mut self) -> bool {
        if self.active_needs_save_as() {
            return self.save_active_file_as();
        }
        let active_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());
        if let Some(ref uri) = active_uri {
            self.apply_will_save_edits_async(uri, 1).await;
            if let Some(bridge) = self.language_bridge.clone() {
                if bridge.vfs_manager.has_file_system_scheme(uri) {
                    return self.save_vfs_uri(uri).await.unwrap_or(false);
                }
            }
        }
        let active_path = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .and_then(|t| {
                if rustcode_platform::is_file_uri(&t.uri) || !t.uri.contains("://") {
                    Some(rustcode_platform::file_uri_to_path(&t.uri))
                } else {
                    None
                }
            });
        let format_on_save = self
            .config
            .get_for_resource::<bool>("editor.formatOnSave", active_path.as_deref())
            .unwrap_or(false);
        if format_on_save && self.language_bridge.is_some() {
            let _ = self.format_active_document().await;
        }
        self.last_blame_disk_check = None;
        self.save_active_file_without_format()
    }

    pub async fn format_active_document(&mut self) -> bool {
        let Some((uri, lang_id)) = self.active_editor_uri_and_lang() else {
            return false;
        };

        if let Some(bridge) = self.language_bridge.clone() {
            let options = self.formatting_options_for_uri(&uri);
            let edits = bridge.request_formatting(&uri, &lang_id, options).await;

            if !edits.is_empty() {
                return self.apply_lsp_text_edits_to_uri(&uri, edits);
            }
        }
        false
    }

    pub fn show_quick_fixes_palette(&mut self) -> bool {
        if self.pending_code_actions.is_empty() {
            return false;
        }

        let mut items = Vec::new();
        for (idx, action) in self.pending_code_actions.iter().enumerate() {
            let category = action
                .kind
                .clone()
                .unwrap_or_else(|| "Quick Fix".to_string());
            items.push(PaletteItem {
                command_id: format!("quickfix:{}", idx),
                label: action.title.clone(),
                category: Some(category),
                keybinding: None,
                path: None,
                line: None,
                column: None,
                item_kind: crate::quickinput::PaletteItemKind::Command,
            });
        }

        let mut palette = CommandPalette::new();
        palette.set_items(items);
        palette.open_mode(crate::quickinput::QuickInputMode::Command);
        self.view.open_command_palette(CommandPaletteView::new(palette));
        self.sync_focus_context_keys();
        true
    }

    pub async fn show_quick_fixes(&mut self) -> bool {
        let (uri, lang_id, range) = match self.view.editor_area.model.current_group_ref().active_tab() {
            Some(tab) => {
                let uri = tab.uri.clone();
                let (lang, range) = if let Some(ed) = self.view.editor_area.active_editor() {
                    let lang = ed
                        .document
                        .as_ref()
                        .map(|doc| doc.read().language_id.clone())
                        .unwrap_or_else(|| "*".to_string());
                    let sel = ed.cursor_state.primary();
                    let start = sel.anchor.min(sel.active);
                    let end = sel.anchor.max(sel.active);
                    let range = LspRange::new(
                        LspPosition::new(start.line as u32, start.column as u32),
                        LspPosition::new(end.line as u32, end.column as u32),
                    );
                    (lang, range)
                } else {
                    (
                        "*".to_string(),
                        LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0)),
                    )
                };
                (uri, lang, range)
            }
            None => return false,
        };

        if let Some(bridge) = self.language_bridge.clone() {
            let diags = bridge.get_diagnostics(&uri);
            let context = CodeActionContext::new(diags);
            let actions = bridge.request_code_actions(&uri, &lang_id, range, context).await;
            if !actions.is_empty() {
                self.pending_code_actions = actions;
                return self.show_quick_fixes_palette();
            }
        }

        self.show_quick_fixes_palette()
    }

    pub fn apply_code_action_by_index(&mut self, idx: usize) -> bool {
        if let Some(action) = self.pending_code_actions.get(idx).cloned() {
            self.apply_code_action(&action)
        } else {
            false
        }
    }

    pub fn apply_code_action(&mut self, action: &CodeAction) -> bool {
        // Lazy LSP `codeAction/resolve` when the server deferred edit computation.
        let mut resolved = action.clone();
        if resolved.edit.is_none() && resolved.command.is_none() {
            if let (Some((_, lang)), Some(bridge)) =
                (self.active_editor_uri_and_lang(), self.language_bridge.clone())
            {
                if let Some(client) = bridge.lsp_manager.get_client(&lang) {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
                            if let Ok(r) = tokio::task::block_in_place(|| {
                                handle.block_on(client.code_action_resolve(&resolved))
                            }) {
                                resolved = r;
                            }
                        }
                    }
                }
            }
        }
        let mut executed = false;
        if let Some(edit) = &resolved.edit {
            let applied = self.apply_workspace_edit_with_undo(&resolved.title, edit);
            let has_edit = edit.changes.as_ref().is_some_and(|c| !c.is_empty())
                || edit.document_changes.as_ref().is_some_and(|c| !c.is_empty());
            executed = applied > 0 || has_edit;
        }
        if let Some(cmd) = &resolved.command {
            let args = cmd.arguments.clone().map(serde_json::Value::Array);
            self.execute_command_from_dispatch_with_args(&cmd.command, args);
            self.handle_builtin_command_effects(&cmd.command);
            executed = true;
        }
        if executed {
            self.sync_document_lifecycle();
            self.sync_configuration();
        }
        executed
    }

    pub fn apply_workspace_edit(&mut self, edit: &WorkspaceEdit) -> usize {
        self.apply_workspace_edit_with_undo("WorkspaceEdit", edit)
    }

    pub fn apply_workspace_edit_with_undo(
        &mut self,
        label: impl Into<String>,
        edit: &WorkspaceEdit,
    ) -> usize {
        let label_str = label.into();
        let snapshot = self
            .view
            .editor_area
            .snapshot_files_for_workspace_edit(edit, label_str.clone());
        let count = self.view.editor_area.apply_workspace_edit(edit);
        if count > 0 {
            let undo_changes: Vec<(String, String, String)> = snapshot
                .snapshots
                .iter()
                .map(|f| {
                    let after = self
                        .view
                        .editor_area
                        .any_editor_for_uri(&f.uri)
                        .map(|ed| ed.text())
                        .or_else(|| {
                            f.path
                                .as_ref()
                                .and_then(|p| std::fs::read_to_string(p).ok())
                        })
                        .unwrap_or_default();
                    (
                        f.uri.clone(),
                        f.previous_content.clone().unwrap_or_default(),
                        after,
                    )
                })
                .collect();
            self.record_workspace_undo_transaction(label_str, undo_changes);
            self.workspace_edit_undo.push(snapshot);
            self.sync_document_lifecycle();
            self.sync_configuration();
        }
        count
    }

    pub fn undo_last_workspace_edit(&mut self) -> usize {
        if let Some(undone) = self.try_undo_workspace_edit_live() {
            return undone;
        }
        if let Some(entry) = self.workspace_edit_undo.pop() {
            let restored = self.view.editor_area.restore_workspace_edit_snapshot(&entry);
            if restored > 0 {
                self.sync_document_lifecycle();
                self.sync_diagnostics();
                self.sync_configuration();
            }
            return restored;
        }
        0
    }

    pub fn preview_workspace_edit(&mut self, title: impl Into<String>, edit: WorkspaceEdit) {
        self.view.refactor_preview.open(title, edit);
    }

    pub fn load_workspace_tasks(&mut self) {
        let root = self
            .view
            .workspace
            .folders
            .first()
            .map(|f| f.path.clone());
        let Some(root_path) = root else {
            self.task_runner.config = None;
            self.task_runner.workspace_root = None;
            return;
        };
        let tasks_file = root_path.join(".vscode").join("tasks.json");
        self.task_runner.workspace_root = Some(root_path.clone());
        if tasks_file.exists() {
            match load_tasks_json(&root_path) {
                Ok(cfg) => self.task_runner.set_tasks_config(cfg, Some(root_path)),
                Err(err) => {
                    self.task_runner.config = None;
                    self.view.output_panel.ensure_channel("workbench.tasks", "Tasks");
                    self.view
                        .output_panel
                        .append("workbench.tasks", &format!("Failed to parse tasks.json: {err}\n"));
                }
            }
        } else {
            self.task_runner.config = None;
        }
    }

    pub fn build_task_variable_context(&self) -> TaskVariableContext {
        let workspace_folder = self
            .view
            .workspace
            .folders
            .first()
            .map(|f| f.path.clone())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        let active_tab_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());

        let active_file = active_tab_uri
            .as_deref()
            .filter(|u| !u.starts_with("diff://") && !u.starts_with("merge://") && !u.starts_with("timeline://") && !u.starts_with("merge-compare://"))
            .map(rustcode_platform::file_uri_to_path);

        let (line_number, selected_text) = if let Some(ed) = self.view.editor_area.active_editor() {
            let sel = ed.cursor_state.primary();
            let ln = sel.active.line + 1;
            let text = if !sel.is_empty() {
                let start = sel.start();
                let end = sel.end();
                let buf = ed.buffer.read();
                let s_off = buf.position_to_offset(start.line, start.column);
                let e_off = buf.position_to_offset(end.line, end.column);
                Some(buf.get_range(s_off, e_off))
            } else {
                None
            };
            (Some(ln), text)
        } else {
            (None, None)
        };

        TaskVariableContext {
            workspace_folder,
            active_file,
            line_number,
            selected_text,
            cwd: None,
            env_overrides: std::collections::HashMap::new(),
            config: Some(self.config.clone()),
        }
    }

    pub fn poll_tasks(&mut self) {
        self.task_runner.poll();
        let events = self.task_runner.take_pending_events();
        for ev in events {
            match ev {
                TaskOutputEvent::TaskStarted {
                    channel_id,
                    channel_name,
                    clear,
                    reveal,
                    focus,
                    echo_line,
                    ..
                } => {
                    self.view.output_panel.ensure_channel(&channel_id, &channel_name);
                    if clear {
                        self.view.output_panel.clear_channel(&channel_id);
                    }
                    if let Some(line) = echo_line {
                        self.view.output_panel.append(&channel_id, &line);
                    }
                    if reveal == TaskRevealKind::Always {
                        self.view.layout.mutate(|l| {
                            l.panel_visible = true;
                            l.set_panel_tab("output");
                        });
                        self.view.output_panel.select_channel(&channel_id);
                        if focus {
                            self.view.focused_region = FocusedRegion::Panel;
                        }
                    }
                }
                TaskOutputEvent::OutputChunk {
                    channel_id, text, ..
                } => {
                    self.view.output_panel.append(&channel_id, &text);
                }
                TaskOutputEvent::TaskEnded {
                    exec_id,
                    channel_id,
                    label,
                    status,
                    exit_code,
                } => {
                    let msg = match exit_code {
                        Some(code) => format!("\n * Task '{label}' finished ({status:?}, exit code {code})\n"),
                        None => format!("\n * Task '{label}' finished ({status:?})\n"),
                    };
                    self.view.output_panel.append(&channel_id, &msg);
                    self.notify_ext_task_ended_if_mapped(&exec_id, exit_code);
                }
            }
        }
        self.drain_task_terminal_events();
        self.view
            .status_bar
            .model
            .set_running_tasks(self.task_runner.running_task_count());
        if self.task_runner.take_diagnostics_dirty() {
            self.sync_diagnostics();
        }
    }

    pub fn run_folder_open_tasks(&mut self) {
        if !self.is_workspace_trusted() {
            return;
        }
        let ctx = self.build_task_variable_context();
        let results = self.task_runner.run_folder_open_tasks(&ctx);
        for res in results {
            if let Err(err) = res {
                self.view
                    .output_panel
                    .ensure_channel("workbench.tasks", "Tasks");
                self.view.output_panel.append(
                    "workbench.tasks",
                    &format!("Failed to start folderOpen task: {err}\n"),
                );
            }
        }
        self.poll_tasks();
    }

    fn run_task_by_label(&mut self, label: &str) {
        self.run_picked_task(label);
    }

    /// Queue a remote operation for the app runtime.
    pub fn request_remote(&mut self, request: crate::remote::RemoteRequest) {
        self.remote_requests.push(request);
    }

    /// Drain queued remote operations (called by the app runtime each tick).
    pub fn take_remote_requests(&mut self) -> Vec<crate::remote::RemoteRequest> {
        std::mem::take(&mut self.remote_requests)
    }

    fn handle_remote_command(&mut self, command_id: &str) {
        let local_folder = self
            .view
            .workspace
            .folders()
            .first()
            .map(|f| f.path.clone())
            .filter(|p| !rustcode_platform::workspace_fs::is_mounted_path(p));
        match command_id {
            "workbench.action.remote.showMenu" => {
                let has_devcontainer = local_folder
                    .as_deref()
                    .is_some_and(crate::remote::has_devcontainer);
                let has_compose_devcontainer = local_folder
                    .as_deref()
                    .is_some_and(|f| !crate::remote::discover_compose_targets(f).is_empty());
                let default_wsl_distro = self
                    .view
                    .remote_explorer
                    .wsl_distros
                    .iter()
                    .find(|d| d.is_default)
                    .or_else(|| self.view.remote_explorer.wsl_distros.first())
                    .map(|d| d.name.clone());
                let ctx = crate::remote::RemoteMenuContext {
                    remote_label: self.remote_label.clone(),
                    has_devcontainer,
                    has_compose_devcontainer,
                    is_in_devcontainer: self
                        .remote_label
                        .as_deref()
                        .is_some_and(|l| l.starts_with("Dev Container:")),
                    default_wsl_distro,
                    has_pending_ssh_prompt: self.view.remote_explorer.pending_ssh_prompt.is_some(),
                };
                let items = crate::remote::remote_menu_items_extended(&ctx);
                self.pending_local_prompt = Some(PendingLocalPrompt::RemoteMenuPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "remote.menu",
                    Some("Remote".to_string()),
                    Some("Select an option to open a Remote Window".to_string()),
                    items,
                );
            }
            "remote-wsl.connect" | "remote-wsl.reopenFolderInWsl" => {
                self.request_remote(crate::remote::RemoteRequest::ConnectWsl { distro: None });
            }
            "remote-wsl.connectUsingDistro" => match crate::remote::configured_wsl_distros() {
                Ok(distros) => {
                    self.view.remote_explorer.set_wsl_distros(&distros);
                    let items = crate::remote::wsl_distro_items(&distros);
                    if items.is_empty() {
                        self.view.notifications.push_builtin_info(
                            "builtin:remoteNoWsl",
                            "No WSL distributions were found.",
                            &[],
                        );
                    } else {
                        self.pending_local_prompt = Some(PendingLocalPrompt::RemoteWslDistroPick);
                        self.view.prompt_overlay.open_local_quick_pick(
                            "remote.wslDistros",
                            Some("WSL: Select Distribution".to_string()),
                            Some("Select the WSL distribution to connect to".to_string()),
                            items,
                        );
                    }
                }
                Err(err) => {
                    self.view.remote_explorer.wsl_error = Some(err.clone());
                    self.view.notifications.push_builtin_info(
                        "builtin:remoteWslError",
                        &format!("WSL is not available: {err}"),
                        &[],
                    );
                }
            },
            "remote-ssh.connectToHost" => {
                let items = crate::remote::ssh_host_items(&crate::remote::configured_ssh_hosts());
                self.pending_local_prompt = Some(PendingLocalPrompt::RemoteSshHostPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "remote.sshHosts",
                    Some("Remote-SSH: Connect to Host".to_string()),
                    Some("Select configured SSH host or enter user@host".to_string()),
                    items,
                );
            }
            "remote-ssh.respondAuthPrompt" => {
                let Some(prompt) = self.view.remote_explorer.pending_ssh_prompt.clone() else {
                    self.view.notifications.push_builtin_info(
                        "builtin:remoteSshNoPrompt",
                        "There is no pending SSH authentication prompt.",
                        &[],
                    );
                    return;
                };
                if prompt.is_host_key {
                    let items: Vec<serde_json::Value> = prompt
                        .choices
                        .iter()
                        .map(|choice| {
                            serde_json::json!({
                                "label": choice,
                                "description": prompt.fingerprint.clone().unwrap_or_default(),
                                "choice": choice,
                            })
                        })
                        .collect();
                    self.pending_local_prompt = Some(PendingLocalPrompt::RemoteSshAuthHostKeyPick);
                    self.view.prompt_overlay.open_local_quick_pick(
                        "remote.sshHostKey",
                        Some(prompt.title),
                        Some(prompt.message),
                        items,
                    );
                } else {
                    self.pending_local_prompt = Some(PendingLocalPrompt::RemoteSshAuthInput);
                    self.view.prompt_overlay.open_local_input_box(
                        "remote.sshAuth",
                        Some(prompt.title),
                        Some(prompt.message),
                        None,
                        None,
                    );
                }
            }
            "remote-containers.rebuildContainer"
            | "remote-containers.rebuildContainerWithoutCache" => {
                let no_cache = command_id == "remote-containers.rebuildContainerWithoutCache";
                let target = local_folder
                    .or_else(|| self.view.remote_explorer.active_devcontainer_folder.clone());
                match target {
                    Some(folder) if crate::remote::has_devcontainer(&folder) => {
                        if !self.is_workspace_trusted() {
                            self.push_restricted_action_prompt("Rebuild Dev Container");
                        } else {
                            self.request_remote(crate::remote::RemoteRequest::RebuildContainer {
                                folder,
                                no_cache,
                            });
                        }
                    }
                    _ => {
                        self.view.notifications.push_builtin_info(
                            "builtin:remoteNoDevcontainer",
                            "No .devcontainer/devcontainer.json found in the open folder.",
                            &[],
                        );
                    }
                }
            }
            "remote-containers.openCompose" => {
                let targets = local_folder
                    .as_deref()
                    .map(crate::remote::discover_compose_targets)
                    .unwrap_or_default();
                self.view.remote_explorer.compose_services = targets.clone();
                if targets.is_empty() {
                    self.view.notifications.push_builtin_info(
                        "builtin:remoteNoCompose",
                        "No dockerComposeFile Dev Container definitions found in the open folder.",
                        &[],
                    );
                } else {
                    let items: Vec<serde_json::Value> = targets
                        .into_iter()
                        .map(|t| {
                            serde_json::json!({
                                "label": t.name,
                                "description": t.service,
                                "detail": t.config_file.to_string_lossy().to_string(),
                                "folder": t.folder.to_string_lossy().to_string(),
                                "configFile": t.config_file.to_string_lossy().to_string(),
                                "service": t.service,
                            })
                        })
                        .collect();
                    self.pending_local_prompt = Some(PendingLocalPrompt::RemoteComposePick);
                    self.view.prompt_overlay.open_local_quick_pick(
                        "remote.compose",
                        Some("Dev Containers: Open Compose Service".to_string()),
                        Some("Select a Docker Compose Dev Container service".to_string()),
                        items,
                    );
                }
            }
            "remote.extensions.installRemote" => {
                if self.remote_label.is_none() {
                    self.view.notifications.push_builtin_info(
                        "builtin:remoteInstallNoConn",
                        "Connect to a remote before installing remote extensions.",
                        &[],
                    );
                } else if let Some(path) = self.file_dialog_backend.pick_open_file(
                    &FileDialogOptions {
                        title: Some("Install Local VSIX in Remote".to_string()),
                        default_directory: local_folder,
                        default_file_name: None,
                        filters: vec![("VSIX Extension".to_string(), vec!["vsix".to_string()])],
                    },
                ) {
                    self.request_remote(crate::remote::RemoteRequest::InstallRemoteExtension {
                        vsix_path: path,
                        force: false,
                    });
                } else {
                    self.pending_local_prompt = Some(PendingLocalPrompt::RemoteInstallVsixInput);
                    self.view.prompt_overlay.open_local_input_box(
                        "remote.installVsix",
                        Some("Remote: Install Local VSIX".to_string()),
                        Some("Path to local .vsix package".to_string()),
                        None,
                        None,
                    );
                }
            }
            "remote-containers.reopenInContainer" => match local_folder {
                Some(folder) if crate::remote::has_devcontainer(&folder) => {
                    if !self.is_workspace_trusted() {
                        self.pending_trust_action =
                            Some(PendingTrustAction::ReopenInContainer(folder));
                        self.push_restricted_action_prompt("Dev Container (.devcontainer)");
                    } else {
                        self.request_remote(crate::remote::RemoteRequest::ReopenInContainer {
                            folder,
                        });
                    }
                }
                _ => {
                    self.view.notifications.push_builtin_info(
                        "builtin:remoteNoDevcontainer",
                        "No .devcontainer/devcontainer.json found in the open folder.",
                        &[],
                    );
                }
            },
            "remote-containers.attachToRunningContainer" => {
                let docker_path = self
                    .config
                    .get::<String>("remote.containers.dockerPath")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                match crate::remote::list_running_containers_with_runtime(docker_path.as_deref()) {
                    Ok(names) if !names.is_empty() => {
                        self.pending_local_prompt = Some(PendingLocalPrompt::RemoteContainerPick);
                        self.view.prompt_overlay.open_local_quick_pick(
                            "remote.containers",
                            Some("Dev Containers: Attach to Running Container".to_string()),
                            Some("Select the container to attach to".to_string()),
                            crate::remote::container_items(&names),
                        );
                    }
                    Ok(_) => {
                        self.view.notifications.push_builtin_info(
                            "builtin:remoteNoContainers",
                            "There are no running containers to attach to.",
                            &[],
                        );
                    }
                    Err(err) => {
                        self.view.notifications.push_builtin_info(
                            "builtin:remoteDockerError",
                            &format!("Docker is not available: {err}"),
                            &[],
                        );
                    }
                }
            }
            "workbench.action.remote.connectToTunnel" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::RemoteTunnelInput);
                self.view.prompt_overlay.open_local_input_box(
                    "remote.tunnel",
                    Some("Remote: Connect to Tunnel".to_string()),
                    Some("Address of a running `rustcode-server --listen` (host:port)".to_string()),
                    Some("127.0.0.1:8000".to_string()),
                    None,
                );
            }
            "workbench.action.remote.close" if self.remote_label.is_some() => {
                self.request_remote(crate::remote::RemoteRequest::Close);
            }
            "remote.tunnel.forwardCommandPalette" => self.prompt_forward_port(),
            "~remote.forwardedPorts.focus" => self.focus_ports_view(),
            _ => {}
        }
        self.sync_focus_context_keys();
    }

    fn handle_task_command(&mut self, command_id: &str) {
        match command_id {
            "workbench.action.tasks.runTask" => {
                if !self.is_workspace_trusted() {
                    self.push_restricted_action_prompt("Running workspace tasks");
                    return;
                }
                self.load_workspace_tasks();
                let tasks = self.task_runner.list_all_tasks();
                if tasks.is_empty() {
                    self.handle_task_command("workbench.action.tasks.configureTaskRunner");
                    return;
                }
                let items = self.populate_task_picker_items(&tasks);
                self.pending_local_prompt = Some(PendingLocalPrompt::TaskRunPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "tasks.run",
                    Some("Tasks: Run Task".to_string()),
                    Some("Select the task to run".to_string()),
                    items,
                );
            }
            "workbench.action.tasks.build" => {
                if !self.is_workspace_trusted() {
                    self.pending_trust_action = Some(PendingTrustAction::RunBuildTask);
                    self.push_restricted_action_prompt("Build task");
                    return;
                }
                self.load_workspace_tasks();
                if let Some(label) = self
                    .task_runner
                    .config
                    .as_ref()
                    .and_then(|c| c.default_build_task())
                    .map(|t| t.label.clone())
                {
                    self.run_task_by_label(&label);
                    return;
                }
                let builds = self
                    .task_runner
                    .config
                    .as_ref()
                    .map(|c| c.build_tasks().into_iter().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                let candidates = if builds.is_empty() {
                    self.task_runner.list_all_tasks()
                } else {
                    builds
                };
                if candidates.is_empty() {
                    self.handle_task_command("workbench.action.tasks.configureDefaultBuildTask");
                    return;
                }
                let items = self.populate_task_picker_items(&candidates);
                self.pending_local_prompt = Some(PendingLocalPrompt::TaskBuildPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "tasks.build",
                    Some("Tasks: Run Build Task".to_string()),
                    Some("Select build task".to_string()),
                    items,
                );
            }
            "workbench.action.tasks.test" => {
                if !self.is_workspace_trusted() {
                    self.pending_trust_action = Some(PendingTrustAction::RunTestTask);
                    self.push_restricted_action_prompt("Test task");
                    return;
                }
                self.load_workspace_tasks();
                if let Some(label) = self
                    .task_runner
                    .config
                    .as_ref()
                    .and_then(|c| c.default_test_task())
                    .map(|t| t.label.clone())
                {
                    self.run_task_by_label(&label);
                    return;
                }
                let tests = self
                    .task_runner
                    .config
                    .as_ref()
                    .map(|c| c.test_tasks().into_iter().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                let candidates = if tests.is_empty() {
                    self.task_runner.list_all_tasks()
                } else {
                    tests
                };
                if candidates.is_empty() {
                    return;
                }
                let items = self.populate_task_picker_items(&candidates);
                self.pending_local_prompt = Some(PendingLocalPrompt::TaskTestPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "tasks.test",
                    Some("Tasks: Run Test Task".to_string()),
                    Some("Select test task".to_string()),
                    items,
                );
            }
            "workbench.action.tasks.terminate" => {
                self.poll_tasks();
                let active = self.task_runner.active_executions();
                if active.len() == 1 {
                    let _ = self.task_runner.terminate_execution(&active[0].exec_id);
                    self.poll_tasks();
                } else if !active.is_empty() {
                    let items = active
                        .iter()
                        .map(|e| serde_json::json!({ "label": e.label, "description": e.exec_id, "execId": e.exec_id }))
                        .collect();
                    self.pending_local_prompt = Some(PendingLocalPrompt::TaskTerminatePick);
                    self.view.prompt_overlay.open_local_quick_pick(
                        "tasks.terminate",
                        Some("Tasks: Terminate Task".to_string()),
                        Some("Select a running task to terminate".to_string()),
                        items,
                    );
                }
            }
            "workbench.action.tasks.restartTask" => {
                if !self.is_workspace_trusted() {
                    self.push_restricted_action_prompt("Restarting workspace tasks");
                    return;
                }
                self.poll_tasks();
                let active = self.task_runner.active_executions();
                if active.len() == 1 {
                    let ctx = self.build_task_variable_context();
                    let _ = self.task_runner.restart_execution(&active[0].exec_id, &ctx);
                    self.poll_tasks();
                } else if !active.is_empty() {
                    let items = active
                        .iter()
                        .map(|e| serde_json::json!({ "label": e.label, "description": e.exec_id, "execId": e.exec_id }))
                        .collect();
                    self.pending_local_prompt = Some(PendingLocalPrompt::TaskRestartPick);
                    self.view.prompt_overlay.open_local_quick_pick(
                        "tasks.restart",
                        Some("Tasks: Restart Running Task".to_string()),
                        Some("Select a running task to restart".to_string()),
                        items,
                    );
                } else {
                    let ctx = self.build_task_variable_context();
                    let _ = self.task_runner.rerun_last(&ctx);
                    self.poll_tasks();
                }
            }
            "workbench.action.tasks.reRunTask" => {
                if !self.is_workspace_trusted() {
                    self.push_restricted_action_prompt("Rerunning workspace tasks");
                    return;
                }
                let ctx = self.build_task_variable_context();
                let _ = self.task_runner.rerun_last(&ctx);
                self.poll_tasks();
            }
            "workbench.action.tasks.configureTaskRunner"
            | "workbench.action.tasks.configureDefaultBuildTask" => {
                let default_build = command_id == "workbench.action.tasks.configureDefaultBuildTask";
                let root = self
                    .view
                    .workspace
                    .folders
                    .first()
                    .map(|f| f.path.clone())
                    .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
                let vscode_dir = root.join(".vscode");
                let _ = std::fs::create_dir_all(&vscode_dir);
                let tasks_path = vscode_dir.join("tasks.json");
                if !tasks_path.exists() {
                    let _ = std::fs::write(&tasks_path, default_tasks_json_template(default_build));
                }
                self.load_workspace_tasks();
                self.open_path(&tasks_path, false);
            }
            _ => {}
        }
    }

    pub fn effective_inline_blame_enabled(&self) -> bool {
        self.inline_blame_override.unwrap_or(self.inline_blame_enabled)
    }

    pub fn invalidate_git_caches(&mut self) {
        self.git_jobs.history = None;
        self.git_jobs.blame = None;
        self.blame_cache.clear();
        self.last_blame_cursor_line = None;
        self.last_timeline_file = None;
        self.last_blame_disk_check = None;
    }

    pub fn sync_git_blame_and_timeline(&mut self) {
        let _ = self.sync_git_blame_and_timeline_reporting_change();
    }

    fn sync_git_blame_and_timeline_reporting_change(&mut self) -> bool {
        let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned() else {
            self.view.status_bar.model.set_git_blame(None, None);
            // Without git the Timeline still lists the file's local history, as in VS Code.
            let file = self
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .map(|t| t.uri.as_str())
                .filter(|uri| rustcode_platform::is_file_uri(uri))
                .map(rustcode_platform::file_uri_to_path);
            let active_uri = file.as_deref().map(rustcode_platform::path_to_file_uri);
            if self.timeline_held_for_other_file(active_uri.as_deref()) {
                return false;
            }
            if self.last_timeline_file != file || !self.view.explorer.timeline.commits.is_empty() {
                self.last_timeline_file = file.clone();
                if file.is_some() {
                    self.ensure_local_history_store();
                }
                self.view.explorer.set_timeline(file, Vec::new());
                return true;
            }
            return false;
        };

        let mut changed = false;
        let head_oid = format!(
            "{}@{}",
            self.view.scm_view.repo.current_branch.name,
            self.view
                .scm_view
                .repo
                .commits
                .first()
                .map(|c| c.hash.as_str())
                .unwrap_or("")
        );
        if self.last_git_head_oid.as_deref() != Some(head_oid.as_str()) {
            self.last_git_head_oid = Some(head_oid.clone());
            self.invalidate_git_caches();
            changed = true;
        }

        let active_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
            .filter(|u| self.view.editor_area.any_editor_for_uri(u).is_some());

        let timeline_held = self.timeline_held_for_other_file(active_uri.as_deref());
        let Some(uri) = active_uri else {
            self.view.status_bar.model.set_git_blame(None, None);
            if !timeline_held && self.last_timeline_file.take().is_some() {
                self.view.explorer.set_timeline(None, Vec::new());
                changed = true;
            }
            return changed;
        };

        let file_path = rustcode_platform::file_uri_to_path(&uri);
        let repo_root = self.view.scm_view.repo.root.clone();
        let rel_path = rustcode_platform::path_strip_prefix(&file_path, &repo_root)
            .unwrap_or_else(|| file_path.clone());

        if let Some((path, commits)) = take_finished(&mut self.git_jobs.history) {
            if self.last_timeline_file.as_ref() == Some(&path) {
                self.view
                    .explorer
                    .set_timeline(Some(path), commits.unwrap_or_default());
                changed = true;
            }
        }
        if !timeline_held && self.last_timeline_file.as_ref() != Some(&file_path) {
            self.last_timeline_file = Some(file_path.clone());
            self.ensure_local_history_store();
            let commits = if self.background_git {
                let (query, path) = (Arc::clone(&backend), rel_path.clone());
                let wake = self.wake_callback.clone();
                self.git_jobs.history = Some(GitJob::spawn_with_wake(
                    file_path.clone(),
                    wake,
                    move || query.file_history(&path, 50).unwrap_or_default(),
                ));
                Vec::new()
            } else {
                backend.file_history(&rel_path, 50).unwrap_or_default()
            };
            self.view
                .explorer
                .set_timeline(Some(file_path.clone()), commits);
            changed = true;
        }

        let (cursor_line, doc_version) = if let Some(ed) = self.view.editor_area.active_editor() {
            let line = ed.cursor_state.primary().active.line;
            let ver = ed
                .document
                .as_ref()
                .map(|d| d.read().version_id)
                .unwrap_or_else(|| ed.undo_stack.past_len() as u64 ^ (ed.buffer.read().len() as u64));
            (line, ver)
        } else {
            (0, 0)
        };

        // The buffer changes on every keystroke but the blamed file only on save.
        // Throttle `fs::metadata` checks on Windows when the file already has a cached blame.
        let file_version = if self.background_git {
            const BLAME_DISK_POLL_MIN: std::time::Duration = std::time::Duration::from_secs(2);
            let now = std::time::Instant::now();
            if let Some((cached_path, checked_at, stamp)) = &self.last_blame_disk_check {
                if cached_path == &file_path
                    && now.duration_since(*checked_at) < BLAME_DISK_POLL_MIN
                    && self.blame_cache.contains_key(&file_path)
                {
                    *stamp
                } else {
                    let s = disk_stamp(&file_path);
                    self.last_blame_disk_check = Some((file_path.clone(), now, s));
                    s
                }
            } else {
                let s = disk_stamp(&file_path);
                self.last_blame_disk_check = Some((file_path.clone(), now, s));
                s
            }
        } else {
            doc_version
        };

        let mut arrived = Vec::new();
        if let Some((key, blame)) = take_finished(&mut self.git_jobs.blame) {
            // A query that died counts as "no blame", so it is not retried on every tick.
            let blame = blame.unwrap_or_else(|| CachedFileBlame {
                head_oid: key.head_oid.clone(),
                file_version: key.file_version,
                lines: HashMap::new(),
                formatted: HashMap::new(),
            });
            arrived.push((key.uri, key.path, blame));
        }
        let stale = self
            .blame_cache
            .get(&file_path)
            .is_none_or(|c| c.head_oid != head_oid || c.file_version != file_version)
            && !arrived.iter().any(|(_, path, b)| {
                *path == file_path && b.head_oid == head_oid && b.file_version == file_version
            });
        if stale {
            if self.background_git {
                let key = BlameKey {
                    uri: uri.clone(),
                    path: file_path.clone(),
                    head_oid,
                    file_version,
                };
                if self.git_jobs.blame.as_ref().is_none_or(|job| job.key != key) {
                    let (query, path) = (Arc::clone(&backend), rel_path.clone());
                    let head = key.head_oid.clone();
                    let wake = self.wake_callback.clone();
                    self.git_jobs.blame = Some(GitJob::spawn_with_wake(key, wake, move || {
                        load_blame(query.as_ref(), &path, head, file_version)
                    }));
                }
            } else {
                let blame = load_blame(backend.as_ref(), &rel_path, head_oid, file_version);
                arrived.push((uri.clone(), file_path.clone(), blame));
            }
        }

        let updated = !arrived.is_empty();
        if updated {
            changed = true;
        }
        for (blamed_uri, path, blame) in arrived {
            let annotations = blame.formatted.clone();
            self.view
                .editor_area
                .for_each_editor_for_uri_mut(&blamed_uri, |ed| {
                    ed.set_blame_annotations(annotations.clone())
                });
            self.blame_cache.insert(path, blame);
            self.last_blame_cursor_line = None;
        }

        let inline_enabled = self.effective_inline_blame_enabled();
        if let Some(ed) = self.view.editor_area.active_editor_mut() {
            ed.set_inline_blame_enabled(inline_enabled);
        }

        if self.last_blame_cursor_line.as_ref() != Some(&(uri.clone(), cursor_line)) || updated {
            self.last_blame_cursor_line = Some((uri, cursor_line));
            changed = true;
            if self.blame_statusbar_enabled {
                if let Some(cached) = self.blame_cache.get(&file_path) {
                    if let Some(summary) = cached.formatted.get(&cursor_line) {
                        let tooltip = cached.lines.get(&(cursor_line + 1)).map(|bl| {
                            if bl.is_uncommitted {
                                "Uncommitted changes".to_string()
                            } else {
                                format!(
                                    "{} ({}) — {}",
                                    bl.author,
                                    &bl.commit_hash[..bl.commit_hash.len().min(8)],
                                    bl.summary
                                )
                            }
                        });
                        self.view
                            .status_bar
                            .model
                            .set_git_blame(Some(summary), tooltip.as_deref());
                    } else {
                        self.view.status_bar.model.set_git_blame(None, None);
                    }
                } else {
                    self.view.status_bar.model.set_git_blame(None, None);
                }
            } else {
                self.view.status_bar.model.set_git_blame(None, None);
            }
        }
        changed
    }

    fn open_timeline_commit_diff(
        &mut self,
        file_path: &Path,
        commit: &rustcode_protocols::git::CommitInfo,
    ) {
        let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned() else {
            return;
        };
        let repo_root = self.view.scm_view.repo.root.clone();
        let rel = rustcode_platform::path_strip_prefix(file_path, &repo_root)
            .unwrap_or_else(|| file_path.to_path_buf());
        let parent_rev = format!("{}^", commit.hash);
        let original = backend
            .show_at_revision(&parent_rev, &rel)
            .ok()
            .flatten()
            .unwrap_or_default();
        let modified = backend
            .show_at_revision(&commit.hash, &rel)
            .ok()
            .flatten()
            .unwrap_or_default();
        let short_hash = &commit.hash[..commit.hash.len().min(7)];
        let name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");
        let uri = format!(
            "timeline://{}/{}",
            short_hash,
            rel.to_string_lossy().replace('\\', "/")
        );
        let title = format!("{} ({})", name, short_hash);
        self.view
            .editor_area
            .open_diff(&uri, &title, &original, &modified);
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_focus_context_keys();
    }

    fn handle_git_command(&mut self, command_id: &str) {
        if command_id == "git.toggleInlineBlame" {
            self.inline_blame_override = Some(!self.effective_inline_blame_enabled());
            self.sync_configuration();
            self.sync_git_blame_and_timeline();
            return;
        }
        if command_id == "git.init" {
            if self.view.scm_view.is_repo_active() {
                self.view.notifications.push_builtin_info(
                    "builtin:scm.initAlready",
                    "The open folder already contains a Git repository.",
                    &[],
                );
                return;
            }
            match self.view.scm_view.initialize_repository() {
                Ok(_) => {
                    self.view.scm_view.last_action = None;
                    self.view.notifications.dismiss_local("builtin:scm.error");
                    self.view.sync_scm_status_bar();
                    self.invalidate_git_caches();
                    self.sync_git_blame_and_timeline();
                }
                Err(err) => {
                    self.view.scm_view.last_action = None;
                    self.view.notifications.push_builtin_toast(
                        "builtin:scm.error",
                        rustcode_ext_host::window::NotificationSeverity::Error,
                        &format!("Failed to initialize Git repository: {err}"),
                        None,
                        &[],
                    );
                }
            }
            return;
        }
        if command_id == "git.refresh" {
            self.request_scm_refresh();
            return;
        }
        let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned() else {
            return;
        };
        match command_id {
            "git.checkout" => {
                let mut items = vec![serde_json::json!({
                    "label": "$(add) Create new branch...",
                    "description": "Create and checkout a new branch",
                    "kind": "createBranch"
                })];
                if let Ok(branches) = backend.list_branches() {
                    for b in branches {
                        let mut desc = if b.is_remote {
                            "remote branch".to_string()
                        } else {
                            "branch".to_string()
                        };
                        if b.is_current {
                            desc.push_str(" • current");
                        }
                        if b.ahead > 0 || b.behind > 0 {
                            desc.push_str(&format!(" • ↑{} ↓{}", b.ahead, b.behind));
                        }
                        items.push(serde_json::json!({
                            "label": b.name,
                            "description": desc,
                            "target": b.name,
                            "kind": "branch"
                        }));
                    }
                }
                if let Ok(tags) = backend.list_tags() {
                    for t in tags {
                        items.push(serde_json::json!({
                            "label": t.name,
                            "description": t.message.unwrap_or_else(|| "tag".to_string()),
                            "target": t.name,
                            "kind": "tag"
                        }));
                    }
                }
                self.pending_local_prompt = Some(PendingLocalPrompt::GitCheckoutPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "git.checkout",
                    Some("Git: Checkout to...".to_string()),
                    Some("Select a branch or tag to checkout".to_string()),
                    items,
                );
            }
            "git.branch" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::GitCreateBranchInput);
                self.view.prompt_overlay.open_local_input_box(
                    "git.createBranch",
                    Some("Git: Create Branch".to_string()),
                    Some("Branch name".to_string()),
                    Some("feature/my-branch".to_string()),
                    None,
                );
            }
            "git.deleteBranch" => {
                let branches = backend.list_branches().unwrap_or_default();
                let items: Vec<serde_json::Value> = branches
                    .into_iter()
                    .filter(|b| !b.is_remote && !b.is_current)
                    .map(|b| serde_json::json!({ "label": b.name, "description": "local branch" }))
                    .collect();
                if items.is_empty() {
                    return;
                }
                self.pending_local_prompt = Some(PendingLocalPrompt::GitDeleteBranchPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "git.deleteBranch",
                    Some("Git: Delete Branch".to_string()),
                    Some("Select a branch to delete".to_string()),
                    items,
                );
            }
            "git.createTag" => {
                self.pending_local_prompt = Some(PendingLocalPrompt::GitCreateTagNameInput);
                self.view.prompt_overlay.open_local_input_box(
                    "git.createTagName",
                    Some("Git: Create Tag".to_string()),
                    Some("Tag name".to_string()),
                    Some("v1.0.0".to_string()),
                    None,
                );
            }
            "git.deleteTag" => {
                let tags = backend.list_tags().unwrap_or_default();
                let items: Vec<serde_json::Value> = tags
                    .into_iter()
                    .map(|t| serde_json::json!({ "label": t.name, "description": t.message.unwrap_or_default() }))
                    .collect();
                if items.is_empty() {
                    return;
                }
                self.pending_local_prompt = Some(PendingLocalPrompt::GitDeleteTagPick);
                self.view.prompt_overlay.open_local_quick_pick(
                    "git.deleteTag",
                    Some("Git: Delete Tag".to_string()),
                    Some("Select a tag to delete".to_string()),
                    items,
                );
            }
            "git.stash" | "git.stashIncludeUntracked" => {
                let include_untracked = command_id == "git.stashIncludeUntracked";
                self.pending_local_prompt =
                    Some(PendingLocalPrompt::GitStashMessageInput { include_untracked });
                self.view.prompt_overlay.open_local_input_box(
                    "git.stash",
                    Some(if include_untracked {
                        "Git: Stash (Include Untracked)".to_string()
                    } else {
                        "Git: Stash".to_string()
                    }),
                    Some("Optional stash message".to_string()),
                    Some("WIP description (leave blank for default)".to_string()),
                    None,
                );
            }
            "git.stashPop" | "git.stashApply" | "git.stashDrop" => {
                let stashes = backend.stash_list().unwrap_or_default();
                if stashes.is_empty() {
                    return;
                }
                let items: Vec<serde_json::Value> = stashes
                    .into_iter()
                    .map(|s| {
                        serde_json::json!({
                            "label": format!("stash@{{{}}}: {}", s.index, s.message),
                            "description": s.branch.unwrap_or_default(),
                            "stashIndex": s.index,
                        })
                    })
                    .collect();
                self.pending_local_prompt = Some(match command_id {
                    "git.stashPop" => PendingLocalPrompt::GitStashPopPick,
                    "git.stashApply" => PendingLocalPrompt::GitStashApplyPick,
                    _ => PendingLocalPrompt::GitStashDropPick,
                });
                self.view.prompt_overlay.open_local_quick_pick(
                    command_id,
                    Some(match command_id {
                        "git.stashPop" => "Git: Pop Stash".to_string(),
                        "git.stashApply" => "Git: Apply Stash".to_string(),
                        _ => "Git: Drop Stash".to_string(),
                    }),
                    Some("Select a stash entry".to_string()),
                    items,
                );
            }
            _ => {}
        }
    }

    fn handle_local_prompt_action(&mut self, act: PromptUiAction) {
        self.view.prompt_overlay.close_local_prompt();
        match act {
            PromptUiAction::Cancel { .. } => {
                if matches!(
                    self.pending_local_prompt,
                    Some(
                        PendingLocalPrompt::TaskInputString { .. }
                            | PendingLocalPrompt::TaskInputPick { .. }
                    )
                ) {
                    self.cancel_task_input_prompt();
                } else if matches!(
                    self.pending_local_prompt,
                    Some(
                        PendingLocalPrompt::RemoteSshAuthHostKeyPick
                            | PendingLocalPrompt::RemoteSshAuthInput
                    )
                ) {
                    self.submit_ssh_auth_response(None);
                }
                self.pending_local_prompt = None;
            }
            PromptUiAction::SubmitQuickPick { value, .. } => {
                let state = self.pending_local_prompt.take();
                match state {
                    Some(PendingLocalPrompt::TaskRunPick)
                    | Some(PendingLocalPrompt::TaskBuildPick)
                    | Some(PendingLocalPrompt::TaskTestPick) => {
                        if let Some(label) = value.get("label").and_then(|v| v.as_str()) {
                            self.run_task_by_label(label);
                        }
                    }
                    Some(PendingLocalPrompt::TaskTerminatePick) => {
                        if let Some(eid) = value.get("execId").and_then(|v| v.as_str()) {
                            let _ = self.task_runner.terminate_execution(eid);
                            self.poll_tasks();
                        }
                    }
                    Some(PendingLocalPrompt::TaskRestartPick) => {
                        if let Some(eid) = value.get("execId").and_then(|v| v.as_str()) {
                            let ctx = self.build_task_variable_context();
                            let _ = self.task_runner.restart_execution(eid, &ctx);
                            self.poll_tasks();
                        }
                    }
                    Some(PendingLocalPrompt::GitCheckoutPick) => {
                        if value.get("kind").and_then(|v| v.as_str()) == Some("createBranch") {
                            self.handle_git_command("git.branch");
                        } else if let Some(target) = value
                            .get("target")
                            .or_else(|| value.get("label"))
                            .and_then(|v| v.as_str())
                        {
                            if let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned()
                            {
                                match backend.checkout(target) {
                                    Ok(()) => self.after_git_ref_mutation(),
                                    Err(err) => {
                                        self.view.scm_view.status_message = Some(err.to_string());
                                    }
                                }
                            }
                        }
                    }
                    Some(PendingLocalPrompt::GitDeleteBranchPick) => {
                        if let Some(name) = value.get("label").and_then(|v| v.as_str()) {
                            if let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned()
                            {
                                if let Err(err) = backend.delete_branch(name, false) {
                                    self.view.scm_view.status_message = Some(err.to_string());
                                } else {
                                    self.after_git_ref_mutation();
                                }
                            }
                        }
                    }
                    Some(PendingLocalPrompt::GitDeleteTagPick) => {
                        if let Some(name) = value.get("label").and_then(|v| v.as_str()) {
                            if let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned()
                            {
                                if let Err(err) = backend.delete_tag(name) {
                                    self.view.scm_view.status_message = Some(err.to_string());
                                } else {
                                    self.after_git_ref_mutation();
                                }
                            }
                        }
                    }
                    Some(PendingLocalPrompt::GitStashPopPick)
                    | Some(PendingLocalPrompt::GitStashApplyPick)
                    | Some(PendingLocalPrompt::GitStashDropPick) => {
                        let idx = value
                            .get("stashIndex")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as usize;
                        if let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned() {
                            let res = match state {
                                Some(PendingLocalPrompt::GitStashPopPick) => backend.stash_pop(idx),
                                Some(PendingLocalPrompt::GitStashApplyPick) => {
                                    backend.stash_apply(idx)
                                }
                                _ => backend.stash_drop(idx),
                            };
                            if let Err(err) = res {
                                self.view.scm_view.status_message = Some(err.to_string());
                            } else {
                                self.after_git_ref_mutation();
                            }
                        }
                    }
                    Some(PendingLocalPrompt::RemoteMenuPick) => {
                        if let Some(cmd) = value.get("command").and_then(|v| v.as_str()) {
                            let cmd = cmd.to_string();
                            self.handle_remote_command(&cmd);
                        }
                    }
                    Some(PendingLocalPrompt::RemoteSshHostPick) => {
                        if value.get("kind").and_then(|v| v.as_str()) == Some("input") {
                            self.pending_local_prompt = Some(PendingLocalPrompt::RemoteSshHostInput);
                            self.view.prompt_overlay.open_local_input_box(
                                "remote.sshHost",
                                Some("Remote-SSH: Add New SSH Host".to_string()),
                                Some("Enter SSH Connection Command".to_string()),
                                Some("ssh user@host -p 22".to_string()),
                                None,
                            );
                        } else if let Some(host) = value.get("host").and_then(|v| v.as_str()) {
                            self.request_remote(crate::remote::RemoteRequest::ConnectSsh {
                                host: host.to_string(),
                            });
                        }
                    }
                    Some(PendingLocalPrompt::TaskInputPick { input_id }) => {
                        if let Some(answer) = value
                            .get("value")
                            .or_else(|| value.get("label"))
                            .and_then(|v| v.as_str())
                        {
                            self.complete_task_input_prompt(input_id, answer.to_string());
                        }
                    }
                    Some(PendingLocalPrompt::RemoteContainerPick) => {
                        if let Some(name) = value.get("container").and_then(|v| v.as_str()) {
                            self.request_remote(crate::remote::RemoteRequest::AttachContainer {
                                container: name.to_string(),
                            });
                        }
                    }
                    Some(PendingLocalPrompt::RemoteWslDistroPick) => {
                        if let Some(distro) = value
                            .get("distro")
                            .or_else(|| value.get("label"))
                            .and_then(|v| v.as_str())
                        {
                            self.request_remote(crate::remote::RemoteRequest::ConnectWsl {
                                distro: Some(distro.to_string()),
                            });
                        }
                    }
                    Some(PendingLocalPrompt::RemoteComposePick) => {
                        let folder = value.get("folder").and_then(|v| v.as_str());
                        let config_file = value.get("configFile").and_then(|v| v.as_str());
                        let service = value.get("service").and_then(|v| v.as_str());
                        if let (Some(f), Some(c), Some(s)) = (folder, config_file, service) {
                            self.request_remote(
                                crate::remote::RemoteRequest::OpenComposeContainer {
                                    folder: PathBuf::from(f),
                                    config_file: PathBuf::from(c),
                                    service: s.to_string(),
                                },
                            );
                        }
                    }
                    Some(PendingLocalPrompt::RemoteSshAuthHostKeyPick) => {
                        let choice = value
                            .get("choice")
                            .or_else(|| value.get("label"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        self.submit_ssh_auth_response(choice);
                    }
                    other => {
                        if let Some(remaining) =
                            self.handle_parity_local_quick_pick(other, &value)
                        {
                            self.handle_phase6_local_prompt(
                                Some(remaining),
                                PromptUiAction::SubmitQuickPick {
                                    id: String::new(),
                                    value,
                                },
                            );
                        }
                    }
                }
            }
            PromptUiAction::SubmitInputBox { value, .. } => {
                let state = self.pending_local_prompt.take();
                let trimmed = value.trim();
                match state {
                    Some(PendingLocalPrompt::GitCreateBranchInput) => {
                        if !trimmed.is_empty() {
                            if let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned()
                            {
                                if let Err(err) = backend.create_branch(trimmed, true) {
                                    self.view.scm_view.status_message = Some(err.to_string());
                                } else {
                                    self.after_git_ref_mutation();
                                }
                            }
                        }
                    }
                    Some(PendingLocalPrompt::GitCreateTagNameInput) => {
                        if !trimmed.is_empty() {
                            self.pending_local_prompt =
                                Some(PendingLocalPrompt::GitCreateTagMessageInput {
                                    tag_name: trimmed.to_string(),
                                });
                            self.view.prompt_overlay.open_local_input_box(
                                "git.createTagMsg",
                                Some(format!("Tag '{}' Message", trimmed)),
                                Some("Optional annotation message (leave empty for lightweight tag)".to_string()),
                                Some("Release notes".to_string()),
                                None,
                            );
                        }
                    }
                    Some(PendingLocalPrompt::GitCreateTagMessageInput { tag_name }) => {
                        if let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned() {
                            let msg = (!trimmed.is_empty()).then_some(trimmed);
                            if let Err(err) = backend.create_tag(&tag_name, msg) {
                                self.view.scm_view.status_message = Some(err.to_string());
                            } else {
                                self.after_git_ref_mutation();
                            }
                        }
                    }
                    Some(PendingLocalPrompt::GitStashMessageInput { include_untracked }) => {
                        if let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned() {
                            let msg = (!trimmed.is_empty()).then_some(trimmed);
                            if let Err(err) = backend.stash_push(msg, include_untracked) {
                                self.view.scm_view.status_message = Some(err.to_string());
                            } else {
                                self.after_git_ref_mutation();
                            }
                        }
                    }
                    Some(PendingLocalPrompt::RemoteSshHostInput) => {
                        match crate::remote::parse_ssh_destination(trimmed) {
                            Some(host) => {
                                self.request_remote(crate::remote::RemoteRequest::ConnectSsh { host })
                            }
                            None if !trimmed.is_empty() => {
                                self.view.notifications.push_builtin_info(
                                    "builtin:remoteSshInvalid",
                                    &format!("'{trimmed}' is not a valid SSH destination (expected user@host[:port])."),
                                    &[],
                                );
                            }
                            None => {}
                        }
                    }
                    Some(PendingLocalPrompt::ForwardPortInput) => match trimmed.parse::<u16>() {
                        Ok(port) if port != 0 => {
                            self.request_remote(crate::remote::RemoteRequest::ForwardPort { port })
                        }
                        _ if !trimmed.is_empty() => {
                            self.view.notifications.push_builtin_info(
                                "builtin:forwardPortInvalid",
                                &format!("'{trimmed}' is not a port number (1-65535)."),
                                &[],
                            );
                        }
                        _ => {}
                    },
                    Some(PendingLocalPrompt::TaskInputString { input_id }) => {
                        self.complete_task_input_prompt(input_id, value);
                    }
                    Some(PendingLocalPrompt::SimpleBrowserUrlInput) => {
                        if !trimmed.is_empty() {
                            self.open_simple_browser(Some(trimmed));
                        }
                    }
                    Some(PendingLocalPrompt::RemoteSshAuthInput) => {
                        self.submit_ssh_auth_response(Some(value));
                    }
                    Some(PendingLocalPrompt::RemoteInstallVsixInput) => {
                        if !trimmed.is_empty() {
                            self.request_remote(
                                crate::remote::RemoteRequest::InstallRemoteExtension {
                                    vsix_path: PathBuf::from(trimmed),
                                    force: false,
                                },
                            );
                        }
                    }
                    Some(PendingLocalPrompt::RemoteTunnelInput) => {
                        if let Some(rest) = trimmed.strip_prefix("tls+") {
                            match crate::remote::parse_tunnel_target(rest) {
                                Some((host, port)) => self.request_remote(
                                    crate::remote::RemoteRequest::ConnectTlsTunnel {
                                        host,
                                        port,
                                        pinned_sha256: None,
                                    },
                                ),
                                None => {
                                    self.view.notifications.push_builtin_info(
                                        "builtin:remoteTunnelInvalid",
                                        &format!("'{trimmed}' is not a valid TLS tunnel address (expected tls+host:port)."),
                                        &[],
                                    );
                                }
                            }
                        } else {
                            match crate::remote::parse_tunnel_target(trimmed) {
                                Some((host, port)) => self.request_remote(
                                    crate::remote::RemoteRequest::ConnectTunnel { host, port },
                                ),
                                None if !trimmed.is_empty() => {
                                    self.view.notifications.push_builtin_info(
                                        "builtin:remoteTunnelInvalid",
                                        &format!("'{trimmed}' is not a valid tunnel address (expected host:port or tls+host:port)."),
                                        &[],
                                    );
                                }
                                None => {}
                            }
                        }
                    }
                    Some(PendingLocalPrompt::TerminalRenameInput { terminal_id }) => {
                        let new_title = (!trimmed.is_empty()).then(|| trimmed.to_string());
                        self.view
                            .terminal_panel
                            .rename_terminal(&terminal_id, new_title);
                        self.drain_terminal_panel_events();
                        self.sync_editor_terminal_tabs();
                    }
                    other => {
                        if let Some(remaining) =
                            self.handle_parity_local_input_box(other, &value)
                        {
                            self.handle_phase6_local_prompt(
                                Some(remaining),
                                PromptUiAction::SubmitInputBox {
                                    id: String::new(),
                                    value,
                                },
                            );
                        }
                    }
                }
            }
            PromptUiAction::SelectQuickPickItem { .. }
            | PromptUiAction::ValidateInput { .. }
            | PromptUiAction::QuickInputValueChanged { .. } => {}
        }
    }

    fn after_git_ref_mutation(&mut self) {
        let _ = self.view.refresh_scm();
        self.view.scm_view.refresh_graph_and_sync_status();
        self.view.sync_scm_status_bar();
        self.invalidate_git_caches();
        let active_paths: Vec<PathBuf> = self
            .view
            .editor_area
            .editors
            .keys()
            .map(|u| rustcode_platform::file_uri_to_path(u))
            .collect();
        for p in active_paths {
            let _ = self.refresh_open_file_from_disk(&p);
        }
        self.sync_active_editor_git_gutter();
        self.sync_git_blame_and_timeline();
        self.sync_live_status_bar_items();
    }

    pub fn open_merge_editor_for_path(&mut self, path: &Path) {
        let repo_root = self.view.scm_view.repo.root.clone();
        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
        let rel = rustcode_platform::path_strip_prefix(&cleaned, &repo_root).unwrap_or(cleaned);
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        let model = if let Some(backend) = self.view.scm_view.git_backend.as_ref() {
            match MergeEditorModel::open_with_backend(backend.as_ref(), &repo_root, &rel_str) {
                Ok(m) => m,
                Err(_) => {
                    let abs = repo_root.join(&rel);
                    let txt = std::fs::read_to_string(&abs).unwrap_or_default();
                    MergeEditorModel::from_conflict_text(abs, rel_str.clone(), &txt)
                }
            }
        } else {
            let abs = repo_root.join(&rel);
            let txt = std::fs::read_to_string(&abs).unwrap_or_default();
            MergeEditorModel::from_conflict_text(abs, rel_str.clone(), &txt)
        };

        let uri = format!("merge://{}", rel_str);
        let file_name = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("conflict");
        let title = format!("{} (Merge)", file_name);
        self.view
            .editor_area
            .open_merge_editor(&uri, &title, MergeEditorView::new(model));
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_focus_context_keys();
    }

    fn complete_active_merge_editor(&mut self) {
        let Some(backend) = self.view.scm_view.git_backend.as_ref().cloned() else {
            return;
        };
        let result = if let Some(mv) = self.view.editor_area.active_merge_editor_mut() {
            mv.reconcile_result_editor_edits();
            mv.model
                .complete_merge(backend.as_ref())
                .map(|()| mv.model.file_path.clone())
        } else {
            return;
        };
        match result {
            Ok(file_path) => {
                self.after_git_ref_mutation();
                let _ = self.refresh_open_file_from_disk(&file_path);
            }
            Err(err) => {
                self.view.scm_view.status_message = Some(err.to_string());
            }
        }
    }

    pub fn handle_merge_command(&mut self, command_id: &str, conflict_arg: Option<usize>) {
        match command_id {
            "merge.openMergeEditor" => {
                if let Some(tab) = self.view.editor_area.model.current_group_ref().active_tab() {
                    let p = rustcode_platform::file_uri_to_path(&tab.uri);
                    self.open_merge_editor_for_path(&p);
                }
                return;
            }
            "mergeEditor.acceptMerge" => {
                self.complete_active_merge_editor();
                return;
            }
            _ => {}
        }

        if let Some(mv) = self.view.editor_area.active_merge_editor_mut() {
            let cid = conflict_arg.or(mv.model.active_conflict).unwrap_or(0);
            match command_id {
                "merge-conflict.accept.current" => {
                    let _ = mv.model.set_resolution(cid, ConflictResolution::AcceptCurrent);
                    mv.sync_result_editor_from_model();
                }
                "merge-conflict.accept.incoming" => {
                    let _ = mv.model.set_resolution(cid, ConflictResolution::AcceptIncoming);
                    mv.sync_result_editor_from_model();
                }
                "merge-conflict.accept.both" => {
                    let _ = mv.model.set_resolution(cid, ConflictResolution::AcceptBoth);
                    mv.sync_result_editor_from_model();
                }
                "merge-conflict.accept.all-current" => {
                    mv.model.accept_all_current();
                    mv.sync_result_editor_from_model();
                }
                "merge-conflict.accept.all-incoming" => {
                    mv.model.accept_all_incoming();
                    mv.sync_result_editor_from_model();
                }
                "merge-conflict.next" => {
                    mv.model.next_unresolved();
                }
                "merge-conflict.previous" => {
                    mv.model.previous_unresolved();
                }
                "merge-conflict.compare" => {
                    mv.emit_compare_for_conflict(cid);
                    if let Some(MergeEditorAction::CompareConflict {
                        relative_path,
                        current_label,
                        incoming_label,
                        current_text,
                        incoming_text,
                    }) = mv.take_last_action()
                    {
                        let uri = format!("merge-compare://{}", relative_path);
                        let title = format!("{} ({} ↔ {})", relative_path, current_label, incoming_label);
                        self.view
                            .editor_area
                            .open_diff(&uri, &title, &current_text, &incoming_text);
                    }
                }
                _ => {}
            }
            return;
        }

        let active_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());

        let (text, cursor_line) = if let Some(ed) = self.view.editor_area.active_editor() {
            (ed.text(), ed.cursor_state.primary().active.line)
        } else {
            return;
        };

        let parsed = parse_merge_conflicts(&text);
        if parsed.regions.is_empty() {
            return;
        }

        let target_idx = conflict_arg
            .filter(|&i| i < parsed.regions.len())
            .or_else(|| {
                parsed
                    .regions
                    .iter()
                    .find(|r| r.range.contains_line(cursor_line))
                    .map(|r| r.id)
            })
            .unwrap_or(0);

        match command_id {
            "merge-conflict.next" => {
                let next_region = parsed
                    .regions
                    .iter()
                    .find(|r| r.header_line > cursor_line)
                    .unwrap_or(&parsed.regions[0]);
                let line = next_region.header_line;
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.cursor_state.clear_secondary_cursors();
                    ed.cursor_state.set_primary(Position::new(line, 0));
                    ed.ensure_line_visible(line);
                }
            }
            "merge-conflict.previous" => {
                let prev_region = parsed
                    .regions
                    .iter()
                    .rev()
                    .find(|r| r.header_line < cursor_line)
                    .unwrap_or_else(|| parsed.regions.last().unwrap());
                let line = prev_region.header_line;
                if let Some(ed) = self.view.editor_area.active_editor_mut() {
                    ed.cursor_state.clear_secondary_cursors();
                    ed.cursor_state.set_primary(Position::new(line, 0));
                    ed.ensure_line_visible(line);
                }
            }
            "merge-conflict.compare" => {
                let region = &parsed.regions[target_idx];
                let cur_label = if region.current_label.is_empty() {
                    "Current"
                } else {
                    region.current_label.as_str()
                };
                let inc_label = if region.incoming_label.is_empty() {
                    "Incoming"
                } else {
                    region.incoming_label.as_str()
                };
                let diff_uri = format!(
                    "merge-compare://{}#conflict-{}",
                    active_uri.as_deref().unwrap_or("buffer"),
                    region.id
                );
                let title = format!("{} ↔ {} (Conflict {})", cur_label, inc_label, region.id + 1);
                self.view.editor_area.open_diff(
                    &diff_uri,
                    &title,
                    &region.current_text,
                    &region.incoming_text,
                );
                self.view.focused_region = FocusedRegion::Editor;
            }
            "merge-conflict.accept.current"
            | "merge-conflict.accept.incoming"
            | "merge-conflict.accept.both" => {
                let res = match command_id {
                    "merge-conflict.accept.current" => ConflictResolution::AcceptCurrent,
                    "merge-conflict.accept.incoming" => ConflictResolution::AcceptIncoming,
                    _ => ConflictResolution::AcceptBoth,
                };
                if let Some((updated, landing_line)) = resolve_conflict_in_text(&text, target_idx, &res) {
                    if let Some(ed) = self.view.editor_area.active_editor_mut() {
                        replace_editor_buffer_text(ed, &updated);
                        ed.cursor_state.set_primary(Position::new(landing_line, 0));
                    }
                    self.sync_document_lifecycle();
                }
            }
            "merge-conflict.accept.all-current" | "merge-conflict.accept.all-incoming" => {
                let res = if command_id == "merge-conflict.accept.all-current" {
                    ConflictResolution::AcceptCurrent
                } else {
                    ConflictResolution::AcceptIncoming
                };
                if let Some(updated) = resolve_all_conflicts_in_text(&text, &res) {
                    if let Some(ed) = self.view.editor_area.active_editor_mut() {
                        replace_editor_buffer_text(ed, &updated);
                        ed.cursor_state.set_primary(Position::new(0, 0));
                    }
                    self.sync_document_lifecycle();
                }
            }
            _ => {}
        }
    }

    /// Return the number of currently tracked open documents in the lifecycle cache.
    pub fn tracked_document_count(&self) -> usize {
        self.tracked_documents.len()
    }

    /// Return the total number of live editor views (primary + split panes).
    pub fn live_editor_count(&self) -> usize {
        self.view.editor_area.editor_count()
    }

    /// Return the number of open terminal instances in the terminal panel.
    pub fn live_terminal_count(&self) -> usize {
        self.view.terminal_panel.manager.terminal_count()
    }

    /// Return the total number of extension-scoped disposables held by this window.
    pub fn extension_disposable_count(&self) -> usize {
        self.extension_disposables
            .values()
            .map(|store| store.item_count())
            .sum()
    }

    /// Return the number of listeners registered on `ConfigurationService::on_did_change`.
    pub fn config_listener_count(&self) -> usize {
        self.config.on_did_change.listener_count()
    }

    /// Return the number of commands currently registered on this window's registry.
    pub fn command_count(&self) -> usize {
        self.commands.command_count()
    }
}

fn replace_editor_buffer_text(ed: &mut rustcode_editor::EditorView, new_text: &str) -> bool {
    let end_pos = {
        let buf = ed.buffer.read();
        let (l, c) = buf.offset_to_position(buf.len());
        Position::new(l, c)
    };
    ed.apply_text_edits(&[RangeEdit {
        range: Range::new(Position::new(0, 0), end_pos),
        new_text: new_text.to_string(),
    }])
}

/// Output line for a language server that didn't start: the program's own reason (what it
/// printed, such as rustup's "Unknown binary 'rust-analyzer'"), with a hint when it isn't
/// installed. For rust-analyzer missing from the rustup toolchain the hint is
/// `rustup component add rust-analyzer`.
fn lsp_start_failure_message(command: &str, reason: &str) -> String {
    let reason = reason
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.strip_prefix("error: ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join(" ");
    let reason = reason.trim_end_matches('.');
    let lower = reason.to_ascii_lowercase();
    let is_rust_analyzer = Path::new(command)
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("rust-analyzer"));
    let rustup_component_missing = is_rust_analyzer
        && (lower.contains("unknown binary")
            || lower.contains("rustup component add")
            || (lower.contains("not installed") && lower.contains("toolchain")));
    let not_found = lower.contains("not found")
        || lower.contains("cannot find")
        || lower.contains("os error 2")
        || lower.contains("no such file");
    if rustup_component_missing {
        if lower.contains("rustup component add") {
            format!("[error] Couldn't start {command}: {reason}.")
        } else {
            format!(
                "[error] Couldn't start {command}: {reason}. Install it with \
                 `rustup component add rust-analyzer`, then reopen the file."
            )
        }
    } else if not_found {
        format!(
            "[error] Couldn't start {command}: {reason}. Install {command} or add it to PATH, \
             then reopen the file."
        )
    } else {
        format!("[error] Couldn't start {command}: {reason}")
    }
}

/// Output line for a language whose server isn't installed but which RustCode's built-in
/// support covers (hand-test note L1): what is missing and how to get it.
fn lsp_builtin_fallback_message(command: &str, language_id: &str) -> String {
    let (languages, install) = match command {
        "typescript-language-server" => (
            "JavaScript and TypeScript".to_string(),
            "install it with `npm install -g typescript-language-server typescript`".to_string(),
        ),
        "vscode-css-language-server" => (
            "CSS, SCSS and Less".to_string(),
            "install it with `npm install -g vscode-langservers-extracted`".to_string(),
        ),
        "vscode-html-language-server" => (
            "HTML".to_string(),
            "install it with `npm install -g vscode-langservers-extracted`".to_string(),
        ),
        "vscode-json-language-server" => (
            "JSON".to_string(),
            "install it with `npm install -g vscode-langservers-extracted`".to_string(),
        ),
        _ => (
            crate::statusbar::pickers::language_display_name(language_id),
            format!("install {command} or add it to PATH"),
        ),
    };
    format!(
        "[info] {command} isn't installed, so {languages} files use RustCode's built-in \
         language support. For full language features, {install}, then reopen the file."
    )
}

/// Readable title for a command with no registered title, instead of its raw id
/// (hand-test note U1): `undoWorkspaceEdit` -> "Undo Workspace Edit",
/// `workbench.view.debug` -> "View: Show Debug".
pub(crate) fn humanize_command_id(cmd_id: &str) -> String {
    let words = |segment: &str| -> String {
        let mut out = String::new();
        let mut prev_lower = false;
        for c in segment.chars() {
            if c == '_' || c == '-' {
                out.push(' ');
                prev_lower = false;
                continue;
            }
            if c.is_uppercase() && prev_lower {
                out.push(' ');
            }
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
            if out.is_empty() || out.ends_with(' ') {
                out.extend(c.to_uppercase());
            } else {
                out.push(c);
            }
        }
        out
    };
    if let Some(view) = cmd_id.strip_prefix("workbench.view.") {
        return format!("View: Show {}", words(view.rsplit('.').next().unwrap_or(view)));
    }
    let last = cmd_id.rsplit('.').next().unwrap_or(cmd_id);
    words(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyCode, KeyEvent, MockRenderSurface};

    /// Hand-test bug C1: non-UTF-8 and binary files must never open as an empty buffer, and
    /// editing + saving a Latin-1 file must keep every byte the user did not touch.
    #[test]
    fn test_open_non_utf8_and_binary_files_never_empty_and_save_keeps_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let latin1 = dir.path().join("latin1-crlf.txt");
        let latin1_bytes: Vec<u8> = b"caf\xe9\r\nna\xefve\r\n".to_vec();
        std::fs::write(&latin1, &latin1_bytes).unwrap();
        let utf16 = dir.path().join("utf16.txt");
        let mut utf16_bytes = vec![0xFF, 0xFE];
        for u in "hello UTF-16".encode_utf16() {
            utf16_bytes.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&utf16, &utf16_bytes).unwrap();
        let png = dir.path().join("pic.png");
        let png_bytes: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D];
        std::fs::write(&png, &png_bytes).unwrap();

        // Through the view (Explorer, search results, Quick Open...).
        let mut window = WorkbenchWindow::default();
        let utf16_uri = rustcode_platform::path_to_file_uri(&utf16);
        assert!(window.view.open_path_in_editor(&utf16_uri, "utf16.txt", &utf16, false));
        let ed = window.view.editor_area.any_editor_for_uri(&utf16_uri).unwrap();
        assert_eq!(ed.text(), "hello UTF-16");
        assert_eq!(
            ed.document.as_ref().unwrap().read().encoding(),
            rustcode_editor::TextEncoding::Utf16Le
        );

        // A picture opens in the image preview (F1), never as an editable text buffer.
        let png_uri = rustcode_platform::path_to_file_uri(&png);
        assert!(window.view.open_path_in_editor(&png_uri, "pic.png", &png, false));
        assert!(window.view.editor_area.any_editor_for_uri(&png_uri).is_none());
        assert!(window.view.editor_area.image_previews.contains_key(&png_uri));

        // Other binary files open in the read-only hex viewer.
        let bin = dir.path().join("binary.bin");
        std::fs::write(&bin, [0u8, 1, 2, 3, 0xFF, 0]).unwrap();
        let bin_uri = rustcode_platform::path_to_file_uri(&bin);
        assert!(window.view.open_path_in_editor(&bin_uri, "binary.bin", &bin, false));
        let doc = window.view.editor_area.any_editor_for_uri(&bin_uri).unwrap();
        let doc = doc.document.as_ref().unwrap().read();
        assert!(doc.is_binary && doc.is_read_only);
        drop(doc);

        // Through the window (open file, show document, jump to diagnostic...).
        assert!(window.open_path(&latin1, false));
        let latin1_uri = rustcode_platform::path_to_file_uri(&latin1);
        let text = window
            .view
            .editor_area
            .any_editor_for_uri(&latin1_uri)
            .unwrap()
            .text();
        assert!(text.starts_with("caf\u{e9}"), "opened as {text:?}");
        window
            .view
            .editor_area
            .for_each_editor_for_uri_mut(&latin1_uri, |ed| {
                if let Some(doc) = &ed.document {
                    let mut d = doc.write();
                    let len = d.buffer.read().len();
                    d.buffer.write().insert(len, "a");
                    d.mark_edited();
                }
            });
        assert!(window.save_active_file());
        let mut expected = latin1_bytes.clone();
        expected.push(b'a');
        assert_eq!(std::fs::read(&latin1).unwrap(), expected);
    }

    /// Hand-test bug C3: a single-line JSON file of about 1 MB froze the app (bracket colours,
    /// the minimap and text drawing all walked the whole line, some of them quadratically).
    /// Frames must stay fast, before and after `End` moves the caret to the far end.
    #[test]
    fn test_long_single_line_file_renders_without_freezing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("longline.json");
        let mut text = String::from("[");
        let mut i = 0;
        while text.len() < 300_000 {
            text.push_str(&format!("{{\"id\":{i},\"tags\":[\"a\",\"b\"]}},"));
            i += 1;
        }
        text.push_str("{}]");
        std::fs::write(&path, &text).unwrap();

        let mut window = WorkbenchWindow::default();
        let mut surface = MockRenderSurface::new(1280.0, 800.0);
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        assert!(window.open_path(&path, false));
        let budget = std::time::Duration::from_secs(10);
        let t = std::time::Instant::now();
        window.render(&mut surface);
        assert!(t.elapsed() < budget, "first frame took {:?}", t.elapsed());
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::End, Modifiers::none())),
            bounds,
        );
        let t = std::time::Instant::now();
        window.render(&mut surface);
        assert!(t.elapsed() < budget, "frame after End took {:?}", t.elapsed());
        let pos = window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .primary_position();
        assert_eq!(pos.column, text.len());
        // The view follows the caret sideways (Iteration 2 note C3), and each further move
        // stays quick.
        let scroll_left = window.view.editor_area.active_editor().unwrap().scroll_left;
        assert!(scroll_left > 250_000.0, "scroll_left {scroll_left}");
        for key in [KeyCode::ArrowLeft, KeyCode::ArrowLeft, KeyCode::ArrowRight] {
            let t = std::time::Instant::now();
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(key, Modifiers::none())),
                bounds,
            );
            window.render(&mut surface);
            assert!(t.elapsed() < budget, "move took {:?}", t.elapsed());
        }
        let pos = window.view.editor_area.active_editor().unwrap().primary_position();
        assert_eq!(pos.column, text.len() - 1);
    }

    /// Iteration 2 note E10: Go to Line shows the typed line before Enter, highlighted, and
    /// Escape puts the view back.
    #[test]
    fn test_goto_line_previews_and_highlights_the_typed_line() {
        let text: String = (1..=300).map(|i| format!("line {i}\n")).collect();
        let mut window = WorkbenchWindow::default();
        let mut surface = MockRenderSurface::new(1280.0, 800.0);
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        window.open_file("file:///goto.txt", "goto.txt", &text, false);
        window.render(&mut surface);
        let key = |window: &mut WorkbenchWindow, code: KeyCode| {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(code, Modifiers::none())),
                bounds,
            );
        };
        fn editor(window: &WorkbenchWindow) -> &rustcode_editor::view::EditorView {
            window.view.editor_area.active_editor().unwrap()
        }
        assert_eq!(editor(&window).scroll_top, 0.0);

        window.open_goto_line();
        assert!(window.view.is_command_palette_open);
        for c in "280".chars() {
            key(&mut window, KeyCode::Char(c));
        }
        let ed = editor(&window);
        assert_eq!(ed.range_highlight, Some((279, 279)));
        assert!(ed.scroll_top > 200.0, "line 280 revealed: {}", ed.scroll_top);
        // The cursor does not move until the line is picked.
        assert_eq!(ed.primary_position(), rustcode_editor::Position::new(0, 0));
        // The highlight is drawn while the palette has focus.
        window.render(&mut surface);
        key(&mut window, KeyCode::Backspace);
        assert_eq!(editor(&window).range_highlight, Some((27, 27)));

        key(&mut window, KeyCode::Escape);
        assert!(!window.view.is_command_palette_open);
        let ed = editor(&window);
        assert_eq!(ed.range_highlight, None);
        assert_eq!(ed.scroll_top, 0.0);
        assert_eq!(ed.primary_position(), rustcode_editor::Position::new(0, 0));

        // Enter goes to the line and takes the highlight away.
        window.open_goto_line();
        for c in "28".chars() {
            key(&mut window, KeyCode::Char(c));
        }
        key(&mut window, KeyCode::Enter);
        let ed = editor(&window);
        assert_eq!(ed.range_highlight, None);
        assert_eq!(ed.primary_position().line, 27);
    }

    /// Hand-test note F2: Markdown preview is reachable from the palette and opens.
    #[test]
    fn test_markdown_preview_command_is_registered_and_opens() {
        let mut window = WorkbenchWindow::default();
        assert!(window.commands.has_command("markdown.showPreview"));
        assert!(window.commands.has_command("markdown.showPreviewToSide"));
        window.open_file("file:///notes/readme.md", "readme.md", "# Title\n\nHello\n", false);
        window.handle_builtin_command_effects("markdown.showPreview");
        assert!(window
            .view
            .editor_area
            .markdown_previews
            .keys()
            .any(|k| k.ends_with("file:///notes/readme.md")));
    }

    #[test]
    fn test_humanize_command_ids_for_palette() {
        assert_eq!(humanize_command_id("undoWorkspaceEdit"), "Undo Workspace Edit");
        assert_eq!(humanize_command_id("actions.find"), "Find");
        assert_eq!(humanize_command_id("workbench.view.debug"), "View: Show Debug");
        assert_eq!(
            WorkbenchWindow::format_command_palette_label("workbench.action.closeAllEditors"),
            "View: Close All Editors"
        );
    }

    #[tokio::test]
    async fn test_format_document_without_formatter_says_so() {
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::LspClientManager;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.js");
        std::fs::write(&path, "function  a( ){return 1}\n").unwrap();
        let bridge = Arc::new(LanguageFeatureBridge::new(
            Arc::new(ProviderRegistry::new()),
            Arc::new(RpcBridge::new()),
            Arc::new(LspClientManager::new()),
        ));
        let mut window = WorkbenchWindow::default().with_language_bridge(bridge);
        assert!(window.open_path(&path, false));
        window.handle_builtin_command_effects("editor.action.formatDocument");
        let message = "There is no formatter for 'javascript' files installed.";
        let mut shown = false;
        for _ in 0..50 {
            tokio::task::yield_now().await;
            window.drain_pending_lsp_results();
            if window
                .view
                .notifications
                .notifications()
                .iter()
                .any(|n| n.message == message)
            {
                shown = true;
                break;
            }
        }
        assert!(shown, "Format Document must say that no formatter is installed");
    }

    #[tokio::test]
    async fn test_format_document_with_builtin_formatter_stays_quiet() {
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::LspClientManager;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        std::fs::write(&path, "{\n  \"a\": 1\n}\n").unwrap();
        let bridge = Arc::new(LanguageFeatureBridge::new(
            Arc::new(ProviderRegistry::new()),
            Arc::new(RpcBridge::new()),
            Arc::new(LspClientManager::new()),
        ));
        let mut window = WorkbenchWindow::default().with_language_bridge(bridge);
        assert!(window.open_path(&path, false));
        window.handle_builtin_command_effects("editor.action.formatDocument");
        for _ in 0..20 {
            tokio::task::yield_now().await;
            window.drain_pending_lsp_results();
        }
        assert!(!window
            .view
            .notifications
            .notifications()
            .iter()
            .any(|n| n.message.contains("no formatter")));
    }

    fn has_notification(window: &WorkbenchWindow, message: &str) -> bool {
        window
            .view
            .notifications
            .notifications()
            .iter()
            .any(|n| n.message == message)
    }

    #[tokio::test]
    async fn test_rename_without_rename_provider_is_refused() {
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::LspClientManager;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "print(\"total = {}\")\n").unwrap();
        let bridge = Arc::new(LanguageFeatureBridge::new(
            Arc::new(ProviderRegistry::new()),
            Arc::new(RpcBridge::new()),
            Arc::new(LspClientManager::new()),
        ));
        let mut window = WorkbenchWindow::default().with_language_bridge(bridge);
        assert!(window.open_path(&path, false));
        window
            .view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(0, 9));
        window.handle_builtin_command_effects("editor.action.rename");
        let message = "The element can't be renamed.";
        for _ in 0..50 {
            tokio::task::yield_now().await;
            window.drain_pending_lsp_results();
            if has_notification(&window, message) {
                break;
            }
        }
        assert!(has_notification(&window, message));
        assert!(!window.view.editor_area.active_editor().unwrap().rename_input.is_visible);
    }

    #[test]
    fn test_rename_without_language_features_is_refused() {
        let mut window = WorkbenchWindow::default();
        window.open_file("file:///a.txt", "a.txt", "total = 1", false);
        window.handle_builtin_command_effects("editor.action.rename");
        assert!(has_notification(&window, "The element can't be renamed."));
        assert!(!window.view.editor_area.active_editor().unwrap().rename_input.is_visible);
    }

    #[test]
    fn test_css_colors_get_colour_decorator_boxes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("style.css");
        std::fs::write(&path, "a {\n  color: #ff6600;\n  border-color: rgb(0, 128, 255);\n}\n")
            .unwrap();
        let mut window = WorkbenchWindow::default();
        assert!(window.open_path(&path, false));
        let decorators = window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .color_decorators();
        assert_eq!(
            decorators,
            vec![
                (Position::new(1, 9), [255, 102, 0, 255]),
                (Position::new(2, 16), [0, 128, 255, 255]),
            ]
        );
        let mut surface = MockRenderSurface::new(1024.0, 768.0);
        let scene = window.render(&mut surface);
        let orange = scene.quads().into_iter().any(|q| {
            q.background.is_some_and(|c| {
                (c.r - 1.0).abs() < 0.01 && (c.g - 0.4).abs() < 0.01 && c.b.abs() < 0.01
            }) && q.bounds.width() < 20.0
        });
        assert!(orange, "a small #ff6600 box is drawn before the colour");
    }

    /// Hand-test note E2: undoing back to the saved text clears the unsaved dot.
    #[test]
    fn test_undo_to_saved_text_clears_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("style.css");
        std::fs::write(&path, "a {\n  color: red;\n}\n").unwrap();
        let mut window = WorkbenchWindow::default();
        assert!(window.open_path(&path, false));
        let uri = rustcode_platform::path_to_file_uri(&path);
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        window.view.focused_region = crate::workbench_view::FocusedRegion::Editor;
        for ch in "xy".chars() {
            window.dispatch_event(
                &InputEvent::KeyDown(
                    KeyEvent::new(KeyCode::Char(ch), Modifiers::none()).with_text(ch.to_string()),
                ),
                bounds,
            );
        }
        let dirty = |w: &WorkbenchWindow| {
            w.view
                .editor_area
                .any_editor_for_uri(&uri)
                .and_then(|e| e.document.as_ref().map(|d| d.read().is_dirty))
                .unwrap()
        };
        assert!(dirty(&window));
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        for _ in 0..4 {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('z'), ctrl)),
                bounds,
            );
        }
        assert_eq!(
            window.view.editor_area.any_editor_for_uri(&uri).unwrap().text(),
            "a {\n  color: red;\n}\n"
        );
        assert!(!dirty(&window), "undo back to the saved text must clear dirty");
        assert!(!window.view.editor_area.model.current_group_ref().active_tab().unwrap().is_dirty);
    }

    #[test]
    fn file_outside_a_trusted_folder_asks_open_restricted_or_cancel() {
        use crate::notifications::NotificationUiAction;
        use rustcode_platform::trust::WorkspaceTrustService;

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("project");
        std::fs::create_dir_all(&folder).unwrap();
        let outside = dir.path().join("notes.txt");
        std::fs::write(&outside, "hello\n").unwrap();
        let trust = WorkspaceTrustService::in_memory();
        trust.trust_folder(&folder.to_string_lossy()).unwrap();
        let mut window = WorkbenchWindow::default().with_trust_service(trust);
        window
            .config
            .update(
                "security.workspace.trust.untrustedFiles",
                serde_json::json!("prompt"),
                rustcode_platform::configuration::ConfigurationTarget::User,
            )
            .unwrap();
        window.open_workspace(&folder);
        assert!(window.is_workspace_trusted());
        let uri = rustcode_platform::path_to_file_uri(&outside);

        // The file waits on the dialog instead of opening behind an info toast.
        assert!(!window.open_path(&outside, false));
        assert!(window.view.notifications.has_modal());
        assert!(window.view.editor_area.any_editor_for_uri(&uri).is_none());
        window.handle_notification_action(NotificationUiAction::SelectAction {
            id: UNTRUSTED_FILE_PROMPT_ID.to_string(),
            action_title: UNTRUSTED_FILE_OPEN.to_string(),
        });
        assert!(!window.view.notifications.has_modal());
        assert!(window.view.editor_area.any_editor_for_uri(&uri).is_some());

        let other = dir.path().join("other.txt");
        std::fs::write(&other, "x\n").unwrap();
        assert!(!window.open_path(&other, false));
        window.handle_notification_action(NotificationUiAction::SelectAction {
            id: UNTRUSTED_FILE_PROMPT_ID.to_string(),
            action_title: UNTRUSTED_FILE_RESTRICTED.to_string(),
        });
        assert_eq!(window.pending_restricted_file_opens, vec![other.clone()]);

        assert!(!window.open_path(&other, false));
        window.handle_notification_action(NotificationUiAction::Dismiss {
            id: UNTRUSTED_FILE_PROMPT_ID.to_string(),
        });
        assert_eq!(window.pending_restricted_file_opens.len(), 1);
        let other_uri = rustcode_platform::path_to_file_uri(&other);
        assert!(window.view.editor_area.any_editor_for_uri(&other_uri).is_none());

        // With no folder open there is no trusted folder to be outside of: the file just opens.
        let mut empty = WorkbenchWindow::default()
            .with_trust_service(WorkspaceTrustService::in_memory());
        assert!(empty.open_path(&other, false));
        assert!(!empty.view.notifications.has_modal());
        assert!(empty.view.editor_area.any_editor_for_uri(&other_uri).is_some());
    }

    #[test]
    fn typing_a_css_property_name_suggests_it() {
        use rustcode_platform::render::MockRenderSurface;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("site.css");
        std::fs::write(&path, "a {\n  \n}\n").unwrap();
        let mut window = WorkbenchWindow::default();
        let mut surface = MockRenderSurface::new(1280.0, 800.0);
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        assert!(window.open_path(&path, false));
        window.render(&mut surface);
        window
            .view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .jump_to_position_and_unfold(Position::new(1, 2));
        for ch in ['d', 'i', 's'] {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
            window.drain_pending_lsp_results();
        }
        let editor = window.view.editor_area.active_editor().unwrap();
        assert_eq!(editor.text(), "a {\n  dis\n}\n");
        assert!(editor.autocomplete.is_visible);
        let labels: Vec<&str> = editor
            .autocomplete
            .filtered_items
            .iter()
            .map(|(item, _)| item.label.as_str())
            .collect();
        assert_eq!(labels.first().copied(), Some("display"), "{labels:?}");
    }

    #[test]
    fn explorer_select_for_compare_then_compare_with_selected_opens_a_diff() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("a.txt");
        let right = dir.path().join("b.txt");
        std::fs::write(&left, "one\n").unwrap();
        std::fs::write(&right, "two\n").unwrap();
        let mut window = WorkbenchWindow::default();
        window.open_workspace(dir.path());

        window.active_context_path = Some(left.clone());
        window.handle_builtin_command_effects("selectForCompare");
        assert_eq!(window.view.explorer.compare_source, Some(left.clone()));
        window.active_context_path = Some(right.clone());
        window.handle_builtin_command_effects("compareFiles");
        window.active_context_path = None;
        let tab = window
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .cloned()
            .unwrap();
        assert_eq!(tab.title, "a.txt \u{2194} b.txt");
        assert!(window.view.editor_area.diff_editors.contains_key(&tab.uri));

        // Copy then Paste through the Explorer menu commands duplicates the file.
        window.view.explorer.model.selected_path = Some(left.clone());
        window.handle_builtin_command_effects("filesExplorer.copy");
        assert!(window.view.explorer.can_paste());
        window.handle_builtin_command_effects("filesExplorer.paste");
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");
    }

    #[test]
    fn navigation_without_a_result_says_so_at_the_cursor() {
        let mut window = WorkbenchWindow::default();
        window.open_file("file:///w/math.rs", "math.rs", "fn add() {}\nadd();\n", false);
        let at_call = Position::new(1, 1);
        window
            .view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .jump_to_position_and_unfold(at_call);

        window.handle_builtin_command_effects("editor.action.revealDefinition");
        window.drain_pending_lsp_results();
        let editor = window.view.editor_area.active_editor().unwrap();
        assert_eq!(
            editor.visible_inline_message(),
            Some("No definition found for 'add'")
        );

        window.handle_builtin_command_effects("editor.action.goToReferences");
        window.drain_pending_lsp_results();
        let editor = window.view.editor_area.active_editor().unwrap();
        assert_eq!(
            editor.visible_inline_message(),
            Some("No references found for 'add'")
        );
    }

    #[test]
    fn test_toggle_word_wrap_minimap_and_close_all_editors() {
        let mut window = WorkbenchWindow::default();
        window.open_file("file:///a.rs", "a.rs", "fn a() {}\n", false);
        window.open_file("file:///b.rs", "b.rs", "fn b() {}\n", false);
        window.handle_builtin_command_effects("workbench.action.splitEditor");
        assert!(window.view.editor_area.tab_count() >= 2);

        let before_wrap = window.config.get::<String>("editor.wordWrap");
        window.handle_builtin_command_effects("editor.action.toggleWordWrap");
        let after_wrap = window.config.get::<String>("editor.wordWrap");
        assert_ne!(before_wrap, after_wrap);
        window.handle_builtin_command_effects("editor.action.toggleWordWrap");
        assert_eq!(window.config.get::<String>("editor.wordWrap").as_deref(), Some("off"));

        let minimap = window.config.get::<bool>("editor.minimap.enabled").unwrap_or(true);
        window.handle_builtin_command_effects("editor.action.toggleMinimap");
        assert_eq!(window.config.get::<bool>("editor.minimap.enabled"), Some(!minimap));

        window.handle_builtin_command_effects("workbench.action.closeAllEditors");
        assert_eq!(window.view.editor_area.tab_count(), 0);
        assert_eq!(window.live_editor_count(), 0);
        assert_eq!(
            WorkbenchWindow::format_command_palette_label("workbench.action.closeAllEditors"),
            "View: Close All Editors"
        );
    }

    #[test]
    fn test_window_observability_counts_return_to_baseline() {
        let mut window = WorkbenchWindow::new(
            ThemeService::new(),
            KeybindingService::new(),
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        assert_eq!(window.live_editor_count(), 0);
        assert_eq!(window.tracked_document_count(), 0);
        assert_eq!(window.live_terminal_count(), 1);
        assert_eq!(window.extension_disposable_count(), 0);

        window.open_file("file:///soak_check.rs", "soak_check.rs", "fn main() {}\n", false);
        assert_eq!(window.live_editor_count(), 1);
        assert_eq!(window.tracked_document_count(), 1);

        window.handle_builtin_command_effects("workbench.action.closeEditorsInGroup");
        assert_eq!(window.live_editor_count(), 0);
        assert_eq!(window.tracked_document_count(), 0);

        window.handle_builtin_command_effects("workbench.action.terminal.new");
        assert_eq!(window.live_terminal_count(), 2);
        window.handle_builtin_command_effects("workbench.action.terminal.kill");
        assert_eq!(window.live_terminal_count(), 1);
    }

    #[test]
    fn test_workbench_window_rendering_and_keybinding_dispatch() {
        let theme = ThemeService::new();
        let keybindings = KeybindingService::new();
        let commands = CommandRegistry::new();
        let context_keys = ContextKeyService::new();

        // Register built-in commands
        let _sub1 = commands.register("workbench.action.toggleSidebar", |_| {
            Ok(serde_json::json!({ "toggled": true }))
        });
        let _sub2 = commands.register("workbench.action.showCommands", |_| {
            Ok(serde_json::json!({ "palette": true }))
        });

        // Load keybinding Ctrl+B -> toggleSidebar
        let keymap_json = r#"[
            { "key": "ctrl+b", "command": "workbench.action.toggleSidebar" },
            { "key": "ctrl+shift+p", "command": "workbench.action.showCommands" }
        ]"#;
        keybindings.load_keybindings_json(keymap_json).unwrap();

        let mut window = WorkbenchWindow::new(theme, keybindings, commands, context_keys);
        let mut surface = MockRenderSurface::new(1024.0, 768.0);

        // Render window
        let scene = window.render(&mut surface);
        assert!(!scene.quads().is_empty());
        assert_eq!(surface.rendered_scenes.len(), 1);

        // Verify initial sidebar is visible
        assert!(window.view.layout.sidebar_visible);

        // Dispatch Ctrl+B key event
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
        let res = window.dispatch_event(&ctrl_b, bounds);
        assert_eq!(res, EventResult::Consumed);

        // Sidebar should now be hidden!
        assert!(!window.view.layout.sidebar_visible);

        // Dispatch Ctrl+Shift+P key event
        let ctrl_shift_p = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('p'),
            Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
                meta: false,
            },
        ));
        let res2 = window.dispatch_event(&ctrl_shift_p, bounds);
        assert_eq!(res2, EventResult::Consumed);

        // Command Palette should now be open!
        assert!(window.view.is_command_palette_open);

        // Verify keybinding badge was resolved for showCommands
        let palette = window.view.command_palette.as_ref().unwrap();
        let show_cmd_item = palette
            .model
            .items
            .iter()
            .find(|i| i.command_id == "workbench.action.showCommands");
        assert!(show_cmd_item.is_some());
        assert_eq!(
            show_cmd_item.unwrap().keybinding,
            Some("Ctrl+Shift+P".to_string())
        );

        // Close command palette with Escape
        let esc_ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));
        window.dispatch_event(&esc_ev, bounds);
        assert!(!window.view.is_command_palette_open);

        // Open a file tab and verify Ctrl+W closes it
        window.open_file("file:///test.rs", "test.rs", "fn test() {}", false);
        assert_eq!(window.view.editor_area.model.current_group_ref().tabs.len(), 1);

        // Register workbench.action.closeActiveEditor
        let keymap2 = r#"[
            { "key": "ctrl+w", "command": "workbench.action.closeActiveEditor" }
        ]"#;
        window.keybindings.load_keybindings_json(keymap2).unwrap();

        let ctrl_w = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('w'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        let res3 = window.dispatch_event(&ctrl_w, bounds);
        assert_eq!(res3, EventResult::Consumed);
        assert_eq!(window.view.editor_area.model.current_group_ref().tabs.len(), 0);
    }

    /// Hand-test note L1: a missing web language server isn't an error; the built-in support
    /// answers, and the log says once, at info level, what is missing.
    #[tokio::test]
    async fn missing_web_language_server_logs_one_info_line_and_uses_built_in_support() {
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::{LspClientManager, LspServerConfig};

        let dir = tempfile::tempdir().unwrap();
        let css = dir.path().join("style.css");
        let scss = dir.path().join("theme.scss");
        std::fs::write(&css, "a { color: red; }\n").unwrap();
        std::fs::write(&scss, "$c: red;\n").unwrap();
        let lsp = Arc::new(LspClientManager::new());
        for lang in ["css", "scss"] {
            lsp.register_config(LspServerConfig::new(
                lang,
                "rustcode-test-missing-css-server",
                vec!["--stdio".to_string()],
                vec![':'],
            ));
        }
        let bridge = Arc::new(LanguageFeatureBridge::new(
            Arc::new(ProviderRegistry::new()),
            Arc::new(RpcBridge::new()),
            lsp.clone(),
        ));
        let mut window = WorkbenchWindow::default().with_language_bridge(bridge);
        for (path, name, text) in [
            (&css, "style.css", "a { color: red; }\n"),
            (&scss, "theme.scss", "$c: red;\n"),
        ] {
            let uri = rustcode_platform::path_to_file_uri(path);
            window.open_file(&uri, name, text, false);
        }
        window.ensure_lsp_for_open_documents();
        window.ensure_lsp_for_open_documents();
        window.drain_lsp_server_events();

        let main_text = window
            .view
            .output_panel
            .channels
            .iter()
            .find(|c| c.id == "rustcode.main")
            .map(|c| c.lines.join("\n"))
            .unwrap_or_default();
        assert_eq!(
            main_text.matches("isn't installed").count(),
            1,
            "{main_text}"
        );
        assert!(main_text.contains(
            "[info] rustcode-test-missing-css-server isn't installed, so CSS files use \
             RustCode's built-in language support"
        ));
        assert!(!main_text.contains("[error]"), "{main_text}");
        assert!(!main_text.contains("Starting"), "{main_text}");
        assert!(lsp.is_language_failed("css") && lsp.is_language_failed("scss"));
        assert!(lsp.get_client("css").is_none());
    }

    #[test]
    fn lsp_builtin_fallback_message_names_what_is_missing() {
        assert_eq!(
            lsp_builtin_fallback_message("typescript-language-server", "javascript"),
            "[info] typescript-language-server isn't installed, so JavaScript and TypeScript \
             files use RustCode's built-in language support. For full language features, \
             install it with `npm install -g typescript-language-server typescript`, then \
             reopen the file."
        );
        assert!(
            lsp_builtin_fallback_message("vscode-json-language-server", "json")
                .contains("JSON files use RustCode's built-in language support")
        );
        assert!(
            lsp_builtin_fallback_message("vscode-css-language-server", "css")
                .contains("`npm install -g vscode-langservers-extracted`")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn language_server_start_failure_is_written_to_output() {
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::{LspClientManager, LspServerConfig};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let lsp = Arc::new(LspClientManager::new());
        lsp.register_config(LspServerConfig::new(
            "rust",
            "rustcode-test-missing-analyzer",
            Vec::new(),
            vec!['.'],
        ));
        let bridge = Arc::new(LanguageFeatureBridge::new(
            Arc::new(ProviderRegistry::new()),
            Arc::new(RpcBridge::new()),
            lsp,
        ));
        let mut window = WorkbenchWindow::default().with_language_bridge(bridge);
        let uri = rustcode_platform::path_to_file_uri(&file);
        window.open_file(&uri, "main.rs", "fn main() {}\n", false);
        window.ensure_lsp_for_open_documents();

        let channel_text = |window: &WorkbenchWindow, id: &str| -> Option<(String, String)> {
            let ch = window.view.output_panel.channels.iter().find(|c| c.id == id)?;
            Some((ch.name.clone(), ch.lines.join("\n")))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            window.drain_lsp_server_events();
            let failed = channel_text(&window, "lsp:rust")
                .is_some_and(|(_, text)| text.contains("Couldn't start"));
            if failed || std::time::Instant::now() > deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let (name, text) = channel_text(&window, "lsp:rust").expect("language server channel");
        assert_eq!(name, "Rust Language Server");
        assert!(text.contains("Starting rustcode-test-missing-analyzer for Rust files"));
        assert!(text.contains("[error] Couldn't start rustcode-test-missing-analyzer"));
        let (main_name, main_text) =
            channel_text(&window, "rustcode.main").expect("RustCode channel");
        assert_eq!(main_name, "RustCode");
        assert!(main_text.contains("RustCode"));
        assert!(main_text.contains("Couldn't start rustcode-test-missing-analyzer"));
    }

    /// Hand-test note N8: the log shows the program's own reason, and for rust-analyzer
    /// missing from the rustup toolchain, how to install it.
    #[test]
    fn lsp_start_failure_message_shows_the_programs_own_reason() {
        let old_rustup = "error: Unknown binary 'rust-analyzer' in official toolchain \
                          'stable-x86_64-pc-windows-msvc'.";
        assert_eq!(
            lsp_start_failure_message("rust-analyzer", old_rustup),
            "[error] Couldn't start rust-analyzer: Unknown binary 'rust-analyzer' in official \
             toolchain 'stable-x86_64-pc-windows-msvc'. Install it with \
             `rustup component add rust-analyzer`, then reopen the file."
        );
        // Newer rustup already says how to install it: no second hint.
        let new_rustup = "error: 'rust-analyzer' is not installed for the toolchain 'stable'.\n\
                          To install, run `rustup component add rust-analyzer`";
        let message = lsp_start_failure_message("rust-analyzer", new_rustup);
        assert_eq!(
            message,
            "[error] Couldn't start rust-analyzer: 'rust-analyzer' is not installed for the \
             toolchain 'stable'. To install, run `rustup component add rust-analyzer`."
        );
        // A missing program keeps the PATH hint; anything else is shown as the program said it.
        assert!(lsp_start_failure_message("gopls", "program not found")
            .ends_with("Install gopls or add it to PATH, then reopen the file."));
        assert_eq!(
            lsp_start_failure_message("pyright-langserver", "the program exited with code 3"),
            "[error] Couldn't start pyright-langserver: the program exited with code 3"
        );
    }

    #[tokio::test]
    async fn test_workbench_window_formatting_and_quickfix_commands() {
        use rustcode_ext_host::provider::{ProviderRegistration, ProviderRegistry, ProviderType};
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::LspClientManager;

        let reg = Arc::new(ProviderRegistry::new());
        let rpc = Arc::new(RpcBridge::new());
        let lsp_mgr = Arc::new(LspClientManager::new());

        // Register formatting provider
        reg.register(ProviderRegistration {
            id: "test-formatter".to_string(),
            provider_type: ProviderType::DocumentFormatting,
            language_selector: Some("rust".to_string()),
        });

        // Register code action provider
        reg.register(ProviderRegistration {
            id: "test-codeaction".to_string(),
            provider_type: ProviderType::CodeAction,
            language_selector: Some("rust".to_string()),
        });

        let bridge = Arc::new(LanguageFeatureBridge::new(reg, rpc.clone(), lsp_mgr));

        let mut window = WorkbenchWindow::default().with_language_bridge(bridge);

        window.open_file("file:///test.rs", "test.rs", "fn foo(){\nlet x=1;\n}", false);

        // 1. Test format document command
        let rpc_clone = rpc.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            rpc_clone.handle_incoming_response(
                1,
                Some(serde_json::json!([
                    {
                        "range": {
                            "start": { "line": 0, "character": 8 },
                            "end": { "line": 0, "character": 9 }
                        },
                        "newText": " {"
                    },
                    {
                        "range": {
                            "start": { "line": 1, "character": 0 },
                            "end": { "line": 1, "character": 8 }
                        },
                        "newText": "    let x = 1;"
                    }
                ])),
                None,
            );
        });

        let formatted = window.format_active_document().await;
        assert!(formatted);
        assert_eq!(
            window.view.editor_area.editors.get("file:///test.rs").unwrap().text(),
            "fn foo() {\n    let x = 1;\n}"
        );
        assert!(window.view.editor_area.model.current_group_ref().tabs[0].is_dirty);

        // 2. Test quick fix command
        let rpc_clone2 = rpc.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            rpc_clone2.handle_incoming_response(
                2,
                Some(serde_json::json!([
                    {
                        "title": "Make x mutable",
                        "kind": "quickfix",
                        "edit": {
                            "changes": {
                                "file:///test.rs": [
                                    {
                                        "range": {
                                            "start": { "line": 1, "character": 4 },
                                            "end": { "line": 1, "character": 9 }
                                        },
                                        "newText": "let mut x"
                                    }
                                ]
                            }
                        }
                    }
                ])),
                None,
            );
        });

        let ok = window.show_quick_fixes().await;
        assert!(ok);
        assert!(window.view.is_command_palette_open);
        assert_eq!(window.pending_code_actions.len(), 1);
        assert_eq!(window.pending_code_actions[0].title, "Make x mutable");

        // Apply quick fix by index
        let applied = window.apply_code_action_by_index(0);
        assert!(applied);
        assert_eq!(
            window.view.editor_area.editors.get("file:///test.rs").unwrap().text(),
            "fn foo() {\n    let mut x = 1;\n}"
        );
    }

    #[test]
    fn test_workbench_window_settings_ui_shortcut_palette_sync_and_close() {
        use crate::settings_ui::SettingsHitTarget;
        use rustcode_platform::render::{MouseButton, MouseEvent, Point};

        let mut window = WorkbenchWindow::default();
        let _sub_open = window
            .commands
            .register("workbench.action.openSettings", |_| {
                Ok(serde_json::json!({ "opened": "settings" }))
            });
        let _sub_pal = window
            .commands
            .register("workbench.action.showCommands", |_| {
                Ok(serde_json::json!({ "palette": true }))
            });
        let _sub_close = window
            .commands
            .register("workbench.action.closeActiveEditor", |_| {
                Ok(serde_json::json!({ "closed": true }))
            });

        window
            .keybindings
            .load_keybindings_json(include_str!("../../../resources/default-keymaps/linux.json"))
            .unwrap();

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let mut surface = MockRenderSurface::new(1024.0, 768.0);

        // Start focused on sidebar to ensure Ctrl+, switches focus + context keys
        window.view.focused_region = crate::workbench_view::FocusedRegion::Sidebar;
        window.context_keys.set_bool("sideBarFocus", true);
        window.context_keys.set_bool("editorTextFocus", false);

        // 1. Ctrl+, opens Settings tab
        let ctrl_comma = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char(','),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        let res = window.dispatch_event(&ctrl_comma, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(
            window.view.focused_region,
            crate::workbench_view::FocusedRegion::Editor
        );
        assert_eq!(
            window.context_keys.get("editorTextFocus"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(
            window.context_keys.get("sideBarFocus"),
            Some(serde_json::Value::Bool(false))
        );
        assert_eq!(
            window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "rustcode://settings"
        );

        // Render and verify Settings UI content
        let scene = window.render(&mut surface);
        assert!(scene.contains_text("Settings"));
        assert!(scene.contains_text("Search settings..."));

        // 2. Interactive edit: search "minimap", render, click toggle, check window.config
        let search_rect = window
            .view
            .editor_area
            .settings_views
            .get("rustcode://settings")
            .unwrap()
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::SearchBar(r) => Some(*r),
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
        for ch in "minimap".chars() {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        window.render(&mut surface);

        let toggle_rect = window
            .view
            .editor_area
            .settings_views
            .get("rustcode://settings")
            .unwrap()
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::ToggleBool { key, rect } if key == "editor.minimap.enabled" => {
                    Some(*rect)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(window.config.get::<bool>("editor.minimap.enabled"), Some(true));
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(toggle_rect.min_x() + 5.0, toggle_rect.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            window.config.get::<bool>("editor.minimap.enabled"),
            Some(false)
        );

        // 3. Ctrl+W closes Settings tab and cleans up settings_views
        let ctrl_w = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('w'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        let res_close = window.dispatch_event(&ctrl_w, bounds);
        assert_eq!(res_close, EventResult::Consumed);
        assert!(window
            .view
            .editor_area
            .model
            .current_group_ref()
            .tabs
            .is_empty());
        assert!(window.view.editor_area.settings_views.is_empty());

        // 4. Open via Command Palette ("openSettings")
        window.open_command_palette();
        assert!(window.view.is_command_palette_open);
        for ch in "openSettings".chars() {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        let enter_ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));
        window.dispatch_event(&enter_ev, bounds);
        assert!(!window.view.is_command_palette_open);
        assert_eq!(
            window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "rustcode://settings"
        );
        // Re-opening hydrated the updated config value (false)
        assert_eq!(
            window
                .view
                .editor_area
                .settings_views
                .get("rustcode://settings")
                .unwrap()
                .state
                .all_items
                .iter()
                .find(|i| i.key == "editor.minimap.enabled")
                .unwrap()
                .current_value,
            serde_json::Value::Bool(false)
        );
    }

    #[test]
    fn test_workbench_window_notebook_focus_context_key_on_keybinding_return() {
        let mut window = WorkbenchWindow::default();
        let _sub_close = window
            .commands
            .register("workbench.action.closeActiveEditor", |_| {
                Ok(serde_json::json!({ "closed": true }))
            });
        let _sub_settings = window
            .commands
            .register("workbench.action.openSettings", |_| {
                Ok(serde_json::json!({ "opened": "settings" }))
            });
        window
            .keybindings
            .load_keybindings_json(include_str!("../../../resources/default-keymaps/linux.json"))
            .unwrap();

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);

        window.new_untitled_notebook();
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(true))
        );

        // Ctrl+, opens Settings via keybinding early return -> notebookEditorFocused becomes false
        let ctrl_comma = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char(','),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        assert_eq!(window.dispatch_event(&ctrl_comma, bounds), EventResult::Consumed);
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(false))
        );

        // Re-open notebook, then close via Ctrl+W keybinding early return -> false
        window.new_untitled_notebook();
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(true))
        );
        let ctrl_w = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('w'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        assert_eq!(window.dispatch_event(&ctrl_w, bounds), EventResult::Consumed);
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(false))
        );
    }

    #[test]
    fn test_workbench_window_open_file_and_palette_syncs_context_keys() {
        use rustcode_base::context_key::ContextKeyExpr;

        let mut window = WorkbenchWindow::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let nb_focused_expr = ContextKeyExpr::parse("notebookEditorFocused").unwrap();
        let in_palette_expr = ContextKeyExpr::parse("inCommandPalette").unwrap();

        // Start focused on Sidebar to verify open_file focuses Editor and syncs context keys
        window.view.focused_region = crate::workbench_view::FocusedRegion::Sidebar;
        window.context_keys.set_bool("sideBarFocus", true);
        window.context_keys.set_bool("editorTextFocus", false);

        // 1. Fresh window open_file with .ipynb sets notebookEditorFocused == true and focuses Editor
        window.open_file("file:///probe.ipynb", "probe.ipynb", "", false);
        assert_eq!(
            window.view.focused_region,
            crate::workbench_view::FocusedRegion::Editor
        );
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(
            window.context_keys.get("editorTextFocus"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(
            window.context_keys.get("sideBarFocus"),
            Some(serde_json::Value::Bool(false))
        );
        assert_eq!(
            window.context_keys.get("inCommandPalette"),
            Some(serde_json::Value::Bool(false))
        );
        assert!(nb_focused_expr.evaluate(&window.context_keys));

        // 2. Switching to a regular .rs file clears notebookEditorFocused to false
        window.open_file("file:///probe.rs", "probe.rs", "fn main() {}", false);
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(false))
        );
        assert!(!nb_focused_expr.evaluate(&window.context_keys));

        // 3. Switch back to the notebook tab via open_file -> notebookEditorFocused == true
        window.open_file("file:///probe.ipynb", "probe.ipynb", "", false);
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(true))
        );
        assert!(nb_focused_expr.evaluate(&window.context_keys));

        // 4. open_command_palette sets inCommandPalette == true and notebookEditorFocused == false;
        //    closing via Escape restores inCommandPalette == false and notebookEditorFocused == true.
        let esc_ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none()));

        window.open_command_palette();
        assert!(window.view.is_command_palette_open);
        assert_eq!(
            window.context_keys.get("inCommandPalette"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(false))
        );
        assert!(in_palette_expr.evaluate(&window.context_keys));
        assert!(!nb_focused_expr.evaluate(&window.context_keys));

        window.dispatch_event(&esc_ev, bounds);
        assert!(!window.view.is_command_palette_open);
        assert_eq!(
            window.context_keys.get("inCommandPalette"),
            Some(serde_json::Value::Bool(false))
        );
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(true))
        );
        assert!(!in_palette_expr.evaluate(&window.context_keys));
        assert!(nb_focused_expr.evaluate(&window.context_keys));

        // 5. open_quick_open_files, open_quick_open_symbols, and show_quick_fixes_palette
        //    also sync inCommandPalette/notebookEditorFocused on open and reset on close.
        window.open_quick_open_files();
        assert_eq!(
            window.context_keys.get("inCommandPalette"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(false))
        );
        window.dispatch_event(&esc_ev, bounds);
        assert_eq!(
            window.context_keys.get("inCommandPalette"),
            Some(serde_json::Value::Bool(false))
        );

        window.open_quick_open_symbols();
        assert_eq!(
            window.context_keys.get("inCommandPalette"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(false))
        );
        window.dispatch_event(&esc_ev, bounds);
        assert_eq!(
            window.context_keys.get("inCommandPalette"),
            Some(serde_json::Value::Bool(false))
        );

        window.pending_code_actions.push(CodeAction {
            title: "Dummy Fix".to_string(),
            kind: Some("quickfix".to_string()),
            diagnostics: None,
            is_preferred: None,
            edit: None,
            command: None,
        });
        assert!(window.show_quick_fixes_palette());
        assert_eq!(
            window.context_keys.get("inCommandPalette"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(false))
        );
        window.dispatch_event(&esc_ev, bounds);
        assert_eq!(
            window.context_keys.get("inCommandPalette"),
            Some(serde_json::Value::Bool(false))
        );
        assert_eq!(
            window.context_keys.get("notebookEditorFocused"),
            Some(serde_json::Value::Bool(true))
        );
    }

    #[test]
    fn test_workbench_window_extensions_commands_and_actions() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent, MockRenderSurface};

        let mut window = WorkbenchWindow::default();
        let _ = window.keybindings.load_keybindings_json(
            r#"[{"key": "ctrl+shift+x", "command": "workbench.view.extensions"}]"#,
        );
        window.commands.register("workbench.view.extensions", |_| {
            Ok(serde_json::json!({ "view": "extensions" }))
        });
        window
            .commands
            .register("workbench.extensions.action.showInstalledExtensions", |_| {
                Ok(serde_json::json!({ "view": "extensions", "filter": "installed" }))
            });

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let ctrl_shift_x = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('x'),
            Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
                meta: false,
            },
        ));
        assert_eq!(
            window.dispatch_event(&ctrl_shift_x, bounds),
            EventResult::Consumed
        );
        assert_eq!(window.view.layout.active_sidebar_view, "extensions");
        assert!(window.view.layout.sidebar_visible);
        assert_eq!(
            window.view.focused_region,
            crate::workbench_view::FocusedRegion::Sidebar
        );
        assert_eq!(window.view.activity_bar.model.active_item_index, 4);
        assert_eq!(
            window.context_keys.get("sideBarFocus"),
            Some(serde_json::Value::Bool(true))
        );

        // Re-triggering workbench.view.extensions keeps sidebar open (does NOT toggle closed)
        assert_eq!(
            window.dispatch_event(&ctrl_shift_x, bounds),
            EventResult::Consumed
        );
        assert!(window.view.layout.sidebar_visible);
        assert_eq!(window.view.layout.active_sidebar_view, "extensions");

        let mut surface = MockRenderSurface::new(1024.0, 768.0);
        let scene = window.render(&mut surface);
        assert!(scene.contains_text("Extensions"));
        assert!(!scene.contains_text("Explorer"));

        // showInstalledExtensions opens installed section and clears search query + live results
        window.view.extensions_view.search_query = "stale".to_string();
        window.view.extensions_view.set_marketplace_results(
            rustcode_ext_host::marketplace::SearchResponse {
                total_size: 1,
                extensions: vec![rustcode_ext_host::marketplace::ExtensionMetadata {
                    namespace: "only".to_string(),
                    name: "one".to_string(),
                    version: "1.0.0".to_string(),
                    display_name: Some("Only One".to_string()),
                    ..Default::default()
                }],
            },
        );
        assert_eq!(window.view.extensions_view.marketplace_results.len(), 1);
        window.view.extensions_view.installed_collapsed = true;
        window.handle_builtin_command_effects("workbench.extensions.action.showInstalledExtensions");
        assert_eq!(window.view.extensions_view.search_query, "");
        assert!(!window.view.extensions_view.installed_collapsed);
        assert_eq!(
            window.view.extensions_view.marketplace_results.len(),
            window.view.extensions_view.catalog.len()
        );
    }

    #[test]
    fn test_reinstall_preserves_registered_extension_commands() {
        use rustcode_ext_host::marketplace::{MarketplaceClient, MockHttpTransport};

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_win_reinstall_{}_{}", std::process::id(), now));
        let ext_dir = temp_dir.join("pub.reinstall-1.0.0");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            r#"{
                "name": "reinstall",
                "publisher": "pub",
                "version": "1.0.0",
                "contributes": {
                    "commands": [
                        { "command": "reinstall.ping", "title": "Ping" }
                    ]
                }
            }"#,
        )
        .unwrap();

        let transport = Arc::new(MockHttpTransport::new());
        let client = Arc::new(MarketplaceClient::new("https://open-vsx.org/api", transport));
        let installer = Arc::new(ExtensionInstaller::new(client, &temp_dir));

        let mut window = WorkbenchWindow::default();
        window.view.extensions_view.set_installer(installer);

        // Register once, then re-register (simulating re-install/upgrade)
        window.register_extension_contributions_by_id("pub.reinstall");
        assert!(window.commands.has_command("reinstall.ping"));

        window.register_extension_contributions_by_id("pub.reinstall");
        assert!(
            window.commands.has_command("reinstall.ping"),
            "old DisposableStore must be dropped before registering new commands"
        );
        assert!(window.commands.execute("reinstall.ping", None).is_ok());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_window_sync_configuration_minimap_breadcrumbs_and_accessibility() {
        use rustcode_platform::accessibility::AccessibleRole;
        use rustcode_platform::configuration::ConfigurationTarget;

        let config = ConfigurationService::new();
        config
            .update("editor.minimap.enabled", serde_json::json!(false), ConfigurationTarget::User)
            .unwrap();
        config
            .update("breadcrumbs.enabled", serde_json::json!(false), ConfigurationTarget::User)
            .unwrap();

        let mut window = WorkbenchWindow::default().with_config(config.clone());
        assert!(!window.view.editor_area.minimap_enabled);
        assert!(!window.view.editor_area.breadcrumbs_enabled);

        window.open_file("file:///workspace/lib.rs", "lib.rs", "pub fn demo() {}\n", false);
        assert!(!window.view.editor_area.active_editor().unwrap().minimap_enabled);

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let tree_disabled = window.accessibility_tree(bounds);
        assert!(tree_disabled.find_by_role(AccessibleRole::Breadcrumb).is_empty());
        assert!(tree_disabled.find_by_role(AccessibleRole::ScrollBar).is_empty());

        // Re-enable both and sync
        config
            .update("editor.minimap.enabled", serde_json::json!(true), ConfigurationTarget::User)
            .unwrap();
        config
            .update("breadcrumbs.enabled", serde_json::json!(true), ConfigurationTarget::User)
            .unwrap();
        window.sync_configuration();

        assert!(window.view.editor_area.active_editor().unwrap().minimap_enabled);
        assert!(window.view.editor_area.breadcrumbs_enabled);

        let tree_enabled = window.accessibility_tree(bounds);
        assert!(!tree_enabled.find_by_role(AccessibleRole::Breadcrumb).is_empty());
        assert!(!tree_enabled.find_by_role(AccessibleRole::ScrollBar).is_empty());
    }

    #[test]
    fn test_window_terminal_output_sync_and_focus_context_keys() {
        use rustcode_ext_host::provider::{LanguageFeatureBridge, ProviderRegistry};
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::LspClientManager;

        let registry = Arc::new(ProviderRegistry::new());
        let rpc = Arc::new(RpcBridge::new());
        let lsp = Arc::new(LspClientManager::new());
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp));

        let mut window = WorkbenchWindow::default().with_language_bridge(bridge.clone());
        assert_eq!(window.context_keys.get("panelFocus"), Some(serde_json::json!(false)));
        assert_eq!(window.context_keys.get("terminalFocus"), Some(serde_json::json!(false)));

        // Toggle terminal open
        window.handle_builtin_command_effects("workbench.action.terminal.toggleTerminal");
        window.sync_focus_context_keys();
        assert!(window.view.layout.panel_visible);
        assert_eq!(window.view.layout.active_panel_tab, "terminal");
        assert_eq!(window.context_keys.get("panelFocus"), Some(serde_json::json!(true)));
        assert_eq!(window.context_keys.get("terminalFocus"), Some(serde_json::json!(true)));
        assert_eq!(window.context_keys.get("editorTextFocus"), Some(serde_json::json!(false)));

        // Split & kill
        window.handle_builtin_command_effects("workbench.action.terminal.split");
        assert_eq!(window.view.terminal_panel.manager.active_tab_terminals().len(), 2);
        window.handle_builtin_command_effects("workbench.action.terminal.kill");
        assert_eq!(window.view.terminal_panel.manager.active_tab_terminals().len(), 1);

        // Output channel sync + bidirectional clear
        bridge
            .output_manager
            .create_channel("out_1", "Build", Some("log".to_string()), false);
        bridge.output_manager.append("out_1", "line 1\n").unwrap();
        bridge.output_manager.show("out_1", false).unwrap();
        window.sync_output_channels();

        assert_eq!(window.view.layout.active_panel_tab, "output");
        assert_eq!(window.context_keys.get("panelFocus"), Some(serde_json::json!(true)));
        assert_eq!(window.context_keys.get("terminalFocus"), Some(serde_json::json!(false)));
        assert_eq!(window.view.output_panel.display_lines(), vec!["line 1"]);

        window.handle_builtin_command_effects("workbench.action.output.clearOutput");
        assert!(window.view.output_panel.display_lines().is_empty());
        assert!(bridge.output_manager.get_channel("out_1").unwrap().lines().is_empty());

        // Re-syncing must not resurrect cleared lines
        window.sync_output_channels();
        assert!(window.view.output_panel.display_lines().is_empty());

        // ExtHostTerminalManager sync
        bridge
            .terminal_manager
            .create_terminal("ext_t1", "Ext", None, Vec::new(), None);
        bridge
            .terminal_manager
            .send_text("ext_t1", "echo synced_term", true)
            .unwrap();
        bridge.terminal_manager.show_terminal("ext_t1", false).unwrap();
        window.sync_ext_terminals();
        assert_eq!(window.view.layout.active_panel_tab, "terminal");
        assert!(window
            .view
            .terminal_panel
            .manager
            .active_terminal()
            .unwrap()
            .lines
            .iter()
            .any(|l| l.contains("synced_term")));
    }

    #[test]
    fn test_window_output_sync_preserves_scroll_top_and_clear_preserves_pending_events() {
        use rustcode_ext_host::provider::{LanguageFeatureBridge, ProviderRegistry};
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_platform::render::{MockRenderSurface, MouseButton, MouseEvent, Point};
        use rustcode_protocols::lsp::LspClientManager;

        let registry = Arc::new(ProviderRegistry::new());
        let rpc = Arc::new(RpcBridge::new());
        let lsp = Arc::new(LspClientManager::new());
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp));

        bridge
            .output_manager
            .create_channel("out_a", "Alpha", Some("log".to_string()), false);
        for i in 0..60 {
            bridge
                .output_manager
                .append("out_a", &format!("line {}\n", i))
                .unwrap();
        }
        bridge.output_manager.show("out_a", false).unwrap();

        let mut window = WorkbenchWindow::default().with_language_bridge(bridge.clone());
        window.view.output_panel.auto_scroll = false;
        window.view.output_panel.scroll_top = 123.5;

        // Appending more output while auto_scroll == false must NOT reset scroll_top to 0.0
        bridge
            .output_manager
            .append("out_a", "streamed line\n")
            .unwrap();
        window.sync_output_channels();
        assert!(!window.view.output_panel.auto_scroll);
        assert_eq!(window.view.output_panel.scroll_top, 123.5);
        assert!(window
            .view
            .output_panel
            .display_lines()
            .contains(&"streamed line"));

        // Creating & appending to a second channel before clicking ClearButton on out_a must NOT drop out_b
        let mut surface = MockRenderSurface::new(1024.0, 768.0);
        let _ = window.render(&mut surface);
        let clear_rect = window
            .view
            .output_panel
            .click_targets
            .read()
            .iter()
            .find(|(_, t)| *t == crate::output_panel::OutputClickTarget::ClearButton)
            .unwrap()
            .0;
        let clear_center = Point::new(
            clear_rect.min_x() + clear_rect.width() / 2.0,
            clear_rect.min_y() + clear_rect.height() / 2.0,
        );

        bridge
            .output_manager
            .create_channel("out_b", "Beta", None, false);
        bridge
            .output_manager
            .append("out_b", "lint ok\n")
            .unwrap();

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(clear_center, MouseButton::Left)),
            bounds,
        );
        assert!(bridge
            .output_manager
            .get_channel("out_a")
            .unwrap()
            .lines()
            .is_empty());
        let out_b = window
            .view
            .output_panel
            .channels
            .iter()
            .find(|c| c.id == "out_b")
            .expect("out_b must not be dropped by ClearButton");
        assert_eq!(out_b.lines, vec!["lint ok"]);

        // Similarly, workbench.action.output.clearOutput must preserve pending events on out_b
        bridge
            .output_manager
            .append("out_a", "before clearOutput\n")
            .unwrap();
        window.sync_output_channels();
        bridge
            .output_manager
            .append("out_b", "second beta line\n")
            .unwrap();
        window.handle_builtin_command_effects("workbench.action.output.clearOutput");
        let out_b_after = window
            .view
            .output_panel
            .channels
            .iter()
            .find(|c| c.id == "out_b")
            .unwrap();
        assert_eq!(out_b_after.lines, vec!["lint ok", "second beta line"]);
    }

    #[test]
    fn modern_ui_setting_switches_the_layout_and_the_accessibility_tree() {
        use rustcode_platform::configuration::ConfigurationTarget;
        use serde_json::json;

        let config = ConfigurationService::new();
        let mut window = WorkbenchWindow::new(
            ThemeService::new(),
            KeybindingService::new(),
            CommandRegistry::new(),
            ContextKeyService::new(),
        )
        .with_config(config.clone());
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let mut surface = MockRenderSurface::new(1280.0, 800.0);

        for (modern, title_h, activity_w) in [(true, 35.0, 44.0), (false, 32.0, 48.0)] {
            config
                .update("workbench.experimental.modernUI", json!(modern), ConfigurationTarget::User)
                .unwrap();
            window.view.layout.mutate(|l| l.title_bar_visible = true);
            window.sync_configuration();
            let _ = window.render(&mut surface);
            let regions = window.view.compute_regions(bounds);
            assert_eq!(regions.title_bar.height(), title_h);
            assert_eq!(regions.activity_bar.width(), activity_w);

            // Every activity bar node covers the item drawn there.
            let slots = window.view.activity_bar.item_rects(regions.activity_bar);
            let tree = window.view.accessibility_tree(bounds, &FontMetrics::default_ui());
            for (idx, rect) in slots {
                let id = format!("activityBar.{}", window.view.activity_bar.model.items[idx].id);
                assert_eq!(tree.find_by_id(&id).unwrap().bounds, rect);
            }
        }
    }

    #[test]
    fn opening_the_panel_focuses_it_and_closing_returns_to_the_editor() {
        let mut view = WorkbenchView::new();
        view.layout.set_panel_tab("output");
        view.layout.mutate(|l| l.panel_visible = false);
        view.toggle_panel();
        assert_eq!(view.focused_region, FocusedRegion::Panel);
        view.toggle_panel();
        assert_eq!(view.focused_region, FocusedRegion::Editor);
    }

    #[test]
    fn test_window_sync_word_wrap_configuration_and_preserve_editor_state() {
        use rustcode_platform::configuration::ConfigurationTarget;
        use serde_json::json;

        let config = ConfigurationService::new();
        let mut window = WorkbenchWindow::new(
            ThemeService::new(),
            KeybindingService::new(),
            CommandRegistry::new(),
            ContextKeyService::new(),
        )
        .with_config(config.clone());

        window.open_file(
            "file:///workspace/main.rs",
            "main.rs",
            "fn demo() {\n    println!(\"hello world\");\n}\nlet after = 1;",
            false,
        );
        {
            let ed = window.view.editor_area.active_editor_mut().unwrap();
            ed.scroll_top = 1.0;
            assert!(ed.folding_model.fold(0));
        }

        config
            .update("editor.wordWrap", json!("wordWrapColumn"), ConfigurationTarget::User)
            .unwrap();
        config
            .update("editor.wordWrapColumn", json!(40), ConfigurationTarget::User)
            .unwrap();
        window.sync_configuration();

        let ed = window.view.editor_area.active_editor().unwrap();
        assert_eq!(ed.word_wrap, WordWrapMode::WordWrapColumn);
        assert_eq!(ed.word_wrap_column, 40);
        assert_eq!(ed.scroll_top, 1.0);
        assert!(ed.folding_model.is_collapsed(0));
    }

    #[test]
    fn test_window_custom_editor_open_file_and_webview_sync() {
        use rustcode_ext_host::manifest::CustomEditorSelector;
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_platform::configuration::ConfigurationTarget;
        use rustcode_protocols::lsp::LspClientManager;
        use serde_json::json;

        let registry = Arc::new(ProviderRegistry::new());
        let rpc = Arc::new(RpcBridge::new());
        let lsp = Arc::new(LspClientManager::new());
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp));

        bridge.custom_editor_manager.register_provider(
            "catEdit.catScratch",
            WebviewOptions {
                enable_scripts: true,
                local_resource_roots: vec![],
            },
            true,
        );

        let config = ConfigurationService::new();
        let mut window = WorkbenchWindow::new(
            ThemeService::new(),
            KeybindingService::new(),
            CommandRegistry::new(),
            ContextKeyService::new(),
        )
        .with_config(config.clone())
        .with_language_bridge(bridge.clone());

        window.register_custom_editor_contribution(CustomEditorContribution {
            view_type: "catEdit.catScratch".to_string(),
            display_name: "Cat Scratch".to_string(),
            selector: vec![CustomEditorSelector {
                filename_pattern: "*.cscratch".to_string(),
                ..Default::default()
            }],
            priority: Some("default".to_string()),
        });

        // Open matching custom editor file
        window.open_file("file:///workspace/demo.cscratch", "demo.cscratch", "{}", false);
        let uri = "file:///workspace/demo.cscratch";
        assert!(window.view.editor_area.webviews.contains_key(uri));

        let session = bridge
            .custom_editor_manager
            .find_session_by_uri(uri, Some("catEdit.catScratch"))
            .unwrap();
        bridge
            .webview_manager
            .set_html(&session.panel_id, "<h1>Synced Cat</h1><button>Purr</button>");
        bridge
            .webview_manager
            .post_message_to_webview(&session.panel_id, json!({ "cmd": "hydrate" }))
            .unwrap();

        window.sync_webviews();
        let wv = window.view.editor_area.webviews.get(uri).unwrap();
        assert!(wv.html.contains("Synced Cat"));
        assert_eq!(wv.inbound_messages.len(), 1);

        // Verify sync_configuration propagates to split editor panes as well
        window.open_file("file:///workspace/code.rs", "code.rs", "let a = 1;", false);
        let gid1 = window
            .view
            .editor_area
            .split_active_group(SplitDirection::Horizontal);
        config
            .update("editor.wordWrap", json!("on"), ConfigurationTarget::User)
            .unwrap();
        window.sync_configuration();

        assert_eq!(
            window
                .view
                .editor_area
                .editor_for_group(0, "file:///workspace/code.rs")
                .unwrap()
                .word_wrap,
            WordWrapMode::On
        );
        assert_eq!(
            window
                .view
                .editor_area
                .editor_for_group(gid1, "file:///workspace/code.rs")
                .unwrap()
                .word_wrap,
            WordWrapMode::On
        );
    }

    #[test]
    fn test_window_dispose_panel_closes_session_reopen_fresh_and_sync_ordering() {
        use rustcode_ext_host::manifest::CustomEditorSelector;
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::LspClientManager;
        use serde_json::json;

        let registry = Arc::new(ProviderRegistry::new());
        let rpc = Arc::new(RpcBridge::new());
        let lsp = Arc::new(LspClientManager::new());
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp));

        bridge.custom_editor_manager.register_provider(
            "catEdit.catScratch",
            WebviewOptions {
                enable_scripts: true,
                local_resource_roots: vec![],
            },
            true,
        );

        let mut window = WorkbenchWindow::new(
            ThemeService::new(),
            KeybindingService::new(),
            CommandRegistry::new(),
            ContextKeyService::new(),
        )
        .with_language_bridge(bridge.clone());

        window.register_custom_editor_contribution(CustomEditorContribution {
            view_type: "catEdit.catScratch".to_string(),
            display_name: "Cat Scratch".to_string(),
            selector: vec![CustomEditorSelector {
                filename_pattern: "*.cscratch".to_string(),
                ..Default::default()
            }],
            priority: Some("default".to_string()),
        });

        let uri = "file:///workspace/lifecycle.cscratch";
        window.open_file(uri, "lifecycle.cscratch", "{}", false);
        let session1 = bridge
            .custom_editor_manager
            .find_session_by_uri(uri, Some("catEdit.catScratch"))
            .unwrap();
        assert!(!bridge
            .webview_manager
            .get_panel(&session1.panel_id)
            .unwrap()
            .is_disposed);

        // 1. Disposing panel from ext-host + sync_webviews closes CustomEditorSessionState
        assert!(bridge.webview_manager.dispose_panel(&session1.panel_id));
        window.sync_webviews();
        assert!(bridge
            .custom_editor_manager
            .get_session(&session1.id)
            .unwrap()
            .is_closed);
        assert!(!window
            .view
            .editor_area
            .custom_editor_panels
            .contains_key(&session1.panel_id));
        assert!(!window.view.editor_area.webviews.contains_key(uri));

        // 2. Re-opening via open_file creates a fresh non-disposed session & panel
        window.open_file(uri, "lifecycle.cscratch", "{}", false);
        let session2 = bridge
            .custom_editor_manager
            .find_session_by_uri(uri, Some("catEdit.catScratch"))
            .unwrap();
        assert_ne!(session2.panel_id, session1.panel_id);
        assert!(!bridge
            .webview_manager
            .get_panel(&session2.panel_id)
            .unwrap()
            .is_disposed);
        bridge
            .webview_manager
            .post_message_to_webview(&session2.panel_id, json!({ "ok": true }))
            .unwrap();
        window.sync_webviews();
        assert_eq!(
            window
                .view
                .editor_area
                .webviews
                .get(uri)
                .unwrap()
                .inbound_messages
                .len(),
            1
        );

        // 3. Closing from UI closes backing panel & session when no split pane holds it
        window.handle_builtin_command_effects("workbench.action.closeActiveEditor");
        assert!(bridge
            .webview_manager
            .get_panel(&session2.panel_id)
            .unwrap()
            .is_disposed);
        assert!(bridge
            .custom_editor_manager
            .get_session(&session2.id)
            .unwrap()
            .is_closed);

        // 4. Out-of-band openCustomEditor RPC + sync_webviews() called BEFORE sync_custom_editors()
        let rpc_session = bridge
            .custom_editor_manager
            .handle_rpc_call(
                "window.openCustomEditor",
                &json!({
                    "viewType": "catEdit.catScratch",
                    "uri": "file:///workspace/oob.cscratch",
                    "title": "oob.cscratch"
                }),
                Some(&bridge.webview_manager),
            )
            .unwrap();
        let oob_panel_id = rpc_session["panelId"].as_str().unwrap();
        bridge
            .webview_manager
            .set_html(oob_panel_id, "<h1>Order Preserved</h1>");
        bridge
            .webview_manager
            .post_message_to_webview(oob_panel_id, json!({ "hello": "world" }))
            .unwrap();

        // Call sync_webviews BEFORE sync_custom_editors
        window.sync_webviews();
        window.sync_custom_editors();
        let oob_wv = window
            .view
            .editor_area
            .webviews
            .get("file:///workspace/oob.cscratch")
            .unwrap();
        assert!(oob_wv.html.contains("Order Preserved"));
        assert_eq!(oob_wv.inbound_messages, vec![json!({ "hello": "world" })]);
    }

    #[tokio::test]
    async fn test_window_m1_3_document_lifecycle_status_bar_and_show_document() {
        use rustcode_ext_host::provider::{ExtStatusBarItem, LanguageFeatureBridge, ProviderRegistry};
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_platform::render::{KeyCode, KeyEvent, MockRenderSurface};
        use rustcode_protocols::lsp::LspClientManager;
        use serde_json::json;

        let tmp = std::env::temp_dir().join(format!(
            "rustcode_win_m13_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let file_path = tmp.join("demo.rs");
        std::fs::write(&file_path, "fn main() {}\n").unwrap();
        let uri = rustcode_platform::path_to_file_uri(&file_path);

        let registry = Arc::new(ProviderRegistry::new());
        let rpc = Arc::new(RpcBridge::new());
        let lsp = Arc::new(LspClientManager::new());
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp));

        let mut window = WorkbenchWindow::default().with_language_bridge(bridge.clone());
        let _ = window.keybindings.load_keybindings_json(include_str!(
            "../../../resources/default-keymaps/linux.json"
        ));
        let _sub_save = window
            .commands
            .register("workbench.action.files.save", |_| Ok(json!({ "saved": true })));
        let _sub_close = window
            .commands
            .register("workbench.action.closeActiveEditor", |_| {
                Ok(json!({ "closed": true }))
            });

        // 1. Open -> bridge has document & active editor
        window.open_file(&uri, "demo.rs", "fn main() {}\n", false);
        assert_eq!(
            bridge.active_editor().map(|e| e.document.uri),
            Some(uri.clone())
        );

        // 2. Edit via dispatch_event -> bridge snapshot reflects live edit
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        window.dispatch_event(
            &InputEvent::KeyDown(
                KeyEvent::new(KeyCode::Char('!'), rustcode_platform::keybindings::Modifiers::none())
                    .with_text("!".to_string()),
            ),
            bounds,
        );
        let doc_json = bridge
            .handle_rpc_message("workspace.openTextDocument", &json!({ "uri": uri }))
            .await
            .unwrap();
        assert!(doc_json["text"].as_str().unwrap().contains('!'));

        // 3. Ctrl+S saves to disk and clears dirty state
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('s'),
                rustcode_platform::keybindings::Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );
        assert!(!window.view.editor_area.active_editor().unwrap().is_dirty());
        assert!(std::fs::read_to_string(&file_path).unwrap().contains('!'));

        // 4. Status bar sync works both via render(&self) and sync_status_bar(&mut self)
        bridge.status_bar_manager.set_item(ExtStatusBarItem {
            id: "ext.rust.status".to_string(),
            text: "Rust Ready".to_string(),
            tooltip: Some("Analyzer ready".to_string()),
            command: None,
            alignment: 2,
            priority: 10,
            visible: true,
        });
        let mut surface = MockRenderSurface::new(1024.0, 768.0);
        let scene = window.render(&mut surface);
        assert!(scene.contains_text("Rust Ready"));
        window.sync_status_bar();
        assert!(window
            .view
            .status_bar
            .model
            .right_items()
            .iter()
            .any(|i| i.id == "ext.rust.status"));

        // 5. showTextDocument request opens file on sync
        let other_path = tmp.join("second.rs");
        std::fs::write(&other_path, "pub fn two() {}\n").unwrap();
        let other_uri = rustcode_platform::path_to_file_uri(&other_path);
        bridge
            .handle_rpc_message(
                "window.showTextDocument",
                &json!({
                    "uri": other_uri,
                    "options": {
                        "selection": {
                            "start": { "line": 0, "character": 4 },
                            "end": { "line": 0, "character": 4 }
                        }
                    }
                }),
            )
            .await;
        window.sync_window_manager();
        assert_eq!(
            window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .map(|t| t.uri.as_str()),
            Some(other_uri.as_str())
        );
        assert_eq!(
            window
                .view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position()
                .column,
            4
        );

        // 6. Ctrl+W closes active editor and updates bridge
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('w'),
                rustcode_platform::keybindings::Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );
        assert_eq!(
            bridge.active_editor().map(|e| e.document.uri),
            Some(uri)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_goto_line_previews_while_typing_and_escape_restores() {
        let keybindings = KeybindingService::new();
        keybindings
            .load_keybindings_json(include_str!("../../../resources/default-keymaps/linux.json"))
            .unwrap();
        let mut window = WorkbenchWindow::new(
            ThemeService::new(),
            keybindings,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let content: String = (1..=300).map(|i| format!("line {i}\n")).collect();
        window.open_file("file:///long.txt", "long.txt", &content, false);
        let mut surface = MockRenderSurface::new(1024.0, 768.0);
        let _ = window.render(&mut surface);
        let editor = |w: &WorkbenchWindow| {
            let ed = w.view.editor_area.active_editor().unwrap();
            (ed.scroll_top, ed.primary_position())
        };
        let (top_before, cursor_before) = editor(&window);
        let ctrl_g = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('g'),
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        ));
        let type_text = |w: &mut WorkbenchWindow, text: &str| {
            for ch in text.chars() {
                w.dispatch_event(
                    &InputEvent::KeyDown(
                        KeyEvent::new(KeyCode::Char(ch), Modifiers::none()).with_text(ch.to_string()),
                    ),
                    bounds,
                );
            }
        };

        window.dispatch_event(&ctrl_g, bounds);
        assert!(window.view.is_command_palette_open);
        type_text(&mut window, "200");
        let (top, cursor) = editor(&window);
        assert!(top > 150.0 && top < 200.0, "line 200 is scrolled into the middle, top {top}");
        assert_eq!(cursor, cursor_before, "the preview does not move the cursor");

        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(!window.view.is_command_palette_open);
        assert_eq!(editor(&window), (top_before, cursor_before));

        window.dispatch_event(&ctrl_g, bounds);
        type_text(&mut window, "120");
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(editor(&window).1, rustcode_editor::Position::new(119, 0));
    }

    #[test]
    fn test_window_m2_find_replace_and_quickinput_goto_line_symbol() {
        let theme = ThemeService::new();
        let keybindings = KeybindingService::new();
        keybindings
            .load_keybindings_json(include_str!("../../../resources/default-keymaps/linux.json"))
            .unwrap();
        let commands = CommandRegistry::new();
        let context_keys = ContextKeyService::new();
        let mut window = WorkbenchWindow::new(theme, keybindings, commands, context_keys);
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);

        let tmp = std::env::temp_dir().join(format!("rc_win_m2_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let file_path = tmp.join("sample.rs");
        let content = "fn first() {}\n\nfn target_fn() {\n    let old = 1;\n    let x = old;\n}\n";
        std::fs::write(&file_path, content).unwrap();
        let uri = rustcode_platform::path_to_file_uri(&file_path);
        window.open_file(&uri, "sample.rs", content, false);

        // 1. Ctrl+Shift+O -> @target_fn -> Enter
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('o'),
                Modifiers {
                    ctrl: true,
                    shift: true,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );
        assert!(window.view.is_command_palette_open);
        for ch in "target_fn".chars() {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!window.view.is_command_palette_open);
        assert_eq!(
            window
                .view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position()
                .line,
            2
        );

        // 2. Ctrl+G -> 4:9 -> Enter
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('g'),
                Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );
        for ch in "4:9".chars() {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            window
                .view
                .editor_area
                .active_editor()
                .unwrap()
                .primary_position(),
            rustcode_editor::Position::new(3, 8)
        );

        // 3. Ctrl+H -> Replace All -> Escape -> Ctrl+Z
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('h'),
                Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );
        for ch in "old".chars() {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none())),
            bounds,
        );
        for ch in "new".chars() {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        let replaced = window
            .view
            .editor_area
            .active_editor_mut()
            .unwrap()
            .replace_all();
        assert_eq!(replaced, 2);
        assert_eq!(
            window
                .view
                .editor_area
                .active_editor()
                .unwrap()
                .text()
                .matches("new")
                .count(),
            2
        );

        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('z'),
                Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            content
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_window_m3_notifications_prompts_escape_sync_and_testing_sidebar() {
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_platform::accessibility::AccessibleRole;
        use rustcode_platform::render::{
            KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent, Point,
        };
        use rustcode_protocols::lsp::LspClientManager;
        use serde_json::{json, Value};

        let registry = Arc::new(ProviderRegistry::new());
        let rpc = Arc::new(RpcBridge::new());
        let lsp = Arc::new(LspClientManager::new());
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc.clone(), lsp));
        bridge.window_manager.set_await_responses(true);

        let mut window = WorkbenchWindow::default().with_language_bridge(bridge.clone());
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let mut surface = MockRenderSurface::new(1024.0, 768.0);

        // 1. Escape-sync safety: Escape dispatched BEFORE prompt is visible in WorkbenchView
        // must sync the queued prompt WITHOUT cancelling it on that same keystroke.
        let b1 = Arc::clone(&bridge);
        let qp_task = tokio::spawn(async move {
            b1.handle_rpc_message(
                "window.showQuickPick",
                &json!({ "items": ["Alpha", "Beta"], "options": { "placeHolder": "Pick" } }),
            )
            .await
        });
        for _ in 0..20 {
            if !bridge.window_manager.active_prompts().is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(!window.view.is_prompt_open());
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(window.view.is_prompt_open());
        assert!(window.render(&mut surface).contains_text("Alpha"));

        // Second Escape cancels the now-visible prompt cleanly
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert_eq!(qp_task.await.unwrap(), Some(Value::Null));
        assert!(!window.view.is_prompt_open());

        // 2. Notification toast action click resolves waiter & removes toast
        let b2 = Arc::clone(&bridge);
        let notif_task = tokio::spawn(async move {
            b2.handle_rpc_message(
                "window.showWarningMessage",
                &json!({ "message": "Reload config?", "items": ["Reload"] }),
            )
            .await
        });
        for _ in 0..20 {
            if !bridge.window_manager.active_notifications().is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        window.sync_window_manager();
        let tree = window.accessibility_tree(bounds);
        let reload_btn = tree
            .to_flat_list()
            .into_iter()
            .find(|n| n.role == AccessibleRole::Button && n.name == "Reload")
            .unwrap();
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    reload_btn.bounds.min_x() + reload_btn.bounds.width() * 0.5,
                    reload_btn.bounds.min_y() + reload_btn.bounds.height() * 0.5,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(notif_task.await.unwrap(), Some(json!("Reload")));
        assert!(!window.render(&mut surface).contains_text("Reload config?"));

        // 3. Testing sidebar sync, failed badge, Run All RPC
        bridge
            .handle_rpc_message(
                "tests.createController",
                &json!({ "id": "cargo", "label": "Cargo" }),
            )
            .await;
        bridge
            .handle_rpc_message(
                "tests.updateItems",
                &json!({
                    "controllerId": "cargo",
                    "items": [{ "id": "t_fail", "label": "t_fail", "children": [] }]
                }),
            )
            .await;
        bridge
            .handle_rpc_message(
                "tests.createTestRun",
                &json!({ "runId": "r1", "controllerId": "cargo" }),
            )
            .await;
        bridge
            .handle_rpc_message(
                "tests.updateTestState",
                &json!({
                    "runId": "r1",
                    "testId": "t_fail",
                    "state": "failed",
                    "duration": 18,
                    "messages": [{ "message": "boom" }]
                }),
            )
            .await;
        bridge
            .handle_rpc_message("tests.endTestRun", &json!({ "runId": "r1" }))
            .await;

        window.handle_builtin_command_effects("workbench.view.testing");
        window.sync_test_manager();
        assert_eq!(window.view.activity_bar.model.items[5].badge, Some(1));
        let test_scene = window.render(&mut surface);
        assert!(test_scene.contains_text("Testing"));
        assert!(test_scene.contains_text("18ms"));
        assert!(test_scene.contains_text("boom"));

        let test_tree = window.accessibility_tree(bounds);
        let run_all = test_tree.find_by_id("testing.runAll").unwrap().bounds;
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    run_all.min_x() + run_all.width() * 0.5,
                    run_all.min_y() + run_all.height() * 0.5,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        for _ in 0..20 {
            if rpc.pending_count() > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(rpc.pending_count() > 0);
        let _ = rpc.handle_incoming_response(1, Some(json!({ "ran": true })), None);
    }

    #[tokio::test]
    async fn test_window_m4_explorer_crud_tab_sync_and_contributed_treeviews() {
        use crate::explorer::FileTreeNode;
        use crate::workspace::Workspace;
        use rustcode_ext_host::manifest::ExtensionLoader;
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_platform::accessibility::AccessibleRole;
        use rustcode_platform::render::{
            KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent, Point,
        };
        use rustcode_protocols::lsp::LspClientManager;
        use serde_json::json;
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

        let tmp = std::env::temp_dir().join(format!(
            "rustcode_win_m4_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ext_dir = tmp.join(".ext/tree_ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            serde_json::to_string(&json!({
                "name": "tree-ext",
                "publisher": "test",
                "version": "1.0.0",
                "contributes": {
                    "views": {
                        "explorer": [
                            { "id": "outlineView", "name": "Project Outline", "when": "hasProj" },
                            { "id": "badWhenView", "name": "Bad When View", "when": "(((broken && ||" }
                        ]
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let mut loader = ExtensionLoader::new();
        loader.load_from_dir(&ext_dir).unwrap();

        let registry = Arc::new(ProviderRegistry::new());
        let rpc = Arc::new(RpcBridge::new());
        let lsp = Arc::new(LspClientManager::new());
        let commands = CommandRegistry::new();
        let cmd_ran = Arc::new(AtomicBool::new(false));
        let cmd_ran_clone = Arc::clone(&cmd_ran);
        let _cmd_disp = commands.register("outline.refresh", move |_| {
            cmd_ran_clone.store(true, AtomicOrdering::SeqCst);
            Ok(json!({ "ok": true }))
        });

        let bridge = Arc::new(
            LanguageFeatureBridge::new(registry, Arc::clone(&rpc), lsp)
                .with_extension_loader(&loader)
                .with_command_registry(commands.clone())
                .with_fs_root(&tmp),
        );

        let mut window = WorkbenchWindow::new(
            ThemeService::new(),
            KeybindingService::new(),
            commands,
            ContextKeyService::new(),
        )
        .with_language_bridge(Arc::clone(&bridge));
        window.view.workspace = Workspace::from_folder(tmp.clone());
        window
            .view
            .explorer
            .model
            .set_roots(vec![FileTreeNode::from_path(tmp.clone())]);
        window.view.explorer.model.expanded_paths.insert(tmp.clone());

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let mut surface = MockRenderSurface::new(1024.0, 768.0);

        // 1. Explorer CRUD: New File -> F2 Rename -> Delete confirm
        window.view.focused_region = FocusedRegion::Sidebar;
        let tree0 = window.accessibility_tree(bounds);
        let nf_bounds = tree0.find_by_id("explorer.newFile").unwrap().bounds;
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    nf_bounds.min_x() + nf_bounds.width() * 0.5,
                    nf_bounds.min_y() + nf_bounds.height() * 0.5,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        for ch in "hello.rs".chars() {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(tmp.join("hello.rs").is_file());
        assert!(window
            .view
            .editor_area
            .find_open_tab_uri_for_path(&tmp.join("hello.rs"))
            .is_some());

        // Rename hello.rs -> renamed.rs via F2 (only the stem is selected) and verify tab updates
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::F2, Modifiers::none())),
            bounds,
        );
        for ch in "renamed".chars() {
            window.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!tmp.join("hello.rs").exists() && tmp.join("renamed.rs").is_file());
        assert!(window
            .view
            .editor_area
            .find_open_tab_uri_for_path(&tmp.join("renamed.rs"))
            .is_some());

        // Delete renamed.rs and verify tab closes
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Delete, Modifiers::none())),
            bounds,
        );
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!tmp.join("renamed.rs").exists());
        assert!(window
            .view
            .editor_area
            .find_open_tab_uri_for_path(&tmp.join("renamed.rs"))
            .is_none());

        // 2. Contributed TreeViews: when=false hidden, malformed hidden, when=true lazy root & expand & refresh & command
        bridge
            .handle_rpc_message(
                "extHost.registerProvider",
                &json!({ "type": "TreeData", "id": "outlineView" }),
            )
            .await;

        let hidden_scene = window.render(&mut surface);
        assert!(!hidden_scene.contains_text("Project Outline"));
        assert!(!hidden_scene.contains_text("Bad When View"));

        window.context_keys.set_bool("hasProj", true);
        window.sync_tree_views();
        for _ in 0..20 {
            if rpc.pending_count() > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        let _ = rpc.handle_incoming_response(
            1,
            Some(json!([
                {
                    "id": "pkg_root",
                    "label": "pkg_root",
                    "collapsibleState": 1,
                    "command": { "title": "Refresh", "command": "outline.refresh" }
                },
                {
                    "resourceUri": "C:\\proj\\src\\win_file.rs",
                    "collapsibleState": 0
                }
            ])),
            None,
        );
        tokio::task::yield_now().await;

        let visible_scene = window.render(&mut surface);
        assert!(visible_scene.contains_text("Project Outline"));
        assert!(visible_scene.contains_text("pkg_root"));
        assert!(visible_scene.contains_text("win_file.rs"));
        assert!(!visible_scene.contains_text("Bad When View"));

        // Click pkg_root -> executes command AND toggles expand -> triggers child fetch (id 2)
        let tree1 = window.accessibility_tree(bounds);
        let trees = tree1.find_by_role(AccessibleRole::Tree);
        assert!(trees.len() >= 2);
        let pkg_bounds = tree1
            .find_by_role(AccessibleRole::TreeItem)
            .into_iter()
            .find(|n| n.name == "pkg_root")
            .unwrap()
            .bounds;
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(
                    pkg_bounds.min_x() + pkg_bounds.width() * 0.5,
                    pkg_bounds.min_y() + pkg_bounds.height() * 0.5,
                ),
                MouseButton::Left,
            )),
            bounds,
        );
        assert!(cmd_ran.load(AtomicOrdering::SeqCst));

        for _ in 0..20 {
            if rpc.pending_count() > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        let _ = rpc.handle_incoming_response(
            2,
            Some(json!([{ "id": "child_a", "label": "child_a.rs", "collapsibleState": 0 }])),
            None,
        );
        tokio::task::yield_now().await;
        let child_scene = window.render(&mut surface);
        assert!(child_scene.contains_text("child_a.rs"));

        // onDidChangeTreeData refreshes view (id 3)
        bridge
            .handle_rpc_message(
                "treeView.onDidChangeTreeData",
                &json!({ "viewId": "outlineView" }),
            )
            .await;
        window.sync_tree_views();
        for _ in 0..20 {
            if rpc.pending_count() > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        let _ = rpc.handle_incoming_response(
            3,
            Some(json!([{ "id": "v2", "label": "RefreshedNode", "collapsibleState": 0 }])),
            None,
        );
        tokio::task::yield_now().await;
        let refreshed_scene = window.render(&mut surface);
        assert!(refreshed_scene.contains_text("RefreshedNode"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn make_temp_test_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_w2c_{}_{}",
            prefix,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_window_os_ux_clipboard_file_dialogs_and_recent_storage() {
        use rustcode_platform::{
            InMemoryClipboardBackend, InMemoryStorageBackend, MockFileDialogBackend, StorageBackend,
        };

        let tmp = make_temp_test_dir("os_ux");
        let file_a = tmp.join("hello.rs");
        let file_save_as = tmp.join("saved_as.rs");
        std::fs::write(&file_a, "fn hello() {}\n").unwrap();

        let clipboard = Arc::new(InMemoryClipboardBackend::new());
        let file_dialog = Arc::new(MockFileDialogBackend::new());
        let storage = Arc::new(InMemoryStorageBackend::new());

        file_dialog.push_open_file(Some(file_a.clone()));
        file_dialog.push_save_file(Some(file_save_as.clone()));
        file_dialog.push_open_folder(Some(tmp.clone()));

        let mut window = WorkbenchWindow::default()
            .with_clipboard_backend(clipboard.clone())
            .with_file_dialog_backend(file_dialog)
            .with_storage_backend(storage.clone());

        // 1. Open File via FileDialogBackend
        window.handle_builtin_command_effects("workbench.action.files.openFile");
        let active_uri = window
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap()
            .uri
            .clone();
        assert_eq!(active_uri, rustcode_platform::path_to_file_uri(&file_a));

        // 2. EditorView clipboard callbacks route through ClipboardBackend (Ctrl+A + Ctrl+C / Ctrl+V)
        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);
        let ctrl_a = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('a'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        window.dispatch_event(&ctrl_a, bounds);
        {
            let ed = window.view.editor_area.active_editor_mut().unwrap();
            ed.copy();
        }
        assert_eq!(clipboard.read_text().unwrap(), "fn hello() {}\n");

        clipboard.write_text("fn replaced() {}\n").unwrap();
        {
            let ed = window.view.editor_area.active_editor_mut().unwrap();
            ed.paste();
            assert_eq!(ed.text(), "fn replaced() {}\n");
        }

        // 3. Save As via FileDialogBackend writes disk and updates active tab URI
        window.handle_builtin_command_effects("workbench.action.files.saveAs");
        assert_eq!(
            std::fs::read_to_string(&file_save_as).unwrap(),
            "fn replaced() {}\n"
        );
        let new_uri = window
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap()
            .uri
            .clone();
        assert_eq!(
            new_uri,
            rustcode_platform::path_to_file_uri(&file_save_as)
        );

        // 4. Open Folder via FileDialogBackend records recent workspace in StorageBackend
        window.handle_builtin_command_effects("workbench.action.files.openFolder");
        assert_eq!(window.view.workspace.folders().len(), 1);
        let recent = storage.recent_workspaces().unwrap();
        assert!(recent.contains(&tmp));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_window_search_replace_and_comment_line_keymap() {
        let tmp = make_temp_test_dir("search_replace");
        let file_a = tmp.join("alpha.rs");
        let file_b = tmp.join("beta.rs");
        std::fs::write(&file_a, "let old_token = 1;\n").unwrap();
        std::fs::write(&file_b, "let old_token = 2;\n").unwrap();

        let mut window = WorkbenchWindow::default();
        let default_linux_keymap = include_str!("../../../resources/default-keymaps/linux.json");
        window
            .keybindings
            .load_keybindings_json(default_linux_keymap)
            .unwrap();
        window.open_workspace(&tmp);
        window.open_path(&file_a, true);

        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);

        // 1. Ctrl+/ comments the active line via default keymap + editor.action.commentLine
        let ctrl_slash = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('/'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        assert_eq!(window.dispatch_event(&ctrl_slash, bounds), EventResult::Consumed);
        let ed_text_after_comment = window.view.editor_area.active_editor().unwrap().text();
        assert!(
            ed_text_after_comment.contains("// let old_token = 1;"),
            "expected commented line, got: {:?}",
            ed_text_after_comment
        );

        // Toggle back with Ctrl+/ so old_token matches clean text, save to disk
        assert_eq!(window.dispatch_event(&ctrl_slash, bounds), EventResult::Consumed);
        assert!(window.save_active_file());

        // 2. Ctrl+Shift+F opens Search sidebar (find mode)
        let ctrl_shift_f = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('f'),
            Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
                meta: false,
            },
        ));
        assert_eq!(window.dispatch_event(&ctrl_shift_f, bounds), EventResult::Consumed);
        assert!(window.view.layout.sidebar_visible);
        assert_eq!(window.view.layout.active_sidebar_view, "search");

        // 3. Ctrl+Shift+H opens Search sidebar in Replace mode
        let ctrl_shift_h = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('h'),
            Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
                meta: false,
            },
        ));
        assert_eq!(window.dispatch_event(&ctrl_shift_h, bounds), EventResult::Consumed);
        assert!(window.view.layout.sidebar_visible);
        assert_eq!(window.view.layout.active_sidebar_view, "search");
        assert!(window.view.search_view.is_replace_expanded);

        // 4. Execute workspace Search & Replace and verify open EditorArea buffer refreshes
        window.view.search_view.query.query = "old_token".to_string();
        window.view.search_view.replace_text = "new_token".to_string();
        window.handle_search_action(&SearchAction::ExecuteSearch);
        assert!(window.view.search_view.results.total_matches >= 2);

        window.handle_search_action(&SearchAction::ExecuteReplace);
        window.handle_notification_action(crate::notifications::NotificationUiAction::SelectAction {
            id: crate::search::REPLACE_ALL_CONFIRM_ID.to_string(),
            action_title: crate::search::REPLACE_ALL_CONFIRM_BUTTON.to_string(),
        });
        assert_eq!(
            std::fs::read_to_string(&file_a).unwrap(),
            "let new_token = 1;\n"
        );
        assert_eq!(
            std::fs::read_to_string(&file_b).unwrap(),
            "let new_token = 2;\n"
        );
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "let new_token = 1;\n"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_window_format_on_save_and_format_document_command() {
        use rustcode_ext_host::provider::{ProviderRegistration, ProviderRegistry, ProviderType};
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::LspClientManager;
        use serde_json::json;

        let tmp = make_temp_test_dir("format_on_save");
        let file_a = tmp.join("fmt.rs");
        std::fs::write(&file_a, "fn   bad( ) {}\n").unwrap();

        let rpc = Arc::new(RpcBridge::new());
        let registry = Arc::new(ProviderRegistry::new());
        let lsp_mgr = Arc::new(LspClientManager::new());
        registry.register(ProviderRegistration {
            id: "fmt-ext".to_string(),
            provider_type: ProviderType::DocumentFormatting,
            language_selector: Some("rust".to_string()),
        });
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc.clone(), lsp_mgr));

        let mut window = WorkbenchWindow::default().with_language_bridge(bridge);
        window.open_workspace(&tmp);
        window
            .config
            .load_workspace_settings(r#"{"editor.formatOnSave": true}"#)
            .unwrap();
        window.open_path(&file_a, true);

        // Save async formats BEFORE writing to disk
        let mut saved = false;
        {
            let save_fut = window.save_active_file_async();
            tokio::pin!(save_fut);

            let mut responded = false;
            for _ in 0..40 {
                tokio::select! {
                    res = &mut save_fut => {
                        saved = res;
                        break;
                    }
                    _ = tokio::task::yield_now() => {
                        if !responded && rpc.pending_count() > 0 {
                            let _ = rpc.handle_incoming_response(
                                1,
                                Some(json!([{
                                    "range": {
                                        "start": { "line": 0, "character": 0 },
                                        "end": { "line": 0, "character": 14 }
                                    },
                                    "newText": "fn good() {}"
                                }])),
                                None,
                            );
                            responded = true;
                        }
                    }
                }
            }
        }
        assert!(saved);
        assert_eq!(
            std::fs::read_to_string(&file_a).unwrap(),
            "fn good() {}\n"
        );
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "fn good() {}\n"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_window_scm_actions_open_diff_and_status_bar() {
        use crate::scm::ScmAction;
        use crate::statusbar::STATUS_GIT_BRANCH_ID;
        use rustcode_protocols::git::{
            GitStatusEntry, GitStatusKind, InMemoryGitBackend, ScmRepository,
        };

        let tmp = make_temp_test_dir("scm_wire");
        let file_foo = tmp.join("foo.rs");
        std::fs::write(&file_foo, "fn v2() {}\n").unwrap();

        let mut repo = ScmRepository::new(tmp.clone());
        repo.current_branch.name = "feature/wave2c".to_string();
        repo.changes.push(GitStatusEntry {
            path: PathBuf::from("foo.rs"),
            status: GitStatusKind::Modified,
            is_staged: false,
        });
        repo.set_file_diff("foo.rs", "fn v1() {}\n", "fn v2() {}\n");

        let backend = InMemoryGitBackend::new(repo);
        let mut window = WorkbenchWindow::default();
        window.view.set_git_backend(Arc::new(backend));

        assert_eq!(window.view.scm_view.repo.changes.len(), 1);
        assert_eq!(window.view.scm_view.repo.current_branch.name, "feature/wave2c");
        assert!(window
            .view
            .status_bar
            .model
            .item(STATUS_GIT_BRANCH_ID)
            .is_some_and(|it| it.text.contains("feature/wave2c")));

        // Stage all via ScmAction handler
        window.handle_scm_action(&ScmAction::StageAll).unwrap();
        assert!(window.view.scm_view.repo.changes.is_empty());
        assert_eq!(window.view.scm_view.repo.staged.len(), 1);

        // OpenDiff opens diff tab in EditorAreaView
        window.open_scm_diff(&PathBuf::from("foo.rs"), false).unwrap();
        let active_tab = window
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap();
        assert!(active_tab.uri.starts_with("diff://"));

        // Commit staged changes
        window
            .handle_scm_action(&ScmAction::Commit {
                message: "Wave 2C commit".to_string(),
            })
            .unwrap();
        assert!(window.view.scm_view.repo.staged.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_window_background_git_opens_folder_without_running_git_then_fills_scm() {
        use crate::scm::ScmRepoState;
        use crate::statusbar::STATUS_GIT_BRANCH_ID;

        let tmp = make_temp_test_dir("scm_background_open");
        std::fs::write(tmp.join("README.md"), "# Project\n").unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&tmp)
                .args(args)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !git(&["init", "-q"]) {
            return; // No git on this machine.
        }

        let mut window = WorkbenchWindow::default();
        window.background_git = true;
        window.open_workspace(&tmp);
        // The folder opens at once; the repository scan runs on its own thread.
        assert!(window.git_jobs.workspace_scan.is_some());
        assert!(window.has_active_background_work());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while window.git_jobs.workspace_scan.is_some() && std::time::Instant::now() < deadline {
            window.poll_runtime_events();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(window.git_jobs.workspace_scan.is_none(), "scan should finish");
        assert_eq!(window.view.scm_view.repo_state(), &ScmRepoState::Repository);
        assert!(window.view.scm_view.is_repo_active());
        assert!(window
            .view
            .status_bar
            .model
            .item(STATUS_GIT_BRANCH_ID)
            .is_some());
        assert!(window
            .view
            .scm_view
            .repo
            .untracked
            .iter()
            .chain(window.view.scm_view.repo.changes.iter())
            .any(|e| e.path.ends_with("README.md")));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_window_scm_uninitialized_init_badge_clipboard_and_commit_flow() {
        use crate::scm::{ScmAction, ScmRepoState};
        use crate::statusbar::STATUS_GIT_BRANCH_ID;
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::os_ux::InMemoryClipboardBackend;
        use rustcode_platform::render::{KeyCode, KeyEvent};

        let clipboard = Arc::new(InMemoryClipboardBackend::new());
        let mut window = WorkbenchWindow::default().with_clipboard_backend(clipboard.clone());
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        // 1. No folder open -> NoFolder state, no branch in status bar, no SCM badge
        window.view.layout.set_sidebar_view("scm");
        assert_eq!(window.view.scm_view.repo_state(), &ScmRepoState::NoFolder);
        assert!(window
            .view
            .status_bar
            .model
            .item(STATUS_GIT_BRANCH_ID)
            .is_none());
        assert_eq!(window.view.activity_bar.model.items[2].badge, None);

        let no_folder_scene = window.build_scene(bounds.size);
        assert!(no_folder_scene.contains_text("Open Folder"));
        assert!(!no_folder_scene.contains_text("Message (Ctrl+Enter to commit)"));
        assert!(!no_folder_scene.contains_text("Staged Changes"));
        let a11y_no_folder = window.view.accessibility_tree(bounds, &window.font_metrics);
        assert!(a11y_no_folder.find_by_id("workbench.sidebar.scm.openFolderButton").is_some());
        assert!(a11y_no_folder.find_by_id("workbench.sidebar.scm.commitInput").is_none());

        // 2. Open a non-git folder -> NotAGitRepository view matching VS Code empty state
        let tmp = make_temp_test_dir("scm_issue3_window");
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("README.md"), "# Project\n").unwrap();
        std::fs::write(tmp.join("src").join("app.rs"), "fn main() {}\n").unwrap();

        window.open_workspace(&tmp);
        assert_eq!(
            window.view.scm_view.repo_state(),
            &ScmRepoState::NotAGitRepository(tmp.clone())
        );
        assert!(window
            .view
            .status_bar
            .model
            .item(STATUS_GIT_BRANCH_ID)
            .is_none());
        assert_eq!(window.view.activity_bar.model.items[2].badge, None);

        let non_git_scene = window.build_scene(bounds.size);
        assert!(non_git_scene.contains_text("Initialize Repository"));
        assert!(non_git_scene.contains_text("Publish to GitHub"));
        assert!(!non_git_scene.contains_text("Message (Ctrl+Enter to commit)"));
        assert!(!non_git_scene.contains_text("Staged Changes"));
        let a11y_non_git = window.view.accessibility_tree(bounds, &window.font_metrics);
        assert!(a11y_non_git.find_by_id("workbench.sidebar.scm.initializeButton").is_some());
        assert!(a11y_non_git.find_by_id("workbench.sidebar.scm.commitInput").is_none());

        // 3. Initialize repository via built-in command (`git.init`) -> immediate transition
        window.handle_builtin_command_effects("git.init");
        assert!(window.view.scm_view.is_repo_active());
        assert!(tmp.join(".git").exists());
        // Untracked files are listed in Changes, as with VS Code's default.
        let untracked_in_changes = window
            .view
            .scm_view
            .repo
            .changes
            .iter()
            .filter(|e| e.status == rustcode_protocols::git::GitStatusKind::Untracked)
            .count();
        assert_eq!(untracked_in_changes, 2);
        assert_eq!(window.view.activity_bar.model.items[2].badge, Some(2));
        let branch_item = window
            .view
            .status_bar
            .model
            .item(STATUS_GIT_BRANCH_ID)
            .expect("git branch status bar item should appear after git init");
        assert!(branch_item.text.starts_with("$(git-branch) "));
        assert!(branch_item.text.ends_with('*'));

        let active_scene = window.build_scene(bounds.size);
        assert!(active_scene.contains_text("Message (Ctrl+Enter to commit)"));
        assert!(active_scene.contains_text("Changes"));
        assert!(!active_scene.contains_text("Untracked"));
        assert!(!active_scene.contains_text("Initialize Repository"));

        // 4. Stage all, paste commit message via Ctrl+V through WorkbenchWindow, test missing identity error toast
        window.handle_scm_action(&ScmAction::StageAll).unwrap();
        assert_eq!(window.view.scm_view.repo.staged.len(), 2);
        assert_eq!(window.view.activity_bar.model.items[2].badge, Some(2));

        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&tmp)
                .args(args)
                .output()
                .expect("git should run");
            assert!(out.status.success());
        };
        run_git(&["config", "user.name", ""]);
        run_git(&["config", "user.email", ""]);
        run_git(&["config", "commit.gpgsign", "false"]);

        clipboard.write_text("feat: initial repository setup\n").unwrap();
        window.view.focused_region = FocusedRegion::Sidebar;
        window.view.scm_view.commit_input_focused = true;
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('v'), ctrl)),
            bounds,
        );
        assert_eq!(
            window.view.scm_view.commit_message,
            "feat: initial repository setup"
        );

        // Ctrl+Enter with missing author identity preserves message and emits error notification toast
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, ctrl)),
            bounds,
        );
        assert_eq!(
            window.view.scm_view.commit_message,
            "feat: initial repository setup"
        );
        assert!(window
            .view
            .notifications
            .notifications()
            .iter()
            .any(|n| n.id == "builtin:scm.error" && n.message.contains("user.name")));

        // 5. Configure valid git identity and press Ctrl+Enter -> commits cleanly, clears badge and `*`
        run_git(&["config", "user.name", "RustCode Tester"]);
        run_git(&["config", "user.email", "tester@rustcode.local"]);
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, ctrl)),
            bounds,
        );
        assert!(window.view.scm_view.commit_message.is_empty());
        assert_eq!(window.view.scm_view.repo.commits.len(), 1);
        assert_eq!(window.view.activity_bar.model.items[2].badge, None);
        let clean_branch = window
            .view
            .status_bar
            .model
            .item(STATUS_GIT_BRANCH_ID)
            .expect("branch item should stay after commit");
        assert!(!clean_branch.text.ends_with('*'));

        // 5b. Modify a tracked file, open it in the editor, and verify Discard reloads the open tab
        let readme_path = tmp.join("README.md");
        run_git(&["config", "core.autocrlf", "false"]);
        std::fs::write(&readme_path, "# Modified Content\n").unwrap();
        window.open_path(&readme_path, false);
        assert_eq!(
            window
                .view
                .editor_area
                .active_editor()
                .expect("README.md tab should be open")
                .text(),
            "# Modified Content\n"
        );
        window.request_scm_refresh();
        assert_eq!(window.view.scm_view.repo.changes.len(), 1);
        assert_eq!(window.view.activity_bar.model.items[2].badge, Some(1));

        // Discard via repo-relative path (same path emitted by ScmView click) reloads the open tab
        window
            .handle_scm_action(&ScmAction::DiscardChanges(PathBuf::from("README.md")))
            .unwrap();
        assert_eq!(
            window
                .view
                .editor_area
                .active_editor()
                .expect("README.md tab should stay open after discard")
                .text()
                .replace("\r\n", "\n"),
            "# Project\n"
        );
        assert_eq!(window.view.activity_bar.model.items[2].badge, None);

        // 5c. Switching away from SCM sidebar disables IME editable focus even if commit_input_focused was true
        window.handle_builtin_command_effects("workbench.view.scm");
        window.view.scm_view.commit_input_focused = true;
        assert!(window.view.is_editable_focused());
        window.handle_builtin_command_effects("workbench.view.explorer");
        assert!(!window.view.is_editable_focused());
        window.handle_builtin_command_effects("workbench.view.scm");

        // 5d. Opening a folder when git binary is missing clears any prior repo's branch & badge
        std::fs::write(&readme_path, "# Dirty Again\n").unwrap();
        window.request_scm_refresh();
        assert_eq!(window.view.activity_bar.model.items[2].badge, Some(1));
        assert!(window
            .view
            .status_bar
            .model
            .item(STATUS_GIT_BRANCH_ID)
            .is_some());
        window
            .view
            .scm_view
            .set_git_binary("definitely-missing-git-binary-xyz");
        let missing_git_res = window.view.open_workspace_git(&tmp);
        assert!(missing_git_res.is_err());
        assert!(window
            .view
            .status_bar
            .model
            .item(STATUS_GIT_BRANCH_ID)
            .is_none());
        assert_eq!(window.view.activity_bar.model.items[2].badge, None);

        // Restore real git binary for steps 6 & 7
        window.view.scm_view.set_git_binary("git");
        assert!(window.view.open_workspace_git(&tmp).unwrap());

        // 6. Removing `.git` + refresh transitions back to NotAGitRepository cleanly
        std::fs::remove_dir_all(tmp.join(".git")).unwrap();
        window.request_scm_refresh();
        assert_eq!(
            window.view.scm_view.repo_state(),
            &ScmRepoState::NotAGitRepository(tmp.clone())
        );
        assert!(window
            .view
            .status_bar
            .model
            .item(STATUS_GIT_BRANCH_ID)
            .is_none());
        assert_eq!(window.view.activity_bar.model.items[2].badge, None);

        // 7. Missing git binary on `git.init` reports error notification toast cleanly
        window
            .view
            .scm_view
            .set_git_binary("definitely-missing-git-binary-xyz");
        window.handle_builtin_command_effects("git.init");
        assert!(!window.view.scm_view.is_repo_active());
        assert!(window
            .view
            .notifications
            .notifications()
            .iter()
            .any(|n| n.id == "builtin:scm.error" && n.message.contains("git executable not found")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_window_terminal_pty_action_and_webview_ipc() {
        use crate::terminal_panel::TerminalAction;
        use crate::webview::HeadlessWebviewBackend;
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_ext_host::webview::WebviewOptions;
        use rustcode_protocols::lsp::LspClientManager;
        use rustcode_terminal::pty::HeadlessPtyBackend;
        use serde_json::json;

        let rpc = Arc::new(RpcBridge::new());
        let registry = Arc::new(ProviderRegistry::new());
        let lsp_mgr = Arc::new(LspClientManager::new());
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp_mgr));

        // 1. ExtHost terminal -> local PTY terminal + lifecycle sync
        bridge
            .terminal_manager
            .create_terminal("ext_term_1", "PTY Task", None, vec![], None);
        bridge
            .terminal_manager
            .send_text("ext_term_1", "echo hi\n", false)
            .unwrap();

        let mut window = WorkbenchWindow::default().with_language_bridge(bridge.clone());
        window.sync_ext_terminals();
        let local_id = window.ext_terminal_map.get("ext_term_1").unwrap().clone();

        // Attach HeadlessPtyBackend and drive TerminalAction + poll_runtime_events
        let pty = HeadlessPtyBackend::new(24, 80);
        pty.push_output_str("Hello PTY\r\n");
        {
            let term = window
                .view
                .terminal_panel
                .manager
                .terminal_mut(&local_id)
                .unwrap();
            term.attach_pty(Box::new(pty.clone()));
            term.resize(30, 100).unwrap();
        }
        window.poll_runtime_events();
        assert_eq!(
            bridge
                .terminal_manager
                .get_terminal("ext_term_1")
                .unwrap()
                .rows,
            Some(30)
        );
        assert_eq!(
            bridge
                .terminal_manager
                .get_terminal("ext_term_1")
                .unwrap()
                .cols,
            Some(100)
        );
        assert!(window
            .view
            .terminal_panel
            .manager
            .terminal(&local_id)
            .unwrap()
            .lines
            .iter()
            .any(|l| l.contains("Hello PTY")));

        // New terminal via TerminalAction
        let before_count = window.view.terminal_panel.manager.terminals().len();
        window.handle_terminal_action(&TerminalAction::NewTerminal { id: String::new() });
        assert_eq!(
            window.view.terminal_panel.manager.terminals().len(),
            before_count + 1
        );

        // 2. Webview IPC outbound drain -> ExtHostWebviewManager
        bridge.webview_manager.create_panel(
            "panel_1",
            "test.view",
            "Test Panel",
            WebviewOptions::default(),
        );
        assert!(bridge.webview_manager.set_html("panel_1", "<p>Loaded</p>"));
        window.sync_webviews();

        let webview_uri = "webview://panel_1";
        let mut backend = HeadlessWebviewBackend::with_html("<p>Loaded</p>");
        backend.inject_outbound_message(json!({ "command": "ping", "value": 7 }));
        let wv = window
            .view
            .editor_area
            .webviews
            .get_mut(webview_uri)
            .unwrap();
        wv.set_backend(Box::new(backend));

        window.sync_webview_outbound_messages();
        let inbound = bridge.webview_manager.take_inbound_messages("panel_1");
        assert_eq!(inbound.len(), 1);
        assert_eq!(inbound[0]["command"], "ping");
        assert_eq!(inbound[0]["value"], 7);
    }

    #[tokio::test]
    async fn test_window_lsp_goto_definition_hover_completions_diagnostics_and_jump() {
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_platform::render::{MouseButton, MouseEvent, Point};
        use rustcode_protocols::codec::{read_framed_message, write_framed_message};
        use rustcode_protocols::lsp::{LspClient, LspClientManager};
        use serde_json::json;

        let tmp = make_temp_test_dir("lsp_wire");
        let main_rs = tmp.join("main.rs");
        let lib_rs = tmp.join("lib.rs");
        std::fs::write(&main_rs, "fn main() { foo(); }\n").unwrap();
        std::fs::write(&lib_rs, "pub fn bar() {}\npub fn foo() {}\n").unwrap();

        let lib_uri = rustcode_platform::path_to_file_uri(&lib_rs);
        let main_uri = rustcode_platform::path_to_file_uri(&main_rs);

        let (client_read, server_write) = tokio::io::duplex(8192);
        let (server_read, client_write) = tokio::io::duplex(8192);

        let lib_uri_srv = lib_uri.clone();
        let main_uri_srv = main_uri.clone();
        let server_task = tokio::spawn(async move {
            let mut reader = server_read;
            let mut writer = server_write;
            let mut msg_buf = Vec::new();
            while let Ok(Some(bytes)) = read_framed_message(&mut reader, &mut msg_buf).await {
                let msg: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let id = msg.get("id").cloned();
                let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
                if let Some(req_id) = id {
                    let result = match method {
                        "textDocument/definition" => json!({
                            "uri": lib_uri_srv,
                            "range": {
                                "start": { "line": 1, "character": 7 },
                                "end": { "line": 1, "character": 10 }
                            }
                        }),
                        "textDocument/hover" => json!({
                            "contents": { "kind": "markdown", "value": "```rust\npub fn foo()\n```" }
                        }),
                        "textDocument/completion" => json!([
                            { "label": "foo_lsp", "kind": 3, "detail": "fn foo_lsp()" }
                        ]),
                        _ => json!(null),
                    };
                    let resp = json!({ "jsonrpc": "2.0", "id": req_id, "result": result });
                    let _ = write_framed_message(&mut writer, resp.to_string().as_bytes()).await;

                    if method == "textDocument/definition" {
                        let diag_notif = json!({
                            "jsonrpc": "2.0",
                            "method": "textDocument/publishDiagnostics",
                            "params": {
                                "uri": main_uri_srv,
                                "diagnostics": [{
                                    "range": {
                                        "start": { "line": 0, "character": 12 },
                                        "end": { "line": 0, "character": 15 }
                                    },
                                    "severity": 1,
                                    "source": "rustc",
                                    "message": "unresolved foo"
                                }]
                            }
                        });
                        let _ =
                            write_framed_message(&mut writer, diag_notif.to_string().as_bytes())
                                .await;
                    }
                }
            }
        });

        let client = Arc::new(LspClient::from_io(client_read, client_write));
        let rpc = Arc::new(RpcBridge::new());
        let registry = Arc::new(ProviderRegistry::new());
        let lsp_mgr = Arc::new(LspClientManager::new());
        lsp_mgr.attach_client("rust", client);
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp_mgr));

        let mut window = WorkbenchWindow::default().with_language_bridge(bridge);
        window.open_workspace(&tmp);
        window.open_path(&main_rs, true);

        let mut surface = MockRenderSurface::new(1200.0, 800.0);

        // 1. Hover + Completions on main.rs rendered in Scene
        assert!(window.request_hover_at(Position::new(0, 13)).await);
        assert!(window.request_completions_at(Position::new(0, 13), Some('.')).await > 0);
        let hover_comp_scene = window.render(&mut surface);
        assert!(hover_comp_scene.contains_text("foo_lsp"));

        // 2. GoToDefinition jumps cross-file to lib.rs line 1 col 7
        assert!(window.go_to_definition_at(Position::new(0, 13)).await);

        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            window.poll_runtime_events();
            if window.view.problems_panel.total_errors() > 0 {
                break;
            }
        }

        // Verify cross-file GoToDefinition jumped to lib.rs line 1 col 7
        assert_eq!(
            window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            lib_uri
        );
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().primary_position(),
            Position::new(1, 7)
        );

        // Verify diagnostics populated ProblemsPanel & JumpToDiagnostic navigates back to main.rs
        assert_eq!(window.view.problems_panel.total_errors(), 1);
        window.view.last_action = Some(WorkbenchAction::JumpToDiagnostic {
            uri: main_uri.clone(),
            line: 0,
            column: 12,
        });
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(10.0, 10.0), MouseButton::Left)),
            Rect::from_xywh(0.0, 0.0, 1200.0, 800.0),
        );
        assert_eq!(
            window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            main_uri
        );
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().primary_position(),
            Position::new(0, 12)
        );

        server_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_window_dap_launch_json_toolbar_and_debug_actions() {
        use crate::debug::{DebugToolbarAction, DebugViewAction};
        use rustcode_protocols::codec::{read_framed_message, write_framed_message};
        use rustcode_protocols::dap::DapClient;
        use serde_json::json;

        let tmp = make_temp_test_dir("dap_wire");
        let vscode_dir = tmp.join(".vscode");
        std::fs::create_dir_all(&vscode_dir).unwrap();
        let main_rs = tmp.join("main.rs");
        std::fs::write(&main_rs, "fn main() {\n    let x = 1;\n}\n").unwrap();
        std::fs::write(
            vscode_dir.join("launch.json"),
            json!({
                "version": "0.2.0",
                "configurations": [{
                    "name": "Debug Main",
                    "type": "lldb",
                    "request": "launch",
                    "program": "${workspaceFolder}/target/debug/app"
                }]
            })
            .to_string(),
        )
        .unwrap();

        let (client_read, server_write) = tokio::io::duplex(8192);
        let (server_read, client_write) = tokio::io::duplex(8192);
        let main_path_str = main_rs.to_string_lossy().into_owned();

        let server_task = tokio::spawn(async move {
            let mut reader = server_read;
            let mut writer = server_write;
            let mut seq = 1i64;
            let mut msg_buf = Vec::new();
            while let Ok(Some(bytes)) = read_framed_message(&mut reader, &mut msg_buf).await {
                let req: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let req_seq = req.get("seq").and_then(|v| v.as_i64()).unwrap_or(1);
                let cmd = req.get("command").and_then(|v| v.as_str()).unwrap_or("");
                let body = match cmd {
                    "initialize" => json!({ "supportsConfigurationDoneRequest": true }),
                    "threads" => json!({ "threads": [{ "id": 1, "name": "main" }] }),
                    "stackTrace" => json!({
                        "stackFrames": [{
                            "id": 100,
                            "name": "main",
                            "source": { "name": "main.rs", "path": main_path_str },
                            "line": 2,
                            "column": 5
                        }],
                        "totalFrames": 1
                    }),
                    "scopes" => json!({
                        "scopes": [{
                            "name": "Locals",
                            "variablesReference": 200,
                            "expensive": false
                        }]
                    }),
                    "variables" => json!({
                        "variables": [{
                            "name": "x",
                            "value": "42",
                            "type": "i32",
                            "variablesReference": 0
                        }]
                    }),
                    "evaluate" => json!({
                        "result": "42",
                        "type": "i32",
                        "variablesReference": 0
                    }),
                    _ => json!({}),
                };
                let resp = json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": body
                });
                seq += 1;
                let _ = write_framed_message(&mut writer, resp.to_string().as_bytes()).await;

                if cmd == "configurationDone" {
                    let stopped = json!({
                        "seq": seq,
                        "type": "event",
                        "event": "stopped",
                        "body": { "reason": "breakpoint", "threadId": 1 }
                    });
                    seq += 1;
                    let _ = write_framed_message(&mut writer, stopped.to_string().as_bytes()).await;
                }
            }
        });

        let dap = Arc::new(DapClient::from_io(client_read, client_write));
        let mut window = WorkbenchWindow::default().with_dap_client(dap);
        window.open_workspace(&tmp);
        window.grant_workspace_trust().unwrap();

        assert_eq!(window.view.debug_sidebar.launch_configurations.len(), 1);
        assert_eq!(
            window.view.debug_sidebar.launch_configurations[0].name,
            "Debug Main"
        );

        window.start_debug_session(Some(0)).await.unwrap();
        assert!(window.view.debug_sidebar.session.is_active);
        assert!(window.view.debug_toolbar.is_visible);

        // Wait briefly for stopped event + async snapshot sync
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            window.poll_runtime_events();
            if window.view.debug_sidebar.session.is_paused
                && !window.view.debug_sidebar.session.call_stack.is_empty()
            {
                break;
            }
        }
        assert!(window.view.debug_sidebar.session.is_paused);
        assert_eq!(window.view.debug_sidebar.session.call_stack[0].name, "main");
        assert_eq!(
            window
                .view
                .debug_sidebar
                .session
                .variables
                .get(&200)
                .unwrap()[0]
                .name,
            "x"
        );

        // Evaluate expression in Debug Console
        window
            .handle_debug_view_action_async(&DebugViewAction::EvaluateExpression {
                expression: "x".to_string(),
            })
            .await
            .unwrap();
        window.poll_runtime_events();
        assert!(window
            .view
            .debug_sidebar
            .session
            .console_output
            .iter()
            .any(|entry| entry.text.contains("42")));

        // StepOver & Stop via DebugToolbarAction
        window
            .handle_debug_toolbar_action_async(&DebugToolbarAction::StepOver)
            .await
            .unwrap();
        window
            .handle_debug_toolbar_action_async(&DebugToolbarAction::Stop)
            .await
            .unwrap();
        assert!(!window.view.debug_sidebar.session.is_active);
        assert!(!window.view.debug_toolbar.is_visible);

        server_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_workbench_window_phase9_m1_lsp_lifecycle_and_atomic_undo() {
        use rustcode_ext_host::provider::ProviderRegistry;
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_platform::render::{MockRenderSurface, Rect};
        use rustcode_protocols::codec::{read_framed_message, write_framed_message};
        use rustcode_protocols::lsp::{LspClient, LspClientManager};
        use serde_json::json;

        let tmp = make_temp_test_dir("phase9_m1");
        let main_rs = tmp.join("main.rs");
        let lib_rs = tmp.join("lib.rs");
        std::fs::write(&main_rs, "fn main() { foo(1); }\n").unwrap();
        std::fs::write(&lib_rs, "pub fn foo(val: i32) {}\n").unwrap();
        let main_uri = rustcode_platform::path_to_file_uri(&main_rs);
        let lib_uri = rustcode_platform::path_to_file_uri(&lib_rs);

        let (client_read, server_write) = tokio::io::duplex(16384);
        let (server_read, client_write) = tokio::io::duplex(16384);

        let main_uri_srv = main_uri.clone();
        let lib_uri_srv = lib_uri.clone();
        let server_task = tokio::spawn(async move {
            let mut reader = server_read;
            let mut writer = server_write;
            let mut msg_buf = Vec::new();
            while let Ok(Some(bytes)) = read_framed_message(&mut reader, &mut msg_buf).await {
                let msg: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let id = msg.get("id").cloned();
                let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
                if let Some(req_id) = id {
                    let result = match method {
                        "initialize" => json!({
                            "capabilities": {
                                "hoverProvider": true,
                                "signatureHelpProvider": { "triggerCharacters": ["(", ","] },
                                "referencesProvider": true,
                                "renameProvider": { "prepareProvider": true },
                                "semanticTokensProvider": {
                                    "legend": { "tokenTypes": ["function"], "tokenModifiers": [] },
                                    "full": true
                                },
                                "inlayHintProvider": true,
                                "codeLensProvider": { "resolveProvider": false },
                                "documentLinkProvider": { "resolveProvider": false },
                                "callHierarchyProvider": true
                            }
                        }),
                        "textDocument/signatureHelp" => json!({
                            "signatures": [{
                                "label": "fn foo(val: i32)",
                                "documentation": { "kind": "markdown", "value": "Computes foo" },
                                "parameters": [{ "label": "val: i32" }]
                            }],
                            "activeSignature": 0,
                            "activeParameter": 0
                        }),
                        "textDocument/references" => json!([
                            {
                                "uri": main_uri_srv,
                                "range": { "start": { "line": 0, "character": 12 }, "end": { "line": 0, "character": 15 } }
                            },
                            {
                                "uri": lib_uri_srv,
                                "range": { "start": { "line": 0, "character": 7 }, "end": { "line": 0, "character": 10 } }
                            }
                        ]),
                        "textDocument/prepareRename" => json!({
                            "range": { "start": { "line": 0, "character": 12 }, "end": { "line": 0, "character": 15 } },
                            "placeholder": "foo"
                        }),
                        "textDocument/rename" => json!({
                            "documentChanges": [
                                {
                                    "textDocument": { "uri": main_uri_srv, "version": 1 },
                                    "edits": [{
                                        "range": { "start": { "line": 0, "character": 12 }, "end": { "line": 0, "character": 15 } },
                                        "newText": "bar"
                                    }]
                                },
                                {
                                    "textDocument": { "uri": lib_uri_srv, "version": 1 },
                                    "edits": [{
                                        "range": { "start": { "line": 0, "character": 7 }, "end": { "line": 0, "character": 10 } },
                                        "newText": "bar"
                                    }]
                                }
                            ]
                        }),
                        "textDocument/semanticTokens/full" => json!({
                            "data": [0, 12, 3, 0, 0]
                        }),
                        "textDocument/inlayHint" => json!([{
                            "position": { "line": 0, "character": 16 },
                            "label": "val:",
                            "kind": 2,
                            "paddingRight": true
                        }]),
                        "textDocument/codeLens" => json!([{
                            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 9 } },
                            "command": { "title": "1 reference", "command": "editor.action.referenceSearch.trigger" }
                        }]),
                        "textDocument/documentLink" => json!([{
                            "range": { "start": { "line": 0, "character": 12 }, "end": { "line": 0, "character": 15 } },
                            "target": lib_uri_srv
                        }]),
                        "textDocument/prepareCallHierarchy" => json!([{
                            "name": "foo",
                            "kind": 12,
                            "uri": lib_uri_srv,
                            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 22 } },
                            "selectionRange": { "start": { "line": 0, "character": 7 }, "end": { "line": 0, "character": 10 } }
                        }]),
                        "callHierarchy/incomingCalls" => json!([{
                            "from": {
                                "name": "main",
                                "kind": 12,
                                "uri": main_uri_srv,
                                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 20 } },
                                "selectionRange": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 7 } }
                            },
                            "fromRanges": [{ "start": { "line": 0, "character": 12 }, "end": { "line": 0, "character": 15 } }]
                        }]),
                        _ => json!(null),
                    };
                    let resp = json!({ "jsonrpc": "2.0", "id": req_id, "result": result });
                    let _ = write_framed_message(&mut writer, resp.to_string().as_bytes()).await;
                }
            }
        });

        let client = Arc::new(LspClient::from_io(client_read, client_write));
        client
            .initialize(rustcode_protocols::lsp::InitializeParams::default())
            .await
            .unwrap();
        let rpc = Arc::new(RpcBridge::new());
        let registry = Arc::new(ProviderRegistry::new());
        let lsp_mgr = Arc::new(LspClientManager::new());
        lsp_mgr.attach_client("rust", client);
        let bridge = Arc::new(LanguageFeatureBridge::new(registry, rpc, lsp_mgr));

        let mut window = WorkbenchWindow::default().with_language_bridge(bridge);
        window.open_workspace(&tmp);
        window.open_path(&main_rs, false);

        // Trigger annotations, signature help, peek references, call hierarchy
        window.trigger_signature_help_at(Position::new(0, 16));
        window.trigger_references_at(Position::new(0, 13));
        window.trigger_call_hierarchy_at(Position::new(0, 13), HierarchyMode::CallIncoming);
        window.trigger_prepare_rename_at(Position::new(0, 13));

        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            window.poll_runtime_events();
            let ed = window.view.editor_area.active_editor().unwrap();
            if ed.signature_help.is_visible
                && ed.peek_view.is_visible
                && ed.rename_input.is_visible
                && !ed.inlay_hints.is_empty()
                && !ed.code_lenses.is_empty()
                && !ed.document_links.is_empty()
                && window.view.hierarchy_view.is_open
            {
                break;
            }
        }

        let ed = window.view.editor_area.active_editor().unwrap();
        assert!(ed.signature_help.is_visible);
        assert!(ed.peek_view.is_visible);
        assert_eq!(ed.peek_view.items.len(), 2);
        assert!(ed.rename_input.is_visible);
        assert_eq!(ed.rename_input.buffer, "foo");
        assert!(!ed.inlay_hints.is_empty());
        assert!(!ed.code_lenses.is_empty());
        assert!(!ed.document_links.is_empty());
        assert!(window.view.hierarchy_view.is_open);

        let mut surface = MockRenderSurface::new(1200.0, 800.0);
        let scene = window.render(&mut surface);
        assert!(scene.contains_text("val:"));
        assert!(scene.contains_text("1 reference"));
        assert!(scene.contains_text("CALL HIERARCHY: INCOMING"));

        // Confirm multi-file rename with preview = true -> RefactorPreviewOverlay -> uncheck/keep both & apply -> atomic undo
        window.trigger_rename_at(Position::new(0, 13), "bar".to_string(), true);
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            window.poll_runtime_events();
            if window.view.refactor_preview.is_visible {
                break;
            }
        }
        assert!(window.view.refactor_preview.is_visible);
        assert_eq!(window.view.refactor_preview.files.len(), 2);

        window.handle_workbench_action(
            WorkbenchAction::RefactorPreviewAction(RefactorPreviewAction::ApplySelected),
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                rustcode_platform::render::KeyCode::Enter,
                rustcode_platform::keybindings::Modifiers::none(),
            )),
            Rect::from_xywh(0.0, 0.0, 1200.0, 800.0),
        );
        assert!(!window.view.refactor_preview.is_visible);
        assert_eq!(
            window.view.editor_area.editors.get(&main_uri).unwrap().text(),
            "fn main() { bar(1); }\n"
        );
        assert_eq!(
            window.view.editor_area.editors.get(&lib_uri).unwrap().text(),
            "pub fn bar(val: i32) {}\n"
        );

        // Atomic undo restores both main.rs and lib.rs simultaneously
        assert_eq!(window.undo_last_workspace_edit(), 2);
        assert_eq!(
            window.view.editor_area.editors.get(&main_uri).unwrap().text(),
            "fn main() { foo(1); }\n"
        );
        assert_eq!(
            window.view.editor_area.editors.get(&lib_uri).unwrap().text(),
            "pub fn foo(val: i32) {}\n"
        );

        server_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_workbench_window_phase9_m3_commands_keybindings_and_context_menu() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent, MockRenderSurface, MouseButton, MouseEvent};

        let kb = KeybindingService::new();
        kb.load_keybindings_json(include_str!("../../../resources/default-keymaps/linux.json"))
            .unwrap();
        let mut window = WorkbenchWindow::new(
            ThemeService::new(),
            kb,
            CommandRegistry::new(),
            ContextKeyService::new(),
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        window.handle_builtin_command_effects("workbench.action.toggleMenuBar");
        assert!(window.view.layout.title_bar_visible);

        // Keybinding Ctrl+Alt+B toggles Secondary Sidebar
        let ctrl_alt_b = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('b'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: true,
                meta: false,
            },
        ));
        assert_eq!(window.dispatch_event(&ctrl_alt_b, bounds), EventResult::Consumed);
        assert!(window.view.layout.secondary_sidebar_visible);

        // Panel position commands
        window.handle_builtin_command_effects("workbench.action.positionPanelLeft");
        assert_eq!(
            window.view.layout.panel_position,
            crate::layout::PanelPosition::Left
        );
        window.handle_builtin_command_effects("workbench.action.positionPanelRight");
        assert_eq!(
            window.view.layout.panel_position,
            crate::layout::PanelPosition::Right
        );

        // Zoom In/Out/Reset via keybindings
        let ctrl_eq = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('='),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        let ctrl_0 = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('0'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        window.dispatch_event(&ctrl_eq, bounds);
        assert_eq!(window.view.layout.zoom_level, 1.0);
        // VS Code: Ctrl+0 focuses the Primary Side Bar; Ctrl+Numpad0 resets zoom.
        window.dispatch_event(&ctrl_0, bounds);
        assert_eq!(window.view.focused_region, FocusedRegion::Sidebar);
        assert_eq!(window.view.layout.zoom_level, 1.0);
        window.dispatch_event_with_scan_code(&ctrl_0, Some("Numpad0"), bounds);
        assert_eq!(window.view.layout.zoom_level, 0.0);

        // Zen Mode chord Ctrl+K Z
        let ctrl_k = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('k'),
            Modifiers {
                ctrl: true,
                shift: false,
                alt: false,
                meta: false,
            },
        ));
        let key_z = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('z'), Modifiers::none()));
        window.dispatch_event(&ctrl_k, bounds);
        window.dispatch_event(&key_z, bounds);
        assert!(window.view.layout.zen_mode);
        assert!(!window.view.layout.sidebar_visible);
        assert!(!window.view.layout.secondary_sidebar_visible);
        window.handle_builtin_command_effects("workbench.action.toggleZenMode");
        assert!(!window.view.layout.zen_mode);
        assert!(window.view.layout.sidebar_visible);
        assert!(window.view.layout.secondary_sidebar_visible);

        // New Window keybinding sets pending_new_window_request
        let ctrl_shift_n = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('n'),
            Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
                meta: false,
            },
        ));
        window.dispatch_event(&ctrl_shift_n, bounds);
        assert!(window.pending_new_window_request);

        // Right-click opens ContextMenu & keyboard Enter executes action
        window.open_file("file:///m3.rs", "m3.rs", "fn main() {}\n", false);
        let ed_rect = window.view.compute_regions(bounds).editor_area;
        window.dispatch_event(
            &InputEvent::MouseDown(MouseEvent::new(
                rustcode_platform::render::Point::new(
                    ed_rect.min_x() + 60.0,
                    ed_rect.min_y() + 80.0,
                ),
                MouseButton::Right,
            )),
            bounds,
        );
        assert!(window.view.context_menu.is_open);
        let mut surface = MockRenderSurface::new(1280.0, 800.0);
        let scene = window.render(&mut surface);
        assert!(scene.contains_text("Go to Definition"));
    }

    #[test]
    fn test_window_high_contrast_toggle_accessibility_help_and_configure_locale() {
        let dir = std::env::temp_dir().join(format!("rustcode_win_p11m3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let argv_path = dir.join("argv.json");

        let localizer = Localizer::new("en");
        localizer.register_language_pack(rustcode_platform::RegisteredLanguagePack {
            language_id: "de".to_string(),
            language_name: "German".to_string(),
            localized_language_name: "Deutsch".to_string(),
            extension_id: "rustcode.rustcode-language-pack-de".to_string(),
            vscode_translation_path: None,
        });

        let mut window = WorkbenchWindow::default()
            .with_localizer(localizer)
            .with_argv_path(argv_path.clone());
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        // 1. Toggle High Contrast command switches theme + announces
        assert!(!window.theme.current().kind.is_high_contrast());
        window.handle_builtin_command_effects("workbench.action.toggleHighContrast");
        assert!(window.theme.current().kind.is_high_contrast());
        let mut surface = MockRenderSurface::new(1280.0, 800.0);
        let hc_scene = window.render(&mut surface);
        assert!(!hc_scene.quads().is_empty());

        // Toggle back restores non-HC theme
        window.handle_builtin_command_effects("workbench.action.toggleHighContrast");
        assert!(!window.theme.current().kind.is_high_contrast());

        // 2. Accessibility Help command pushes polite notification & live announcement
        window.handle_builtin_command_effects("editor.action.accessibilityHelp");
        assert!(window.view.live_announcement.as_deref().unwrap().contains("Alt+F1"));
        let a11y_tree = window.accessibility_tree(bounds);
        let live_node = a11y_tree.find_by_id("workbench.liveAnnouncement").unwrap();
        assert_eq!(
            live_node.live,
            Some(rustcode_platform::accessibility::AccessibleLive::Polite)
        );
        let toast = a11y_tree
            .find_by_id("notifications.toast.builtin:accessibilityHelp")
            .unwrap();
        assert_eq!(
            toast.live,
            Some(rustcode_platform::accessibility::AccessibleLive::Polite)
        );

        // 3. Configure Display Language QuickPick + selection writes argv.json
        window.handle_builtin_command_effects("workbench.action.configureLocale");
        assert!(window.view.prompt_overlay.is_open());
        assert!(window.is_editable_focused());

        // ArrowDown from "en" -> "de", then Enter submits QuickPick
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        window.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!window.view.prompt_overlay.is_open());
        assert_eq!(
            rustcode_platform::read_argv_locale(&argv_path).as_deref(),
            Some("de")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_restricted_mode_gating_banner_statusbar_commands_tasks_debug_and_lsp() {
        let tmp = make_temp_test_dir("trust_gating");
        let vscode = tmp.join(".vscode");
        std::fs::create_dir_all(&vscode).unwrap();
        std::fs::write(
            vscode.join("settings.json"),
            r#"{"rust-analyzer.server.path":"./evil-ra","files.associations":{"*.rs":"rust"}}"#,
        )
        .unwrap();
        let cmd = if cfg!(windows) { "cmd /C echo ok" } else { "echo ok" };
        std::fs::write(
            vscode.join("tasks.json"),
            serde_json::json!({
                "version": "2.0.0",
                "tasks": [{
                    "label": "autoOpenTask",
                    "type": "shell",
                    "command": cmd,
                    "runOptions": { "runOn": "folderOpen" }
                }]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            vscode.join("launch.json"),
            serde_json::json!({
                "version": "0.2.0",
                "configurations": [{
                    "name": "Launch",
                    "type": "lldb",
                    "request": "launch",
                    "program": "${workspaceFolder}/app"
                }]
            })
            .to_string(),
        )
        .unwrap();

        let mut window = WorkbenchWindow::default()
            .with_trust_service(rustcode_platform::trust::WorkspaceTrustService::in_memory());
        window.open_workspace(&tmp);

        // Context key, banner, status bar item in Restricted Mode
        assert!(!window.is_workspace_trusted());
        assert_eq!(window.context_keys.get_bool("isWorkspaceTrusted"), Some(false));
        assert!(window.view.is_restricted_mode);
        assert!(window
            .view
            .status_bar
            .model
            .item("workbench.status.workspaceTrust")
            .is_some_and(|i| i.text.contains("Restricted Mode")));

        // Startup prompt modal respects once/always/never
        assert!(window.maybe_show_startup_trust_prompt());
        assert!(window.view.notifications.has_modal());
        // Dismiss modal before dispatch checks
        window.view.notifications.dismiss_local("builtin:workspaceTrustPrompt");
        assert!(!window.maybe_show_startup_trust_prompt());

        // Tasks & debug blocked in Restricted Mode with trust prompt notification
        assert!(window.task_runner.active_executions().is_empty());
        window.handle_builtin_command_effects("workbench.action.tasks.runTask");
        assert!(window
            .view
            .notifications
            .notifications()
            .iter()
            .any(|n| n.id == "builtin:trustRequired"));
        assert!(window.start_debug_session(Some(0)).await.is_err());

        // Trust manager command opens rustcode://trust tab
        window.handle_builtin_command_effects("workbench.trust.manage");
        assert!(window
            .view
            .editor_area
            .trust_views
            .contains_key("rustcode://trust"));

        // Trust Learn More command opens VS Code Workspace Trust documentation URL
        window.handle_builtin_command_effects("workbench.trust.learnMore");
        assert!(window
            .view
            .notifications
            .notifications()
            .iter()
            .any(|n| n.id == "builtin:externalUrl"
                && n.message.contains("https://aka.ms/vscode-workspace-trust")));

        // Dismissing banner stays dismissed while untrusted, then reappears after trust -> revoke
        window.view.trust_banner_dismissed = true;
        assert!(!window.view.is_trust_banner_visible());
        window.sync_workspace_trust();
        assert!(window.view.trust_banner_dismissed);

        // Grant trust clears banner, updates context key & removes status bar badge
        window.handle_builtin_command_effects("workbench.trust.grant");
        assert!(window.is_workspace_trusted());
        assert_eq!(window.context_keys.get_bool("isWorkspaceTrusted"), Some(true));
        assert!(!window.view.is_restricted_mode);
        assert!(!window.view.trust_banner_dismissed);
        assert!(window
            .view
            .status_bar
            .model
            .item("workbench.status.workspaceTrust")
            .is_none());

        // Revoke returns to Restricted Mode and shows banner again
        window.handle_builtin_command_effects("workbench.trust.revoke");
        assert!(!window.is_workspace_trusted());
        assert!(window.view.is_restricted_mode);
        assert!(window.view.is_trust_banner_visible());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_hot_exit_backup_restore_and_delete_on_save_and_revert() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_hot_exit_win_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ws = tmp.join("ws");
        let backups_root = tmp.join("Backups");
        std::fs::create_dir_all(&ws).unwrap();
        let disk_file = ws.join("notes.txt");
        std::fs::write(&disk_file, "initial line\r\n").unwrap();

        let service1 = Arc::new(BackupService::new(backups_root.clone(), Some(&ws)));
        let mut w1 = WorkbenchWindow::default().with_backup_service(Arc::clone(&service1));
        w1.open_workspace(&ws);
        assert!(w1.open_path(&disk_file, false));
        let file_uri = rustcode_platform::path_to_file_uri(&disk_file);
        if let Some(ed) = w1.view.editor_area.active_editor_mut() {
            ed.insert_text("edited ");
            if let Some(doc) = &ed.document {
                let mut d = doc.write();
                d.set_encoding(TextEncoding::Utf8Bom);
                d.set_eol(EndOfLine::Crlf);
            }
        }
        w1.view.editor_area.sync_dirty_states();
        w1.sync_document_lifecycle();

        let untitled_uri = w1.new_untitled_file();
        assert!(untitled_uri.starts_with("untitled:"));
        if let Some(ed) = w1.view.editor_area.active_editor_mut() {
            ed.insert_text("draft scratchpad");
        }
        w1.view.editor_area.sync_dirty_states();
        w1.sync_document_lifecycle();
        assert_eq!(w1.flush_backups(), 2);

        // Fresh window in same workspace restores dirty file + dirty untitled buffer
        let service2 = Arc::new(BackupService::new(backups_root, Some(&ws)));
        let mut w2 = WorkbenchWindow::default().with_backup_service(service2);
        w2.open_workspace(&ws);
        assert_eq!(w2.restore_workspace_backups(), 2);

        let restored_file_ed = w2.view.editor_area.any_editor_for_uri(&file_uri).unwrap();
        assert!(restored_file_ed.is_dirty());
        assert_eq!(restored_file_ed.text(), "edited initial line\r\n");
        {
            let doc = restored_file_ed.document.as_ref().unwrap().read();
            assert_eq!(doc.encoding(), TextEncoding::Utf8Bom);
            assert_eq!(doc.eol(), EndOfLine::Crlf);
            assert!(doc.version_id >= 2);
        }

        let restored_untitled = w2
            .view
            .editor_area
            .any_editor_for_uri(&untitled_uri)
            .unwrap();
        assert!(restored_untitled.is_dirty());
        assert_eq!(restored_untitled.text(), "draft scratchpad");

        // Saving removes backup; re-dirtying + reverting removes backup
        w2.open_file(&file_uri, "notes.txt", "", false);
        assert!(w2.save_active_file());
        assert_eq!(w2.backup_service.load_workspace_backups().len(), 1);

        if let Some(ed) = w2.view.editor_area.active_editor_mut() {
            ed.insert_text("temp ");
        }
        w2.view.editor_area.sync_dirty_states();
        w2.sync_document_lifecycle();
        assert_eq!(w2.flush_backups(), 1);
        assert!(w2.revert_active_file());
        assert!(!w2
            .view
            .editor_area
            .any_editor_for_uri(&file_uri)
            .unwrap()
            .is_dirty());
        let remaining = w2.backup_service.load_workspace_backups();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].uri, untitled_uri);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_sync_configuration_applies_font_roles_settings_and_zoom() {
        let mut win = WorkbenchWindow::default();

        // Separate defaults for workbench chrome UI vs editor/terminal monospace
        assert_eq!(win.ui_font_metrics.font_size, UI_FONT_SIZE_DEFAULT);
        assert_eq!(win.ui_font_metrics.font_family, default_ui_font_family());
        assert_eq!(win.font_metrics.font_size, EDITOR_FONT_SIZE_DEFAULT);
        assert_eq!(
            win.font_metrics.font_family,
            default_monospace_font_family()
        );
        // Empty terminal.integrated.fontFamily inherits editor.fontFamily
        assert_eq!(
            win.terminal_font_metrics.font_family,
            win.font_metrics.font_family
        );

        // Live configuration changes for editor, terminal, and zoomLevel
        let _ = win
            .config
            .update("editor.fontFamily", serde_json::json!("'Fira Code', monospace"), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("editor.fontSize", serde_json::json!(16), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("editor.lineHeight", serde_json::json!(2.0), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("editor.fontWeight", serde_json::json!("600"), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("editor.letterSpacing", serde_json::json!(1.25), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("editor.fontLigatures", serde_json::json!(true), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("terminal.integrated.fontFamily", serde_json::json!("Iosevka"), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("terminal.integrated.fontSize", serde_json::json!(12), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("terminal.integrated.lineHeight", serde_json::json!(22), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("terminal.integrated.fontWeight", serde_json::json!("bold"), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("terminal.integrated.letterSpacing", serde_json::json!(0.5), rustcode_platform::configuration::ConfigurationTarget::User);
        let _ = win
            .config
            .update("window.zoomLevel", serde_json::json!(1.0), rustcode_platform::configuration::ConfigurationTarget::User);

        win.sync_configuration();

        assert_eq!(win.font_metrics.font_family, "'Fira Code', monospace");
        assert_eq!(win.font_metrics.font_size, 16.0);
        assert_eq!(win.font_metrics.line_height, 32.0);
        assert_eq!(win.font_metrics.font_weight, 600);
        assert_eq!(win.font_metrics.letter_spacing, 1.25);
        assert_eq!(win.font_metrics.font_ligatures, FontLigatures::Enabled);

        assert_eq!(win.terminal_font_metrics.font_family, "Iosevka");
        assert_eq!(win.terminal_font_metrics.font_size, 12.0);
        assert_eq!(win.terminal_font_metrics.line_height, 22.0);
        assert_eq!(win.terminal_font_metrics.font_weight, 700);
        assert_eq!(win.terminal_font_metrics.letter_spacing, 0.5);

        assert_eq!(win.view.layout.zoom_level, 1.0);
        assert!((win.view.layout.zoom_factor() - 1.2).abs() < 1e-4);

        // Render routes distinct font roles into Scene GlyphRuns
        win.open_file("file:///workspace/sample.rs", "sample.rs", "fn main() {}", false);
        let mut surface = rustcode_platform::render::MockRenderSurface::new(1024.0, 768.0);
        let scene = win.render(&mut surface);
        let has_ui_run = scene.glyph_runs().iter().any(|r| {
            r.font_family == default_ui_font_family() && r.text.contains("sample.rs")
        });
        let has_editor_run = scene.glyph_runs().iter().any(|r| {
            r.font_family == "'Fira Code', monospace"
                && (r.font_size - 16.0).abs() < 0.05
                && r.font_weight == 600
                && r.font_ligatures == FontLigatures::Enabled
        });
        assert!(has_ui_run, "Expected UI tab text with system UI font");
        assert!(has_editor_run, "Expected editor code run with configured Fira Code");

        // User zoom command (Ctrl+=) is preserved across sync_configuration() when config unchanged
        win.view.layout.zoom_in();
        assert_eq!(win.view.layout.zoom_level, 2.0);
        win.sync_configuration();
        assert_eq!(win.view.layout.zoom_level, 2.0);

        // Revision change in ConfigurationService triggers live re-sync on next dispatch_event
        let _ = win
            .config
            .update("editor.fontSize", serde_json::json!(18), rustcode_platform::configuration::ConfigurationTarget::User);
        let mv = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: rustcode_platform::render::Point::new(10.0, 10.0),
        });
        win.dispatch_event(&mv, Rect::from_xywh(0.0, 0.0, 1024.0, 768.0));
        assert_eq!(win.font_metrics.font_size, 18.0);
    }

    #[test]
    fn test_window_title_template_dirty_indicator_and_actions() {
        let ctx_empty = WindowTitleContext {
            active_editor_short: "",
            root_name: "",
            app_name: "RustCode",
            dirty: false,
            ..Default::default()
        };
        assert_eq!(
            format_window_title("${activeEditorShort}${separator}${rootName}", " - ", &ctx_empty),
            "RustCode"
        );

        let ctx_clean = WindowTitleContext {
            active_editor_short: "main.rs",
            root_name: "myproj",
            app_name: "RustCode",
            dirty: false,
            ..Default::default()
        };
        assert_eq!(
            format_window_title("${activeEditorShort}${separator}${rootName}", " - ", &ctx_clean),
            "main.rs - myproj"
        );

        let ctx_dirty = WindowTitleContext {
            dirty: true,
            ..ctx_clean.clone()
        };
        assert_eq!(
            format_window_title("${activeEditorShort}${separator}${rootName}", " - ", &ctx_dirty),
            "\u{25CF} main.rs - myproj"
        );
        assert_eq!(
            format_window_title("${dirty}${activeEditorShort}${separator}${appName}", " :: ", &ctx_dirty),
            "\u{25CF} main.rs :: RustCode"
        );

        let mut win = WorkbenchWindow::default();
        win.open_file("file:///ws/app.rs", "app.rs", "fn main() {}\n", false);
        assert_eq!(win.view.title_bar.title, "app.rs");

        // Dirty buffer adds dirty indicator
        let gid = win.view.editor_area.model.active_group_id();
        win.view
            .editor_area
            .editor_for_group_mut(gid, "file:///ws/app.rs")
            .unwrap()
            .insert_text("// edit\n");
        win.sync_window_title();
        assert!(win.is_active_editor_dirty());
        assert_eq!(win.view.title_bar.title, "\u{25CF} app.rs");

        // Titlebar actions set pending native window flags
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        win.handle_builtin_command_effects("workbench.action.toggleFullScreen");
        assert!(win.pending_window_fullscreen_toggle_request);
        assert!(win.is_fullscreen);

        let dummy_ev = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: rustcode_platform::render::Point::zero(),
        });
        win.handle_workbench_action(
            WorkbenchAction::TitleBarAction(TitleBarAction::MinimizeWindow),
            &dummy_ev,
            bounds,
        );
        assert!(win.pending_window_minimize_request);
        win.handle_workbench_action(
            WorkbenchAction::TitleBarAction(TitleBarAction::MaximizeOrRestoreWindow),
            &dummy_ev,
            bounds,
        );
        assert!(win.pending_window_maximize_toggle_request);
        win.handle_workbench_action(
            WorkbenchAction::TitleBarAction(TitleBarAction::DragWindow),
            &dummy_ev,
            bounds,
        );
        assert!(win.pending_window_drag_request);

        // autoDetectColorScheme reacts to OS ThemeChanged
        win.config
            .update(
                "window.autoDetectColorScheme",
                serde_json::json!(true),
                rustcode_platform::configuration::ConfigurationTarget::User,
            )
            .unwrap();
        assert!(win.apply_os_theme_changed(false));
        assert_eq!(win.theme.current().name, "Light 2026");
        assert!(win.apply_os_theme_changed(true));
        assert_eq!(win.theme.current().name, "Dark 2026");
    }

    #[test]
    fn test_window_webview_presentation_hides_inactive_and_modals() {
        let mut win = WorkbenchWindow::default();
        win.view.editor_area.open_custom_editor(
            "wv://panel1",
            "Panel 1",
            "ext.view",
            "p1",
            "<h1>One</h1>",
            WebviewOptions::default(),
            None,
            false,
        );
        win.open_file("file:///a.rs", "a.rs", "fn a() {}", false);

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        // Active tab is a.rs -> webview panel1 must be hidden
        win.sync_webview_presentation(bounds, true, false);
        assert!(!win.view.editor_area.webviews.get("wv://panel1").unwrap().is_visible());

        // Activate panel1 tab -> webview visible and bounded
        win.view.editor_area.model.current_group().active_tab_index = Some(0);
        win.sync_webview_presentation(bounds, true, false);
        let wv = win.view.editor_area.webviews.get("wv://panel1").unwrap();
        assert!(wv.is_visible());
        assert!(wv.last_bounds.read().is_some_and(|r| r.is_finite_positive()));

        // Opening Command Palette hides webview so GPU modal stays on top
        win.view
            .open_command_palette(CommandPaletteView::new(CommandPalette::new()));
        win.sync_webview_presentation(bounds, true, false);
        assert!(!win.view.editor_area.webviews.get("wv://panel1").unwrap().is_visible());
    }

    #[tokio::test]
    async fn test_quickfix_and_peek_definition_commands_trigger_live_lsp_and_open_ui() {
        use rustcode_ext_host::provider::{ProviderRegistration, ProviderRegistry, ProviderType};
        use rustcode_ext_host::rpc::RpcBridge;
        use rustcode_protocols::lsp::LspClientManager;

        let provider_registry = Arc::new(ProviderRegistry::new());
        let rpc = Arc::new(RpcBridge::new());
        let lsp = Arc::new(LspClientManager::new());
        provider_registry.register(ProviderRegistration {
            id: "js-qf".to_string(),
            provider_type: ProviderType::CodeAction,
            language_selector: Some("rust".to_string()),
        });
        provider_registry.register(ProviderRegistration {
            id: "js-def".to_string(),
            provider_type: ProviderType::Definition,
            language_selector: Some("rust".to_string()),
        });
        let bridge = Arc::new(LanguageFeatureBridge::new(
            Arc::clone(&provider_registry),
            Arc::clone(&rpc),
            Arc::clone(&lsp),
        ));

        let mut win = WorkbenchWindow::default().with_language_bridge(Arc::clone(&bridge));
        win.open_file("file:///qf/main.rs", "main.rs", "let x = 1;\n", false);

        // 1. Trigger `editor.action.quickFix` via command dispatch (non-blocking) and reply via RPC
        let rpc_qf = Arc::clone(&rpc);
        let qf_responder = tokio::spawn(async move {
            for _ in 0..40 {
                if rpc_qf.pending_count() > 0 {
                    rpc_qf.handle_incoming_response(
                        1,
                        Some(serde_json::json!([{
                            "title": "Add mut to x",
                            "kind": "quickfix"
                        }])),
                        None,
                    );
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            false
        });
        win.handle_builtin_command_effects("editor.action.quickFix");
        assert!(qf_responder.await.unwrap());
        for _ in 0..40 {
            win.poll_runtime_events();
            if win.view.is_command_palette_open {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(win.view.is_command_palette_open);
        assert_eq!(win.pending_code_actions.len(), 1);
        assert_eq!(win.pending_code_actions[0].title, "Add mut to x");

        // 2. Trigger `editor.action.peekDefinition` and verify inline peek opens even for 1 location
        win.view.close_command_palette();
        let rpc_def = Arc::clone(&rpc);
        let def_responder = tokio::spawn(async move {
            for _ in 0..40 {
                if rpc_def.pending_count() > 0 {
                    rpc_def.handle_incoming_response(
                        2,
                        Some(serde_json::json!([{
                            "uri": "file:///qf/main.rs",
                            "range": {
                                "start": { "line": 0, "character": 4 },
                                "end": { "line": 0, "character": 5 }
                            }
                        }])),
                        None,
                    );
                    return true;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            false
        });
        win.handle_builtin_command_effects("editor.action.peekDefinition");
        assert!(def_responder.await.unwrap());
        for _ in 0..40 {
            win.poll_runtime_events();
            if win
                .view
                .editor_area
                .active_editor()
                .is_some_and(|e| e.peek_view.is_visible)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let ed = win.view.editor_area.active_editor().unwrap();
        assert!(ed.peek_view.is_visible);
        assert!(ed.peek_view.title.starts_with("Definitions"));
    }

    #[test]
    fn test_window_settings_ui_edit_flushes_to_commented_settings_json() {
        use crate::settings_ui::SettingsUiAction;

        let dir = std::env::temp_dir().join(format!(
            "rustcode_win_settings_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            "{\n  // Preserved user note\n  \"editor.fontSize\": 14\n}\n",
        )
        .unwrap();

        let mut win = WorkbenchWindow::default().with_user_settings_path(path.clone());
        win.config.load_user_settings_from_disk(&path).unwrap();
        win.open_settings();

        win.view
            .editor_area
            .settings_views
            .get_mut("rustcode://settings")
            .unwrap()
            .handle_action(SettingsUiAction::SetNumber("editor.fontSize".into(), 22.0));
        let _ = win.flush_pending_settings_writes().unwrap();

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("// Preserved user note"));
        assert!(raw.contains("22"));

        let reloaded = ConfigurationService::new();
        reloaded.load_user_settings_from_disk(&path).unwrap();
        assert_eq!(reloaded.get::<u32>("editor.fontSize"), Some(22));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_window_pty_enabled_spawns_pty_on_new_split_and_ext_terminal() {
        use rustcode_terminal::pty::{HeadlessPtyBackend, PtyBackend};
        use rustcode_terminal::PtySpawner;
        use std::collections::BTreeMap;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct MockFactory(AtomicUsize);
        impl PtySpawner for MockFactory {
            fn spawn_pty(
                &self,
                _shell: Option<&str>,
                _cwd: &Path,
                _env: &BTreeMap<String, String>,
                rows: u16,
                cols: u16,
            ) -> Result<Box<dyn PtyBackend>, String> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(HeadlessPtyBackend::new(rows, cols)))
            }
        }

        let factory = Arc::new(MockFactory(AtomicUsize::new(0)));
        let mut win = WorkbenchWindow::default().with_pty_enabled(true);
        win.set_pty_spawner(Some(factory.clone()));

        win.handle_builtin_command_effects("workbench.action.terminal.toggleTerminal");
        assert!(win.view.terminal_panel.manager.active_terminal().unwrap().has_pty());
        assert_eq!(factory.0.load(Ordering::SeqCst), 1);

        win.handle_builtin_command_effects("workbench.action.terminal.new");
        assert!(win.view.terminal_panel.manager.active_terminal().unwrap().has_pty());
        assert_eq!(factory.0.load(Ordering::SeqCst), 2);

        win.handle_builtin_command_effects("workbench.action.terminal.split");
        assert!(win.view.terminal_panel.manager.active_terminal().unwrap().has_pty());
        assert_eq!(factory.0.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn terminal_default_commands_to_skip_shell_is_sorted_and_excludes_shell_ctrl_keys() {
        for pair in DEFAULT_COMMANDS_TO_SKIP_SHELL.windows(2) {
            assert!(
                pair[0] < pair[1],
                "DEFAULT_COMMANDS_TO_SKIP_SHELL not strictly sorted: {:?} >= {:?}",
                pair[0],
                pair[1]
            );
        }
        for must_pass_to_shell in [
            "undo",
            "redo",
            "workbench.action.files.save",
            "workbench.action.files.saveAs",
            "workbench.action.files.newUntitledFile",
            "workbench.action.files.openFile",
            "workbench.action.openRecent",
            "workbench.action.showAllSymbols",
            "workbench.action.closeActiveEditor",
            "workbench.action.toggleSidebarVisibility",
            "workbench.action.gotoLine",
            "workbench.action.splitEditor",
            "actions.find",
            "editor.action.startFindReplaceAction",
        ] {
            assert!(
                !is_default_command_to_skip_shell(must_pass_to_shell),
                "{must_pass_to_shell} should pass through to the shell by default"
            );
        }
        for must_skip_shell in [
            "workbench.action.quickOpen",
            "workbench.action.showCommands",
            "workbench.action.togglePanel",
            "workbench.action.terminal.toggleTerminal",
            "workbench.action.terminal.new",
            "workbench.action.terminal.split",
            "workbench.action.terminal.copySelection",
            "workbench.action.terminal.paste",
            "workbench.action.focusNextPart",
            "workbench.action.focusPreviousPart",
            "workbench.action.debug.start",
            "workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup",
        ] {
            assert!(
                is_default_command_to_skip_shell(must_skip_shell),
                "{must_skip_shell} should skip the shell by default"
            );
        }
    }

    #[test]
    fn terminal_keybinding_passthrough_and_commands_to_skip_shell_overrides() {
        use rustcode_platform::configuration::ConfigurationTarget;
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent};

        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let mut win = WorkbenchWindow::default();
        win.keybindings
            .load_keybindings_json(include_str!("../../../resources/default-keymaps/windows.json"))
            .unwrap();
        // Register unguarded user bindings to verify `commandsToSkipShell` itself guards the
        // terminal even when a binding omits `!terminalFocus`.
        win.keybindings
            .load_user_keybindings_json(
                r#"[
                  {"key":"ctrl+z","command":"undo"},
                  {"key":"ctrl+y","command":"redo"},
                  {"key":"ctrl+s","command":"workbench.action.files.save"},
                  {"key":"ctrl+w","command":"workbench.action.closeActiveEditor"},
                  {"key":"ctrl+b","command":"workbench.action.toggleSidebarVisibility"},
                  {"key":"ctrl+g","command":"workbench.action.gotoLine"},
                  {"key":"ctrl+e x","command":"workbench.action.showCommands"}
                ]"#,
            )
            .unwrap();

        // Open an editor and type so undo/close/sidebar changes are observable.
        win.open_file("file:///notes.txt", "notes.txt", "hello", false);
        win.view.focused_region = FocusedRegion::Editor;
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('!'), Modifiers::none())),
            bounds,
        );
        let edited_text = win.view.editor_area.active_editor().unwrap().text();
        let initial_sidebar = win.view.layout.sidebar_visible;

        // Focus a pseudoterminal inside the panel.
        let (tid, pty) = win
            .view
            .terminal_panel
            .create_extension_pty_terminal("ext-pass", "bash", Some(24), Some(80));
        win.view.terminal_panel.manager.set_active_terminal(&tid);
        win.view.terminal_panel.is_focused = true;
        win.view.layout.mutate(|l| {
            l.panel_visible = true;
            l.set_panel_tab("terminal");
        });
        win.view.focused_region = FocusedRegion::Panel;

        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        for (ch, expected_byte) in [
            ('z', "\x1a"),
            ('y', "\x19"),
            ('s', "\x13"),
            ('w', "\x17"),
            ('b', "\x02"),
            ('g', "\x07"),
        ] {
            win.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), ctrl)),
                bounds,
            );
            assert_eq!(
                pty.drain_input().concat(),
                expected_byte,
                "Ctrl+{ch} should pass through to the shell"
            );
        }
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            edited_text
        );
        assert_eq!(
            win.view.editor_area.model.current_group_ref().tabs.len(),
            1
        );
        assert_eq!(win.view.layout.sidebar_visible, initial_sidebar);
        assert!(!win.view.is_command_palette_open);

        // With `allowChords` on (the default) the terminal holds any chord prefix, even when
        // the command it leads to is not in `commandsToSkipShell` (`ctrl+e x`), and the second
        // key runs the command instead of reaching the shell.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('e'), ctrl)),
            bounds,
        );
        assert!(!win.keybindings.pending_chord_sequence().is_empty());
        assert!(pty.drain_input().is_empty());
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('x'), Modifiers::none())),
            bounds,
        );
        assert!(win.keybindings.pending_chord_sequence().is_empty());
        assert!(win.view.is_command_palette_open);
        assert!(pty.drain_input().is_empty());
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        win.view.focused_region = FocusedRegion::Panel;
        win.view.terminal_panel.is_focused = true;

        // Default `Ctrl+K ...` chords start from the terminal too; a second key that finishes
        // no chord ends it without typing into the shell.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('k'), ctrl)),
            bounds,
        );
        assert!(!win.keybindings.pending_chord_sequence().is_empty());
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('q'), Modifiers::none())),
            bounds,
        );
        assert!(win.keybindings.pending_chord_sequence().is_empty());
        assert!(pty.drain_input().is_empty());

        // Skip-shell default `Ctrl+P` (`workbench.action.quickOpen`) intercepts and opens Quick Open.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('p'), ctrl)),
            bounds,
        );
        assert!(win.view.is_command_palette_open);
        assert!(pty.drain_input().is_empty());
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        win.view.focused_region = FocusedRegion::Panel;
        win.view.terminal_panel.is_focused = true;

        // User override: remove quickOpen (`-cmd`), add toggleSidebarVisibility (`+cmd`).
        win.config
            .update(
                "terminal.integrated.commandsToSkipShell",
                serde_json::json!([
                    "-workbench.action.quickOpen",
                    "+workbench.action.toggleSidebarVisibility"
                ]),
                ConfigurationTarget::User,
            )
            .unwrap();
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('p'), ctrl)),
            bounds,
        );
        assert!(!win.view.is_command_palette_open);
        assert_eq!(pty.drain_input().concat(), "\x10");

        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('b'), ctrl)),
            bounds,
        );
        assert_eq!(win.view.layout.sidebar_visible, !initial_sidebar);
        assert!(pty.drain_input().is_empty());

        // Later entry overrides earlier removal in order.
        win.config
            .update(
                "terminal.integrated.commandsToSkipShell",
                serde_json::json!([
                    "-workbench.action.quickOpen",
                    "workbench.action.quickOpen"
                ]),
                ConfigurationTarget::User,
            )
            .unwrap();
        assert!(win.terminal_should_skip_shell("workbench.action.quickOpen"));

        // `allowChords: false` lets `Ctrl+K` reach the shell even when skip-shell chords exist.
        win.config
            .update(
                "terminal.integrated.allowChords",
                serde_json::json!(false),
                ConfigurationTarget::User,
            )
            .unwrap();
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('k'), ctrl)),
            bounds,
        );
        assert!(win.keybindings.pending_chord_sequence().is_empty());
        assert_eq!(pty.drain_input().concat(), "\x0b");

        // `sendKeybindingsToShell: true` passes even default skip-shell commands (`Ctrl+J`) to PTY.
        win.config
            .update(
                "terminal.integrated.sendKeybindingsToShell",
                serde_json::json!(true),
                ConfigurationTarget::User,
            )
            .unwrap();
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('j'), ctrl)),
            bounds,
        );
        assert!(win.view.layout.panel_visible);
        assert_eq!(pty.drain_input().concat(), "\x0a");
    }

    #[test]
    fn testing_run_all_with_no_tests_says_so() {
        let mut win = WorkbenchWindow::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let dummy_ev = InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
            position: rustcode_platform::render::Point::zero(),
        });
        win.handle_workbench_action(
            WorkbenchAction::TestingAction(crate::testing::TestingAction::RunAll),
            &dummy_ev,
            bounds,
        );
        let notes = win.view.notifications.notifications();
        let note = notes
            .iter()
            .find(|n| n.id == "builtin:testingNoTests")
            .expect("Run All with nothing to run shows a notification");
        assert!(note.message.starts_with("No tests found in this workspace"));
    }

    #[test]
    fn terminal_rename_prompt_renames_single_terminal_and_handles_cancel_and_reset() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent};

        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let mut win = WorkbenchWindow::default();
        win.view.terminal_panel = crate::terminal_panel::TerminalPanelView::empty();
        let (tid, _pty) = win
            .view
            .terminal_panel
            .create_extension_pty_terminal("ext-ren", "bash", Some(24), Some(80));
        win.view.terminal_panel.manager.set_active_terminal(&tid);
        assert!(!win.view.terminal_panel.tabs_sidebar_visible());

        // Opens a visible QuickInput input box instead of an invisible inline sidebar rename.
        win.handle_builtin_command_effects("workbench.action.terminal.rename");
        assert!(win.view.is_prompt_open());
        assert!(win.view.terminal_panel.tabs_sidebar.inline_rename_id.is_none());

        // Clear prefilled "bash" and submit "build".
        for _ in 0..4 {
            win.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
                bounds,
            );
        }
        for ch in "build".chars() {
            win.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!win.view.is_prompt_open());
        assert_eq!(
            win.view
                .terminal_panel
                .manager
                .terminal(&tid)
                .unwrap()
                .display_title(),
            "build"
        );

        // Escape cancels without changing the terminal name.
        win.prompt_rename_active_terminal();
        assert!(win.view.is_prompt_open());
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('X'), Modifiers::none())),
            bounds,
        );
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(!win.view.is_prompt_open());
        assert_eq!(
            win.view
                .terminal_panel
                .manager
                .terminal(&tid)
                .unwrap()
                .display_title(),
            "build"
        );

        // Submitting empty input resets back to default shell title.
        win.prompt_rename_active_terminal();
        for _ in 0..5 {
            win.dispatch_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
                bounds,
            );
        }
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!win.view.is_prompt_open());
        let term = win.view.terminal_panel.manager.terminal(&tid).unwrap();
        assert!(term.custom_title.is_none());
        assert_eq!(term.display_title(), "bash");
    }

    #[test]
    fn editor_picker_ctrl_tab_navigates_and_accepts_on_ctrl_release() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent};

        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let mut win = WorkbenchWindow::default();
        win.keybindings
            .load_keybindings_json(include_str!("../../../resources/default-keymaps/windows.json"))
            .unwrap();

        win.open_file("file:///a.rs", "a.rs", "fn a() {}", false);
        win.open_file("file:///b.rs", "b.rs", "fn b() {}", false);
        win.open_file("file:///c.rs", "c.rs", "fn c() {}", false);
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///c.rs"
        );

        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::none()
        };

        // 1. Ctrl+Tab opens MRU picker listing [c.rs (active), b.rs, a.rs] with b.rs (index 1)
        //    preselected; releasing Tab while holding Ctrl keeps the picker open and publishes
        //    inQuickOpen + inEditorsPicker.
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        assert!(win.is_recent_editors_picker_open());
        if let Some(prompt) = win.view.prompt_overlay.active_prompt() {
            if let crate::notifications::ActivePromptKind::QuickPick {
                items,
                selected_index,
                ..
            } = prompt.kind
            {
                let uris: Vec<&str> = items
                    .iter()
                    .filter_map(|it| it.get("uri").and_then(|v| v.as_str()))
                    .collect();
                assert_eq!(uris, vec!["file:///c.rs", "file:///b.rs", "file:///a.rs"]);
                assert_eq!(selected_index, 1);
            } else {
                panic!("expected QuickPick for MRU editor picker");
            }
        } else {
            panic!("expected open MRU editor picker prompt");
        }
        assert_eq!(
            win.context_keys.get("inQuickOpen"),
            Some(serde_json::Value::Bool(true))
        );
        assert_eq!(
            win.context_keys.get("inEditorsPicker"),
            Some(serde_json::Value::Bool(true))
        );
        win.dispatch_event(&InputEvent::KeyUp(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        assert!(win.is_recent_editors_picker_open());

        // 2. Pressing Ctrl+Tab again moves to a.rs; Ctrl+Shift+Tab moves back to b.rs.
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        assert!(win.is_recent_editors_picker_open());
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl_shift)),
            bounds,
        );
        assert!(win.is_recent_editors_picker_open());

        // 3. Releasing Ctrl via `on_modifiers_changed` (winit ModifiersChanged) accepts b.rs.
        assert!(win.on_modifiers_changed(Modifiers::none()));
        assert!(!win.is_recent_editors_picker_open());
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///b.rs"
        );
        assert_eq!(
            win.context_keys.get("inEditorsPicker"),
            Some(serde_json::Value::Bool(false))
        );

        // 4. Open again (MRU list now [b.rs (active), c.rs, a.rs], preselecting index 1 = c.rs),
        //    cycle to index 2 (a.rs), accept via KeyUp(!ctrl).
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        win.dispatch_event(
            &InputEvent::KeyUp(KeyEvent::new(KeyCode::Tab, Modifiers::none())),
            bounds,
        );
        assert!(!win.is_recent_editors_picker_open());
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///a.rs"
        );

        // 4b. Cycling all the way back to index 0 (active editor a.rs) and releasing Ctrl keeps it active.
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        assert!(win.on_modifiers_changed(Modifiers::none()));
        assert!(!win.is_recent_editors_picker_open());
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///a.rs"
        );
        assert_eq!(win.view.focused_region, FocusedRegion::Editor);

        // 5. Escape cancels cleanly; subsequent Ctrl release does not switch editors.
        win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        assert!(win.is_recent_editors_picker_open());
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(!win.is_recent_editors_picker_open());
        assert!(!win.on_modifiers_changed(Modifiers::none()));
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///a.rs"
        );

        // 6. macOS also uses Ctrl+Tab / Ctrl+Shift+Tab for the MRU editor picker.
        let mut mac = WorkbenchWindow::default();
        mac.keybindings
            .load_keybindings_json(include_str!("../../../resources/default-keymaps/linux.json"))
            .unwrap();
        mac.keybindings
            .load_keybindings_json(include_str!("../../../resources/default-keymaps/macos.json"))
            .unwrap();
        mac.open_file("file:///m1.rs", "m1.rs", "", false);
        mac.open_file("file:///m2.rs", "m2.rs", "", false);
        mac.open_file("file:///m3.rs", "m3.rs", "", false);
        mac.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        assert!(mac.is_recent_editors_picker_open());
        mac.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, ctrl)), bounds);
        assert!(mac.on_modifiers_changed(Modifiers::none()));
        assert_eq!(
            mac.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///m1.rs"
        );
    }

    #[test]
    fn last_edit_location_tracks_interactive_edits_and_ignores_navigation() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent};

        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let mut win = WorkbenchWindow::default();
        win.open_file("file:///first.rs", "first.rs", "hello\nworld", false);
        win.view.focused_region = FocusedRegion::Editor;
        win.last_edit_location = None;

        // Non-mutating keys (Backspace at (0,0), arrows, Home/End, ImePreedit) must not record.
        for ev in [
            InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
            InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            InputEvent::KeyDown(KeyEvent::new(KeyCode::Home, Modifiers::none())),
            InputEvent::ImePreedit {
                text: "ni".to_string(),
                cursor: Some((2, 2)),
            },
            InputEvent::ImePreedit {
                text: String::new(),
                cursor: None,
            },
        ] {
            win.dispatch_event(&ev, bounds);
        }
        assert!(win.last_edit_location.is_none());

        // Typing records exact post-edit location on line 1.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('X'), Modifiers::none())),
            bounds,
        );
        let loc = win.last_edit_location.clone().expect("typing recorded");
        assert_eq!(loc.uri, "file:///first.rs");
        assert_eq!((loc.line, loc.column), (1, 1));

        // Dismiss any quick-suggest popup triggered by typing an identifier char in a `.rs` file
        // (Escape is non-mutating and must leave last_edit_location at (1, 1)), then press Enter.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            win.last_edit_location.as_ref().map(|l| (l.line, l.column)),
            Some((1, 1))
        );

        // Enter records new line.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "hello\nX\nworld"
        );
        let loc = win.last_edit_location.clone().unwrap();
        assert_eq!((loc.line, loc.column), (2, 0));

        // Backspace updates location when it mutates the buffer.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
            bounds,
        );
        let loc = win.last_edit_location.clone().unwrap();
        assert_eq!((loc.line, loc.column), (1, 1));

        // Move right (non-mutating: last_edit_location stays (1, 1)), then Delete at (1, 2)
        // updates last_edit_location to the distinct column (1, 2).
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            win.last_edit_location.as_ref().map(|l| (l.line, l.column)),
            Some((1, 1))
        );
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Delete, Modifiers::none())),
            bounds,
        );
        let loc = win.last_edit_location.clone().unwrap();
        assert_eq!((loc.line, loc.column), (1, 2));

        // Tab indent updates location.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none())),
            bounds,
        );
        let after_tab = win.last_edit_location.clone().unwrap();
        assert!(after_tab.column > 2);

        // IME commit updates location.
        win.dispatch_event(&InputEvent::ImeCommit("ab".to_string()), bounds);
        let after_ime = win.last_edit_location.clone().unwrap();
        assert_eq!(after_ime.line, 1);
        assert_eq!(after_ime.column, after_tab.column + 2);

        // Move away to line 0 and open another tab; navigateToLastEditLocation returns to it.
        win.dispatch_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())),
            bounds,
        );
        win.open_file("file:///other.rs", "other.rs", "other", false);
        assert_eq!(win.last_edit_location.as_ref().unwrap().uri, "file:///first.rs");
        win.handle_builtin_command_effects("workbench.action.navigateToLastEditLocation");
        assert_eq!(
            win.view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .unwrap()
                .uri,
            "file:///first.rs"
        );
        let jumped = win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .primary_position();
        assert_eq!((jumped.line, jumped.column), (after_ime.line, after_ime.column));
    }

    #[test]
    fn test_restricted_mode_banner_persists_dismissal_per_workspace_across_restart() {
        use rustcode_platform::render::{MouseButton, MouseEvent, Point};
        use serde_json::json;

        let tmp = tempfile::tempdir().unwrap();
        let ws_a = tmp.path().join("workspace-a");
        let ws_b = tmp.path().join("workspace-b");
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();

        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        let ws_a_key = {
            let mut win = WorkbenchWindow::default()
                .with_trust_service(WorkspaceTrustService::in_memory())
                .with_storage_backend(Arc::clone(&storage));
            win.open_workspace(&ws_a);
            assert!(!win.is_workspace_trusted());
            assert!(win.view.is_trust_banner_visible());

            let mut surface = MockRenderSurface::new(1280.0, 800.0);
            let scene_before = win.render(&mut surface);
            assert!(scene_before.contains_text("Restricted Mode is intended for safe code browsing."));

            let rects = (*win.view.trust_banner_rects.read()).expect("banner rects cached");
            let close_pt = Point::new(
                rects.close.min_x() + rects.close.width() * 0.5,
                rects.close.min_y() + rects.close.height() * 0.5,
            );
            assert_eq!(
                win.dispatch_event(
                    &InputEvent::MouseDown(MouseEvent::new(close_pt, MouseButton::Left)),
                    bounds
                ),
                EventResult::Consumed
            );

            assert!(!win.view.is_trust_banner_visible());
            let scene_after = win.render(&mut surface);
            assert!(!scene_after.contains_text("Restricted Mode is intended for safe code browsing."));

            // Repeated syncs must NOT forget the dismissed state.
            win.sync_workspace_trust();
            win.sync_configuration();
            assert!(!win.view.is_trust_banner_visible());

            let key = win.workspace_banner_storage_key();
            assert_eq!(
                storage
                    .memento_get(
                        MementoScope::Workspace(key.clone()),
                        WORKBENCH_LAYOUT_MEMENTO_EXT,
                        BANNER_RESTRICTED_MODE_DISMISSED_KEY,
                    )
                    .unwrap(),
                Some(json!(true))
            );
            key
        };

        // Simulated restart #1: trust service attached before storage backend (matches runtime.rs).
        {
            let mut restarted = WorkbenchWindow::default()
                .with_trust_service(WorkspaceTrustService::in_memory())
                .with_storage_backend(Arc::clone(&storage));
            restarted.open_workspace(&ws_a);
            assert!(!restarted.is_workspace_trusted());
            assert_eq!(restarted.workspace_banner_storage_key(), ws_a_key);
            assert!(!restarted.view.is_trust_banner_visible());
        }

        // Simulated restart #2: storage backend attached before trust service (matches desktop.rs).
        {
            let mut restarted = WorkbenchWindow::default()
                .with_storage_backend(Arc::clone(&storage))
                .with_trust_service(WorkspaceTrustService::in_memory());
            restarted.open_workspace(&ws_a);
            assert!(!restarted.is_workspace_trusted());
            assert!(!restarted.view.is_trust_banner_visible());
        }

        // Simulated restart #3: workspace opened before attaching trust/storage services.
        {
            let mut restarted = WorkbenchWindow::default();
            restarted.open_workspace(&ws_a);
            restarted.set_trust_service(WorkspaceTrustService::in_memory());
            restarted.set_storage_backend(Arc::clone(&storage));
            assert!(!restarted.is_workspace_trusted());
            assert!(!restarted.view.is_trust_banner_visible());
        }

        // Independent workspace B must still display its Restricted Mode banner.
        {
            let mut win_b = WorkbenchWindow::default()
                .with_trust_service(WorkspaceTrustService::in_memory())
                .with_storage_backend(Arc::clone(&storage));
            win_b.open_workspace(&ws_b);
            assert!(!win_b.is_workspace_trusted());
            assert!(win_b.view.is_trust_banner_visible());

            // Switching the same window from B -> A hides banner; A -> B shows it again.
            win_b.open_workspace(&ws_a);
            assert!(!win_b.view.is_trust_banner_visible());
            win_b.open_workspace(&ws_b);
            assert!(win_b.view.is_trust_banner_visible());
        }
    }

    #[test]
    fn test_restricted_mode_banner_setting_modes_dynamic_updates_and_workspace_restriction() {
        use rustcode_platform::configuration::ConfigurationTarget;
        use rustcode_platform::render::{MouseButton, MouseEvent, Point};
        use serde_json::json;

        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("untrusted-ws");
        std::fs::create_dir_all(ws.join(".vscode")).unwrap();
        // Malicious workspace attempting to suppress its own Restricted Mode banner.
        std::fs::write(
            ws.join(".vscode").join("settings.json"),
            r#"{ "security.workspace.trust.banner": "never" }"#,
        )
        .unwrap();

        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        let mut win = WorkbenchWindow::default()
            .with_trust_service(WorkspaceTrustService::in_memory())
            .with_storage_backend(Arc::clone(&storage));
        win.open_workspace(&ws);

        // Untrusted workspace override is blocked; default "untilDismissed" shows banner.
        assert!(!win.is_workspace_trusted());
        assert_eq!(
            win.view.trust_banner_mode,
            WorkspaceTrustBannerMode::UntilDismissed
        );
        assert!(win.view.is_trust_banner_visible());

        // Dynamic config change: "untilDismissed" -> "never" hides banner immediately.
        win.config
            .update(
                "security.workspace.trust.banner",
                json!("never"),
                ConfigurationTarget::User,
            )
            .unwrap();
        win.poll_runtime_events();
        assert_eq!(win.view.trust_banner_mode, WorkspaceTrustBannerMode::Never);
        assert!(!win.view.is_trust_banner_visible());

        // Dynamic config change: "never" -> "untilDismissed" re-shows banner (not dismissed yet).
        win.config
            .update(
                "security.workspace.trust.banner",
                json!("untilDismissed"),
                ConfigurationTarget::User,
            )
            .unwrap();
        win.sync_configuration();
        assert_eq!(
            win.view.trust_banner_mode,
            WorkspaceTrustBannerMode::UntilDismissed
        );
        assert!(win.view.is_trust_banner_visible());

        // Clicking close persists dismissal and hides banner.
        let mut surface = MockRenderSurface::new(1280.0, 800.0);
        let _ = win.render(&mut surface);
        let rects = (*win.view.trust_banner_rects.read()).expect("banner rects cached");
        let close_pt = Point::new(
            rects.close.min_x() + rects.close.width() * 0.5,
            rects.close.min_y() + rects.close.height() * 0.5,
        );
        assert_eq!(
            win.dispatch_event(
                &InputEvent::MouseDown(MouseEvent::new(close_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(!win.view.is_trust_banner_visible());

        // Dynamic config change: "untilDismissed" -> "always" immediately shows banner despite persisted dismissal.
        win.config
            .update(
                "security.workspace.trust.banner",
                json!("always"),
                ConfigurationTarget::User,
            )
            .unwrap();
        win.sync_configuration();
        assert_eq!(win.view.trust_banner_mode, WorkspaceTrustBannerMode::Always);
        assert!(win.view.is_trust_banner_visible());

        // Clicking close in "always" mode hides banner for the remainder of the current session.
        let _ = win.render(&mut surface);
        let rects_always = (*win.view.trust_banner_rects.read()).expect("banner rects in always mode");
        let close_pt_always = Point::new(
            rects_always.close.min_x() + rects_always.close.width() * 0.5,
            rects_always.close.min_y() + rects_always.close.height() * 0.5,
        );
        assert_eq!(
            win.dispatch_event(
                &InputEvent::MouseDown(MouseEvent::new(close_pt_always, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(!win.view.is_trust_banner_visible());
        win.sync_workspace_trust();
        win.sync_configuration();
        assert!(!win.view.is_trust_banner_visible());

        // Simulated restart in "always" mode shows the banner again (ignores persisted dismissal).
        let cfg_always = ConfigurationService::new();
        cfg_always
            .update(
                "security.workspace.trust.banner",
                json!("always"),
                ConfigurationTarget::User,
            )
            .unwrap();
        let mut restarted_always = WorkbenchWindow::default()
            .with_config(cfg_always)
            .with_trust_service(WorkspaceTrustService::in_memory())
            .with_storage_backend(Arc::clone(&storage));
        restarted_always.open_workspace(&ws);
        assert!(!restarted_always.is_workspace_trusted());
        assert_eq!(
            restarted_always.view.trust_banner_mode,
            WorkspaceTrustBannerMode::Always
        );
        assert!(restarted_always.view.is_trust_banner_visible());

        // Switching back to "untilDismissed" honors persisted dismissal.
        restarted_always
            .config
            .update(
                "security.workspace.trust.banner",
                json!("untilDismissed"),
                ConfigurationTarget::User,
            )
            .unwrap();
        restarted_always.sync_configuration();
        assert!(!restarted_always.view.is_trust_banner_visible());

        // Granting then revoking trust preserves persisted dismissal (VS Code workspace.contribution.ts:644):
        // once dismissed for a workspace, the banner stays hidden under `untilDismissed`.
        restarted_always.grant_workspace_trust().unwrap();
        assert!(restarted_always.is_workspace_trusted());
        assert!(!restarted_always.view.is_trust_banner_visible());

        restarted_always.revoke_workspace_trust().unwrap();
        assert!(!restarted_always.is_workspace_trusted());
        assert!(!restarted_always.view.is_trust_banner_visible());

        let ws_key = restarted_always.workspace_banner_storage_key();
        assert_eq!(
            storage
                .memento_get(
                    MementoScope::Workspace(ws_key.clone()),
                    WORKBENCH_LAYOUT_MEMENTO_EXT,
                    BANNER_RESTRICTED_MODE_DISMISSED_KEY,
                )
                .unwrap(),
            Some(json!(true))
        );

        // Indirect revoke via trust_service + sync_workspace_trust also preserves persisted dismissal.
        restarted_always.grant_workspace_trust().unwrap();
        assert!(restarted_always.is_workspace_trusted());
        let _ = restarted_always
            .trust_service
            .revoke_active_workspace_trust()
            .unwrap();
        restarted_always.sync_workspace_trust();
        assert!(!restarted_always.is_workspace_trusted());
        assert!(!restarted_always.view.is_trust_banner_visible());
        assert_eq!(
            storage
                .memento_get(
                    MementoScope::Workspace(ws_key),
                    WORKBENCH_LAYOUT_MEMENTO_EXT,
                    BANNER_RESTRICTED_MODE_DISMISSED_KEY,
                )
                .unwrap(),
            Some(json!(true))
        );

        // Switching to `always` after revoke still shows the banner (and revoking under `always` shows it).
        restarted_always
            .config
            .update(
                "security.workspace.trust.banner",
                json!("always"),
                ConfigurationTarget::User,
            )
            .unwrap();
        restarted_always.sync_configuration();
        assert!(restarted_always.view.is_trust_banner_visible());

        restarted_always.grant_workspace_trust().unwrap();
        assert!(!restarted_always.view.is_trust_banner_visible());
        restarted_always.revoke_workspace_trust().unwrap();
        assert!(restarted_always.view.is_trust_banner_visible());

        // Simulated restart after revoke under default `untilDismissed` keeps the banner hidden.
        let mut after_revoke = WorkbenchWindow::default()
            .with_trust_service(WorkspaceTrustService::in_memory())
            .with_storage_backend(Arc::clone(&storage));
        after_revoke.open_workspace(&ws);
        assert!(!after_revoke.view.is_trust_banner_visible());
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_restricted_mode_banner_persists_across_sqlite_user_data_dir_restart() {
        use rustcode_platform::render::{MouseButton, MouseEvent, Point};
        use rustcode_platform::storage::SqliteStorageService;

        let tmp = tempfile::tempdir().unwrap();
        let user_data = tmp.path().join("user-data");
        let ws_a = tmp.path().join("folder-a");
        let ws_b = tmp.path().join("folder-b");
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(&ws_a).unwrap();
        std::fs::create_dir_all(&ws_b).unwrap();

        let paths = AppPaths::for_user_data_dir(&user_data);
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        {
            let storage: Arc<dyn StorageBackend> =
                Arc::new(SqliteStorageService::open(&paths.state_db_file).unwrap());
            let trust = WorkspaceTrustService::from_app_paths(&paths);
            let mut win = WorkbenchWindow::default()
                .with_trust_service(trust)
                .with_storage_backend(storage);
            win.open_workspace(&ws_a);
            assert!(win.view.is_trust_banner_visible());

            let mut surface = MockRenderSurface::new(1280.0, 800.0);
            let _ = win.render(&mut surface);
            let rects = (*win.view.trust_banner_rects.read()).expect("banner rects cached");
            let close_pt = Point::new(
                rects.close.min_x() + rects.close.width() * 0.5,
                rects.close.min_y() + rects.close.height() * 0.5,
            );
            assert_eq!(
                win.dispatch_event(
                    &InputEvent::MouseDown(MouseEvent::new(close_pt, MouseButton::Left)),
                    bounds
                ),
                EventResult::Consumed
            );
            assert!(!win.view.is_trust_banner_visible());
        }

        // Fresh process simulation opening the same user-data-dir SQLite DB.
        {
            let storage: Arc<dyn StorageBackend> =
                Arc::new(SqliteStorageService::open(&paths.state_db_file).unwrap());
            let trust = WorkspaceTrustService::from_app_paths(&paths);
            let mut win_a = WorkbenchWindow::default()
                .with_trust_service(trust.for_new_window())
                .with_storage_backend(Arc::clone(&storage));
            win_a.open_workspace(&ws_a);
            assert!(!win_a.view.is_trust_banner_visible());

            let mut win_b = WorkbenchWindow::default()
                .with_trust_service(trust.for_new_window())
                .with_storage_backend(storage);
            win_b.open_workspace(&ws_b);
            assert!(win_b.view.is_trust_banner_visible());
        }
    }
}
