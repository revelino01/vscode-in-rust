//! `rustcode-workbench` — Layer 3: Workbench UI Shell & GPUI Presentation Layer.
//!
//! Provides the core shell state and GPUI component views mirroring VS Code's workbench:
//! - Layout regions (`WorkbenchLayout`, `WorkbenchView`, `WorkbenchRegions`)
//! - Activity bar (`ActivityBar`, `ActivityBarView`, `ActivityBarItem`, `ActivityBarAction`)
//! - File explorer model & view (`FileExplorer`, `FileExplorerView`, `FileTreeNode`, `ExplorerRow`, `ExplorerAction`)
//! - Editor tab, group & area view (`EditorArea`, `EditorAreaView`, `EditorGroup`, `EditorTab`, `EditorAreaAction`)
//! - Command palette with fuzzy search (`CommandPalette`, `CommandPaletteView`, `PaletteItem`, `PaletteAction`)
//! - Status bar management (`StatusBar`, `StatusBarView`, `StatusBarItem`, `StatusBarAlignment`, `StatusBarAction`)

pub mod activitybar;
pub mod breadcrumbs;
pub(crate) mod checkbox;
pub mod context_menu;
pub mod debug;
pub mod editor_area;
pub mod explorer;
pub mod extensions_view;
pub mod hierarchy;
pub mod hover;
pub mod image_preview;
pub mod keybindings_ui;
pub mod layout;
pub mod markdown_preview;
pub mod merge_editor;
pub mod notebook;
pub mod notifications;
pub mod output_panel;
pub mod problems;
pub mod quickinput;
pub mod refactor_preview;
pub mod remote;
pub mod scm;
pub mod section;
pub mod search;
pub mod navigation;
pub mod settings_ui;
pub mod statusbar;
pub mod terminal_panel;
pub mod tasks;
pub mod testing;
pub mod text_input;
pub mod titlebar;
pub mod trust_ui;
pub mod webview;
pub mod welcome;
pub mod window;
pub mod workbench_view;
pub mod workspace;

