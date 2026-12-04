//! `rustcode-ext-host` — Layer 4: Extension Host Subsystem.
//!
//! Manages VS Code extension discovery, manifest parsing (`package.json`),
//! MessagePack binary RPC communication with the JS runtime, and provider callbacks.

pub mod auth;
pub mod comments;
pub mod debug;
pub mod env;
pub mod manifest;
pub mod marketplace;
pub mod notebook;
pub mod output;
pub mod process;
pub mod profiler;
pub mod provider;
pub mod rpc;
pub mod runtime_health;
pub mod scm;
pub mod secrets;
pub mod storage;
pub mod tasks;
pub mod terminal;
pub mod testing;
pub mod vfs;
pub mod watcher;
pub mod webview;
pub mod window;

pub use auth::{
    AuthEventListener, ExtAuthAccountInfo, ExtAuthEvent, ExtAuthProviderInfo, ExtAuthSessionInfo,
    ExtHostAuthManager,
};
pub use comments::{
    CommentAuthor, CommentControllerState, CommentData, CommentEventListener, CommentReaction,
    CommentThreadState, ExtCommentEvent, ExtHostCommentsManager,
};
pub use debug::{
    CustomDebugRequestHandler, DebugEventListener, ExtDebugBreakpoint, ExtDebugConsoleEntry,
    ExtDebugCustomEvent, ExtDebugEvent, ExtDebugProviderInfo, ExtDebugSessionState,
    ExtHostDebugManager,
};
pub use env::{
    is_valid_external_uri, ClipboardBackend, EnvEventListener, EnvVarMutator, EnvVarMutatorOptions,
    EnvVarMutatorType, ExtEnvEvent, ExtEnvVarCollectionEntry, ExtEnvironmentInfo,
    ExtHostEnvManager, ExtHostEnvVarManager, ExternalUriMapper, ExternalUriOpener,
    InMemoryClipboardBackend, OsClipboardBackend, OsExternalUriOpener,
    RecordingExternalUriOpener,
};
pub use manifest::{
    parse_vscode_engine_version, ActivationEvent, AuthenticationContribution,
    BreakpointContribution, ColorContribution, ColorDefaults, ContributedCommand, ContributedItem,
    Contributions, CustomEditorContribution, CustomEditorSelector, DebuggerContribution,
    ExtensionBadge, ExtensionContributionRegistry, ExtensionLoader, ExtensionManifest,
    ExtensionSnapshot, GrammarContribution, IconThemeContribution, JsonValidationContribution,
    JsonValidationEntry, JsonValidationFileMatch, JsonValidationRegistry, KeybindingContribution,
    LanguageContribution, LoadedExtension, LocalizationContribution, LocalizationTranslation,
    MenuContribution, NotebookContribution, NotebookPreloadContribution,
    NotebookRendererContribution, NotebookSelector, ProductIconThemeContribution,
    ResourceLabelFormatterContribution, ResourceLabelFormatting,
    SemanticTokenModifierContribution, SemanticTokenScopeContribution,
    SemanticTokenTypeContribution, SnippetContribution, SubmenuContribution,
    TaskDefinitionContribution, TerminalContribution, TerminalProfileContribution,
    ThemeContribution, TypeScriptServerPluginContribution, ViewContainerContribution,
    ViewContribution, ViewWelcomeContribution, WalkthroughContribution,
    WalkthroughStepContribution,
};
pub use marketplace::{
    curated_catalog, current_target_platform, is_newer_version, resolve_marketplace_url,
    search_curated_catalog, CurlHttpTransport, ExtensionAutoUpdater, ExtensionDownloader,
    ExtensionFiles, ExtensionInstaller, ExtensionMetadata, ExtensionUpdateAvailable,
    HttpTransport, InstalledExtensionMeta, MarketplaceClient, MarketplaceError, MockHttpTransport,
    SearchResponse, SemverVersion, WorkspaceExtensionsRecommendations, DEFAULT_OPEN_VSX_API_URL,
};
pub use notebook::{
    ExtHostNotebookManager, ExtNotebookCellData, ExtNotebookCellKind, ExtNotebookCellOutput,
    ExtNotebookCellOutputItem, ExtNotebookData, NotebookCellExecutionState,
    NotebookControllerInfo, NotebookEventListener, NotebookSerializerInfo,
};
pub use output::{
    ExtHostOutputManager, ExtLogLevel, OutputChannelEvent, OutputChannelState, OutputEventListener,
};
pub use profiler::{
    ExtHostMemoryStats, ExtHostProfileSnapshot, ExtHostProfiler, ExtensionActivationProfile,
    RpcMethodMetrics,
};
pub use provider::{
    score_document_filters, DiagnosticCollectionManager, DocumentFilter, ExtDeactivationRecord,
    ExtLanguageConfigurationEntry, ExtLanguageStatusItem, ExtStatusBarItem, ExtStatusBarItemMeta,
    ExtStatusBarManager, ExtStatusBarMessage, ExtWorkspaceFolder, LanguageFeatureBridge,
    OpenDocumentSnapshot, ProviderRegistration, ProviderRegistry, ProviderType, TreeItem,
    TreeItemCheckbox, TreeItemCollapsibleState, TreeRefreshEvent, TreeViewOptionsMeta,
    TreeViewRevealRequest, TreeViewRuntimeMeta,
};
pub use rpc::{
    resolve_ext_host_entry, resolve_node_binary, NodeExtHostConfig, NodeExtHostProcess,
    RpcBridge, RpcError, RpcErrorPayload, RpcMessage, RpcRequestHandler, RpcWireFormat,
};
pub use runtime_health::{
    inspect_node_runtime, parse_node_version, ExtHostSupervisor, ExtHostWatchdog,
    ManagedNodeStatus, NodeVersion, WatchdogHealth, WatchdogRecoveryOutcome,
    DEFAULT_HEARTBEAT_INTERVAL, DEFAULT_INITIAL_RESTART_BACKOFF, DEFAULT_MAX_AUTO_RESTARTS,
    DEFAULT_MAX_RESTART_BACKOFF, DEFAULT_UNRESPONSIVE_THRESHOLD, MINIMUM_NODE_MAJOR,
};
pub use scm::{
    git_status_badge, parse_git_status_kind, ExtHostScmManager, ExtScmEvent, ExtScmInputBoxState,
    ExtScmResourceGroupState, ExtScmResourceState, ExtSourceControlState, ScmEventListener,
};
pub use secrets::{ExtHostSecretManager, SecretChangeEvent, SecretChangeListener};
pub use storage::{
    path_to_file_uri, sanitize_extension_storage_id, workspace_storage_hash,
    ExtHostStorageManager, ExtStoragePaths, ExtStorageRoots, JsonFileStorageBackend,
};
pub use tasks::{
    BackgroundMatcher, BackgroundPatternSpec, ExtHostTaskManager, ExtTaskEvent,
    ExtTaskExecutionState, ExtTaskProviderInfo, ProblemMatcherContribution, ProblemMatcherRegistry,
    ProblemPattern, ProblemPatternSpec, TaskEventListener,
};
pub use terminal::{
    ExtHostTerminalManager, ExtTerminalEvent, ExtTerminalPtyEvent,
    ExtTerminalShellExecutionRecord, ExtTerminalShellIntegrationInfo, ExtTerminalState,
    TerminalEventListener, TerminalPtyEventListener,
};
pub use testing::{
    ExtHostTestManager, ExtTestControllerState, ExtTestCoverageCount, ExtTestEvent,
    ExtTestFileCoverage, ExtTestItemState, ExtTestResultRecord, ExtTestRunProfileInfo,
    ExtTestRunState, TestEventListener,
};
pub use vfs::{
    extract_uri_scheme, ExtHostVfsManager, RegisteredFileSystemProvider, VfsEvent,
    VfsEventListener, VfsFileChange,
};
pub use watcher::{
    ExtFileWatcherEntry, ExtFileWatcherEvent, ExtHostFileWatcherManager, FileWatcherEventListener,
};
pub use webview::{
    CustomEditorEvent, CustomEditorEventListener, CustomEditorProviderInfo,
    CustomEditorSessionState, ExtHostCustomEditorManager, ExtHostWebviewManager,
    ExtHostWebviewViewManager, WebviewEvent, WebviewEventListener, WebviewMessageListener,
    WebviewOptions, WebviewPanelState, WebviewViewEvent, WebviewViewEventListener,
    WebviewViewProviderInfo, WebviewViewState,
};
pub use window::{
    DialogResponder, ExtColorTheme, ExtDecorationTypeState, ExtDialogKind, ExtDialogRequest,
    ExtEditorDecorationEntry, ExtHostWindowManager, ExtNotificationState, ExtProgressState,
    ExtPromptKind, ExtPromptState, ExtQuickInputState, ExtSelection, ExtTabGroupState,
    ExtTabState, ExtTextEditorState, ExtWindowEvent, ExtWindowFocusState, NotificationActionItem,
    NotificationResponder, NotificationSeverity, PromptResponder, ShowTextDocumentRequest,
    WindowEventListener,
};
