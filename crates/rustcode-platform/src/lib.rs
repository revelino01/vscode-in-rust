//! `rustcode-platform` — Layer 1: Platform Services.
//!
//! Provides configuration management (`ConfigurationService`),
//! keybinding resolution (`KeybindingService`), command registration (`CommandRegistry`),
//! and theme styling (`ThemeService`).

pub mod accessibility;
pub mod backups;
pub mod commands;
pub mod configuration;
pub mod fs;
pub mod i18n;
pub mod keybindings;
pub mod os_ux;
pub mod profiles;
pub mod render;
pub mod startup_trace;
pub mod storage;
pub mod theme;
pub mod trust;
pub mod workspace_fs;

pub use accessibility::{
    map_role_to_accesskit, AccessKitBridge, AccessibilityAction, AccessibilitySupport,
    AccessibilityTree, AccessibleLive, AccessibleNode, AccessibleRole, AccessibleState,
    AccessibleTextSelection, NodeIdRegistry,
};
pub use backups::{workspace_backup_hash, BackupEntry, BackupService, HotExitMode};
pub use commands::{CommandCallback, CommandRegistry};
pub use configuration::{
    ConfigurationChangeEvent, ConfigurationInspection, ConfigurationService, ConfigurationTarget,
};
pub use fs::{
    file_uri_to_path, hash_content, is_file_uri, path_starts_with, path_strip_prefix,
    path_to_file_uri, paths_equivalent, strip_windows_verbatim_prefix, FileChangeEvent,
    FileChangeType, FileConflict, FileMetadata, FileSystemError, FileSystemService,
    FileSystemWatcher,
};

pub use i18n::{
    format_nls_message, locale_fallback_chain, normalize_locale_tag, parse_nls_bundle_json,
    read_argv_locale, resolve_locale, resolve_locale_with_sources, write_argv_locale, Localizer,
    RegisteredLanguagePack,
};
pub use keybindings::{KeyChord, KeyCombo, KeybindingService, Modifiers, ResolvedKeybinding};
#[cfg(feature = "desktop")]
pub use os_ux::RfdFileDialogBackend;
pub use os_ux::{
    AppPaths, ArboardClipboardBackend, ClipboardBackend, FileDialogBackend, FileDialogCallback,
    FileDialogOptions, FileDialogRequestKind, InMemoryClipboardBackend,
    InMemorySecretStorageBackend, MockFileDialogBackend, OsKeyringSecretStorageBackend,
    RecordedDialogRequest, SecretStorageBackend, WorkspacePaths,
};
pub use profiles::{
    ProfileExtensionEntry, ProfileManager, ProfileSnapshot, UserProfile, DEFAULT_PROFILE_ID,
    DEFAULT_PROFILE_NAME,
};
pub use render::geometry::MAX_RECT_COORD;
pub use render::{
    ime_text_display_width, measure_label_width, push_label_glyph_runs, render_ime_preedit,
    truncate_label_to_width, Corners, CursorShape, Edges, EventResult, FontLigatures, FontMetrics,
    GlyphRun, GpuiElement, Hsla, ImeComposition, InputEvent, KeyCode, KeyEvent, MockRenderSurface,
    MouseButton, MouseEvent, MouseMoveEvent, Point, Quad, Rect, RenderSurface, Rgba, Scene,
    SceneNode, ScrollEvent, Shadow, SharedTextMeasurer, Size, TextMeasureSpec, TextMeasurer, View,
    ViewContext, WorkbenchThemeStyles, CODICON_FONT_BYTES, CODICON_FONT_FAMILY, SETI_FONT_BYTES,
    SETI_FONT_FAMILY,
};
#[cfg(feature = "desktop")]
pub use render::{desktop_text_measurer, CosmicTextMeasurer};
#[cfg(feature = "desktop")]
pub use storage::SqliteStorageService;
pub use storage::{
    is_rect_on_any_monitor, load_window_state, sanitize_window_state, save_window_state,
    InMemoryStorageBackend, MementoScope, PersistedTabState, PersistedWindowState,
    PersistedWorkspaceState, StorageBackend, StorageError, WindowRestoreMode,
    DEFAULT_MAX_RECENT_WORKSPACES, MIN_RESTORED_WINDOW_HEIGHT, MIN_RESTORED_WINDOW_WIDTH,
};
pub use theme::{
    detect_os_high_contrast, ColorTheme, IconDefinition, IconTheme, ProductIconDefinition,
    ProductIconTheme, ThemeKind, ThemeService, TokenColorRule,
};
pub use trust::{
    normalize_trust_folder_identifier, StartupPromptMode, TrustChangeEvent, TrustSettings,
    TrustUriKind, TrustedFolderEntry, UntrustedFilesMode, WorkspaceTrustBannerMode,
    WorkspaceTrustService, BANNER_RESTRICTED_MODE_DISMISSED_KEY,
};

#[doc(hidden)]
pub mod bench_support;