pub use activitybar::{
    ActivityBar, ActivityBarAction, ActivityBarItem, ActivityBarMenuAction, ActivityBarPopupKind,
    ActivityBarView,
};
pub use breadcrumbs::{BreadcrumbItem, BreadcrumbKind, BreadcrumbsAction, BreadcrumbsBar};
pub use debug::views::{DebugHoverModel, DisassemblyView, MemoryHexView};
pub use debug::{
    DapBridgeEvent, DebugConsoleView, DebugExtendedAction, DebugOutputEntry, DebugSessionState,
    DebugSidebarView, DebugToolbarAction, DebugToolbarView, DebugViewAction,
};
pub use editor_area::{
    EditorArea, EditorAreaAction, EditorAreaView, EditorGridNode, EditorGroup, EditorSash,
    EditorTab, SplitDirection,
};
pub use explorer::{ExplorerAction, ExplorerRow, FileExplorer, FileExplorerView, FileTreeNode};
pub use extensions_view::{
    curated_marketplace_extensions, parse_extension_detail_message, render_extension_detail_html,
    ExtensionDetailAction, ExtensionDetailContext, ExtensionDetailMessage, ExtensionDetailTab,
    ExtensionDetailView, ExtensionsClickTarget, ExtensionsSidebarLayout, ExtensionsSidebarView,
    ExtensionsViewAction, InstalledExtensionItem, MarketplaceExtensionItem, ParsedExtensionQuery,
    SearchTextInput, TextInputOutcome,
};
pub use hierarchy::{
    FlatHierarchyRow, HierarchyAction, HierarchyItemNode, HierarchyMode, HierarchyView,
    PeekHierarchyAction, PeekHierarchyWidget,
};
pub use layout::{
    ActivityBarLocation, AuxiliaryWindowBounds, AuxiliaryWindowEvent, AuxiliaryWindowId,
    AuxiliaryWindowManager, CenteredLayoutConfig, PanelDockPosition, SideBarLocation,
    ViewLocation, ViewPlacementRegistry, WorkbenchLayout, ZenModeConfig,
};
pub use markdown_preview::{
    is_markdown_preview_uri, MarkdownPreviewAction, MarkdownPreviewView, MARKDOWN_PREVIEW_SCHEME,
    RELEASE_NOTES_URI,
};
pub use merge_editor::{
    resolve_all_conflicts_in_text, resolve_conflict_in_text, synthesize_conflict_markers,
    ConflictResolution, MergeEditorAction, MergeEditorModel, MergeEditorView, MergeError,
};
pub use notebook::{
    CellKind, CellOutput, ExternalKernel, KernelValue, NotebookAction, NotebookCell,
    NotebookClickTarget, NotebookDocument, NotebookEditorView, NotebookKernel, NotebookRequest,
};
pub use refactor_preview::{
    FileEditPreview, FileUndoSnapshot, RefactorPreviewAction, RefactorPreviewOverlay,
    WorkspaceEditUndoEntry, WorkspaceEditUndoStack,
};
pub use notifications::{
    ActivePromptKind, ActivePromptUi, NotificationUiAction, NotificationsOverlay, PromptOverlay,
    PromptUiAction,
};
pub use output_panel::{
    OutputAction, OutputChannelData, OutputClickTarget, OutputPanelView, DEFAULT_MAX_SCROLLBACK,
};
pub use problems::{ProblemEntry, ProblemsAction, ProblemsPanel};
pub use quickinput::{CommandPalette, CommandPaletteView, PaletteAction, PaletteItem};
pub use scm::gutter_peek::{GutterDiffPeekAction, GutterDiffPeekView};
pub use scm::{ScmAction, ScmExtendedAction, ScmRepoState, ScmView};
pub use search::{
    SearchAction, SearchEditorAction, SearchEditorDocument, SearchEditorView, SearchQuery,
    SearchResults, SearchView,
};
pub use settings_ui::{
    SettingsCategory, SettingsFocus, SettingsHitTarget, SettingsItem, SettingsUiAction,
    SettingsUiState, SettingsUiView, SettingsValueType,
};
pub use statusbar::{
    StatusBar, StatusBarAction, StatusBarAlignment, StatusBarItem, StatusBarPickerResult,
    StatusBarView,
};
pub use tasks::{
    default_tasks_json_template, expand_task_variables, load_tasks_json, parse_tasks_json,
    resolve_dependency_order, DependsOnSpec, DependsOrder, ProblemMatcherEntry,
    ProblemMatcherField, ShellOptions, TaskArg, TaskArgQuoting, TaskDefinition, TaskError,
    TaskExecutionSnapshot, TaskGroupKind, TaskGroupSpec, TaskOptions, TaskOsOverride,
    TaskOutputEvent, TaskPanelKind, TaskPresentation, TaskQuotedArg, TaskRevealKind,
    TaskRunOptions, TaskRunStatus, TaskRunner, TaskType, TaskVariableContext, TasksConfigFile,
};
pub use terminal_panel::{
    EditorTerminalTabDescriptor, TerminalAction, TerminalClickTarget, TerminalPanelEvent,
    TerminalPanelView, TerminalSettingsSnapshot, TerminalTabsHideCondition,
};
pub use testing::{
    decode_test_uri_to_path, EditorGutterCoverageMarker, LineCoverageStatus, TestingAction,
    TestingExtendedAction, TestingSidebarView, TestingTreeRow,
};
pub use text_input::{TextInput, TextInputKeyOutcome, TextInputRenderStyle, TextInputState};
pub use trust_ui::{TrustHitTarget, TrustManagerAction, TrustManagerView};
pub use webview::{
    is_pdf_path, is_simple_browser_uri, OcclusionDecision, OcclusionStrategy, OverlayKind,
    OverlayOcclusionCoordinator, ParsedWebviewNode, PdfPreviewAction, PdfPreviewView,
    SimpleBrowserAction, SimpleBrowserView, WebviewEditorView, WebviewElementKind,
    SIMPLE_BROWSER_URI_PREFIX,
};
pub use welcome::{Walkthrough, WalkthroughStep, WelcomeAction, WelcomeView, WELCOME_URI};
pub use window::WorkbenchWindow;
pub use workbench_view::{FocusedRegion, WorkbenchAction, WorkbenchRegions, WorkbenchView};
pub use workspace::{Workspace, WorkspaceFolder};

/// Case-insensitive subsequence fuzzy matcher shared across workbench search and quick input.
#[cfg(test)]
pub(crate) fn fuzzy_match(target: &str, pattern: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    let target_lower = target.to_lowercase();
    let pattern_lower = pattern.to_lowercase();
    let mut pattern_chars = pattern_lower.chars().peekable();
    for c in target_lower.chars() {
        if let Some(&pc) = pattern_chars.peek() {
            if c == pc {
                pattern_chars.next();
            }
        } else {
            return true;
        }
    }
    pattern_chars.peek().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_shared_fuzzy_match_case_insensitive_subsequence() {
        assert!(fuzzy_match("src/main.rs", ""));
        assert!(fuzzy_match("CommandPaletteView", "cpv"));
        assert!(fuzzy_match("src/search/symbols.rs", "sss"));
        assert!(!fuzzy_match("src/main.rs", "xyz"));
        assert!(!fuzzy_match("ab", "abc"));
    }
}
