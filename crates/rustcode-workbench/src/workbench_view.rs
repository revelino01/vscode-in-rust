//! GPUI WorkbenchView coordinator composing all UI shell regions into a cohesive presentation tree.

use crate::activitybar::{ActivityBarAction, ActivityBarMenuAction, ActivityBarView};
use crate::context_menu::{
    ContextMenuRegistry, MenuDisplayEntry, MenuLocation, TabContextTarget, WorkbenchContextMenu,
};
use crate::debug::views::{DebugHoverModel, DisassemblyView, MemoryHexView};
use crate::debug::{
    DebugConsoleView, DebugSidebarView, DebugToolbarAction, DebugToolbarView, DebugViewAction,
};
use crate::editor_area::{EditorAreaAction, EditorAreaView, EditorTab};
use crate::explorer::{ExplorerAction, FileExplorerView};
use crate::extensions_view::{ExtensionDetailAction, ExtensionsSidebarView, ExtensionsViewAction};
use crate::hierarchy::{HierarchyAction, HierarchyView, PeekHierarchyWidget};
use crate::layout::{
    LayoutSashKind, SharedWorkbenchLayout, ViewLocation,
    ViewPlacementRegistry,
};
use crate::merge_editor::MergeEditorAction;
use crate::notifications::{
    NotificationUiAction, NotificationsOverlay, PromptOverlay, PromptUiAction,
};
use crate::output_panel::{OutputAction, OutputPanelView};
use crate::problems::{ProblemsAction, ProblemsPanel};
use crate::quickinput::{CommandPaletteView, PaletteAction, QuickInputMode};
use crate::refactor_preview::{RefactorPreviewAction, RefactorPreviewOverlay};
use crate::scm::gutter_peek::GutterDiffPeekView;
use crate::scm::{ScmAction, ScmContextHit, ScmRepoState, ScmView};
use crate::search::symbols::search_document_symbols;
use crate::search::{
    SearchAction, SearchEditorFocus, SearchEditorView, SearchInputFocus, SearchView,
};
use crate::settings_ui::{SettingsFocus, SettingsUiView};
use crate::statusbar::{StatusBar, StatusBarAction, StatusBarAlignment, StatusBarItem, StatusBarView};
use crate::terminal_panel::{TerminalAction, TerminalPanelView};
use crate::testing::{
    decode_test_uri_to_path, LineCoverageStatus, TestingAction, TestingSidebarView,
};
use crate::titlebar::{TitleBarAction, TitleBarView};
use crate::trust_ui::TrustManagerAction;
use crate::webview::{
    PdfPreviewView, SimpleBrowserView, WebviewEditorView, WebviewElementKind,
};
use crate::window::terminal_wiring::terminal_id_from_editor_uri;
use crate::workspace::Workspace;
use parking_lot::RwLock;
use rustcode_base::context_key::ContextKeyService;
use rustcode_ext_host::manifest::ViewContainerContribution;
use rustcode_ext_host::webview::{WebviewOptions, WebviewViewState};
use rustcode_platform::accessibility::{
    AccessibilityTree, AccessibleLive, AccessibleNode, AccessibleRole,
};
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, CursorShape, Edges, EventResult, FontMetrics,
    GlyphRun, InputEvent, KeyCode, MouseButton, MouseMoveEvent, Point, Quad, Rect, Rgba, Scene,
    View, WorkbenchThemeStyles,
};
use rustcode_platform::trust::WorkspaceTrustBannerMode;
use rustcode_platform::Localizer;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedRegion {
    Editor,
    Sidebar,
    Panel,
    StatusBar,
    ActivityBar,
    CommandPalette,
}

/// The view Go to Line returns to when it is cancelled.
#[derive(Debug, Clone, PartialEq)]
pub struct GotoLinePreview {
    pub uri: String,
    pub scroll_top: f32,
    pub scroll_left: f32,
    /// The line currently previewed (0-based).
    pub line: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchSash {
    Sidebar,
    SecondarySidebar,
    Panel,
}

/// Hit-test rectangles for the full-width Restricted Mode banner beneath the title bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrustBannerRects {
    pub banner: Rect,
    pub manage: Rect,
    pub learn_more: Rect,
    pub close: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WorkbenchAction {
    ExecuteCommand(String),
    ContextMenuCommand {
        command: String,
        context_path: Option<PathBuf>,
    },
    TitleBarAction(TitleBarAction),
    OpenFile(PathBuf),
    OpenRecentFolder(PathBuf),
    RemoteViewAction(crate::remote::RemoteViewAction),
    KeybindingsAction(crate::keybindings_ui::KeybindingsUiAction),
    OpenDiff {
        path: PathBuf,
        title: String,
        original: String,
        modified: String,
    },
    JumpToDiagnostic {
        uri: String,
        line: usize,
        column: usize,
    },
    DebugToolbar(DebugToolbarAction),
    DebugAction(DebugViewAction),
    ScmAction(ScmAction),
    SearchAction(SearchAction),
    ExtensionsAction(ExtensionsViewAction),
    ExtensionDetailAction(ExtensionDetailAction),
    OutputAction(OutputAction),
    TerminalAction(TerminalAction),
    NotificationAction(NotificationUiAction),
    PromptAction(PromptUiAction),
    TestingAction(TestingAction),
    ExplorerAction(ExplorerAction),
    HierarchyAction(HierarchyAction),
    RefactorPreviewAction(RefactorPreviewAction),
    MergeEditor(MergeEditorAction),
    TrustAction(TrustManagerAction),
    DismissTrustBanner,
    SidebarToggled(bool),
    SecondarySidebarToggled(bool),
    PanelToggled(bool),
}

pub struct WorkbenchView {
    pub layout: SharedWorkbenchLayout,
    pub title_bar: TitleBarView,
    pub activity_bar: ActivityBarView,
    pub explorer: FileExplorerView,
    pub scm_view: ScmView,
    pub search_view: SearchView,
    pub extensions_view: ExtensionsSidebarView,
    pub testing_view: TestingSidebarView,
    pub hierarchy_view: HierarchyView,
    pub workspace: Workspace,
    pub debug_sidebar: DebugSidebarView,
    pub debug_toolbar: DebugToolbarView,
    pub debug_console: DebugConsoleView,
    pub editor_area: EditorAreaView,
    pub status_bar: StatusBarView,
    pub problems_panel: ProblemsPanel,
    pub terminal_panel: TerminalPanelView,
    pub output_panel: OutputPanelView,
    pub ports_view: crate::remote::PortsView,
    pub remote_explorer: crate::remote::RemoteExplorerView,
    pub panel_tab_bounds: RwLock<Vec<(String, Rect)>>,
    pub secondary_tab_bounds: RwLock<Vec<(String, Rect)>>,
    pub secondary_sidebar_focused: bool,
    /// Open `.code-search` Search Editor tab views keyed by tab URI.
    pub search_editors: HashMap<String, SearchEditorView>,
    /// Open Debug Disassembly tab views keyed by tab URI.
    pub disassembly_views: HashMap<String, DisassemblyView>,
    /// Open Debug Binary Memory Hex tab views keyed by tab URI.
    pub memory_views: HashMap<String, MemoryHexView>,
    /// Open built-in Simple Browser tab views keyed by `simple-browser://` tab URI.
    pub simple_browsers: HashMap<String, SimpleBrowserView>,
    /// Open built-in read-only PDF Preview tab views keyed by `file://*.pdf` tab URI.
    pub pdf_previews: HashMap<String, PdfPreviewView>,
    /// Inline Peek Call/Type Hierarchy widget rendered over the active editor.
    pub peek_hierarchy: PeekHierarchyWidget,
    /// Inline Git Gutter Diff Peek widget rendered over the active editor.
    pub gutter_diff_peek: GutterDiffPeekView,
    /// Debug hover expression evaluation tooltip model.
    pub debug_hover: DebugHoverModel,
    /// 1-based line clicked on a Git gutter diff indicator (consumed by `WorkbenchWindow`).
    pub pending_git_gutter_peek_line: Option<usize>,
    pub command_palette: Option<CommandPaletteView>,
    /// Commands run from the Command Palette, most recent first ("recently used").
    pub command_palette_history: Vec<String>,
    pub is_command_palette_open: bool,
    /// Where the active editor was scrolled before Go to Line started previewing, so
    /// cancelling the picker puts the view back.
    pub goto_line_preview: Option<GotoLinePreview>,
    pub notifications: NotificationsOverlay,
    pub prompt_overlay: PromptOverlay,
    pub refactor_preview: RefactorPreviewOverlay,
    pub context_menu_registry: ContextMenuRegistry,
    pub context_menu: WorkbenchContextMenu,
    pub active_sash: Option<WorkbenchSash>,
    pub cached_context_keys: Option<ContextKeyService>,
    pub view_containers: Vec<ViewContainerContribution>,
    pub webview_views: HashMap<String, WebviewViewState>,
    pub sidebar_webview_editors: HashMap<String, WebviewEditorView>,
    pub focused_region: FocusedRegion,
    pub last_action: Option<WorkbenchAction>,
    pub pending_settings_open: Arc<AtomicBool>,
    pub localizer: Localizer,
    pub live_announcement: Option<String>,
    pub(crate) cached_config: Option<ConfigurationService>,
    pub(crate) pending_ext_status_bar: RwLock<Option<Vec<StatusBarItem>>>,
    pub is_restricted_mode: bool,
    pub trust_banner_mode: WorkspaceTrustBannerMode,
    pub trust_banner_dismissed: bool,
    pub trust_banner_rects: RwLock<Option<TrustBannerRects>>,
    pub ui_font_metrics: Option<FontMetrics>,
    pub terminal_font_metrics: Option<FontMetrics>,
    last_editor_font: RwLock<FontMetrics>,
    /// Number of OS files currently hovered over the window (for drag-and-drop highlight).
    pub os_drop_overlay: Option<usize>,
    /// Pointer hover over the chrome (lit item and its delayed tooltip).
    pub pointer_hover: crate::hover::PointerHover,
    /// When `true`, `WorkbenchWindow` handles search execution asynchronously instead of
    /// `WorkbenchView` running synchronous searches directly inside `handle_event`.
    pub defer_search_execution: bool,
}

impl Default for WorkbenchView {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkbenchView {
    /// Open `path` in the editor area through the encoding-aware loader, so a non-UTF-8 or
    /// binary file never opens as an empty buffer that a save would write over the file.
    pub(crate) fn open_path_in_editor(
        &mut self,
        uri: &str,
        title: &str,
        path: &std::path::Path,
        is_preview: bool,
    ) -> bool {
        let auto_guess = self
            .cached_config
            .as_ref()
            .and_then(|c| c.get_for_resource::<bool>("files.autoGuessEncoding", Some(path)))
            .unwrap_or(false);
        match self
            .editor_area
            .open_file_from_disk(uri, title, path, is_preview, auto_guess)
        {
            Ok(()) => true,
            Err(e) => {
                self.notifications.push_builtin_toast(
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

    pub fn new() -> Self {
        let mut status_bar = StatusBarView::default();
        status_bar.model.set_item(StatusBarItem {
            id: "workbench.status.problems".to_string(),
            text: "$(error) 0  $(warning) 0".to_string(),
            tooltip: Some("No problems".to_string()),
            command: Some("workbench.action.problems.focus".to_string()),
            alignment: StatusBarAlignment::Left,
            priority: 100,
        });

        Self {
            layout: SharedWorkbenchLayout::new(),
            title_bar: TitleBarView::new(),
            activity_bar: ActivityBarView::default(),
            explorer: FileExplorerView::default(),
            scm_view: ScmView::default(),
            search_view: SearchView::default(),
            extensions_view: ExtensionsSidebarView::default(),
            testing_view: TestingSidebarView::default(),
            hierarchy_view: HierarchyView::new(),
            workspace: Workspace::default(),
            debug_sidebar: DebugSidebarView::default(),
            debug_toolbar: DebugToolbarView::default(),
            debug_console: DebugConsoleView::default(),
            editor_area: EditorAreaView::default(),
            status_bar,
            problems_panel: ProblemsPanel::new(),
            terminal_panel: {
                // The panel hosts the terminal toolbar in its title bar from the start, so the
                // terminal's grid is sized for its full height even before the first draw.
                let terminal = TerminalPanelView::new();
                terminal.set_title_bar_slot(Some(Self::panel_terminal_title_slot(
                    26.0,
                    f32::NEG_INFINITY,
                    f32::INFINITY,
                    None,
                )));
                terminal
            },
            output_panel: OutputPanelView::new(),
            ports_view: Default::default(),
            remote_explorer: Default::default(),
            panel_tab_bounds: RwLock::new(Vec::new()),
            secondary_tab_bounds: RwLock::new(Vec::new()),
            secondary_sidebar_focused: false,
            search_editors: HashMap::new(),
            disassembly_views: HashMap::new(),
            memory_views: HashMap::new(),
            simple_browsers: HashMap::new(),
            pdf_previews: HashMap::new(),
            peek_hierarchy: PeekHierarchyWidget::new(),
            gutter_diff_peek: GutterDiffPeekView::new(),
            debug_hover: DebugHoverModel::new(),
            pending_git_gutter_peek_line: None,
            command_palette: None,
            command_palette_history: Vec::new(),
            is_command_palette_open: false,
            goto_line_preview: None,
            notifications: NotificationsOverlay::new(),
            prompt_overlay: PromptOverlay::new(),
            refactor_preview: RefactorPreviewOverlay::new(),
            context_menu_registry: ContextMenuRegistry::new(),
            context_menu: WorkbenchContextMenu::new(),
            active_sash: None,
            cached_context_keys: None,
            view_containers: Vec::new(),
            webview_views: HashMap::new(),
            sidebar_webview_editors: HashMap::new(),
            focused_region: FocusedRegion::Editor,
            last_action: None,
            pending_settings_open: Arc::new(AtomicBool::new(false)),
            localizer: Localizer::default(),
            live_announcement: None,
            cached_config: None,
            pending_ext_status_bar: RwLock::new(None),
            is_restricted_mode: false,
            trust_banner_mode: WorkspaceTrustBannerMode::UntilDismissed,
            trust_banner_dismissed: false,
            trust_banner_rects: RwLock::new(None),
            ui_font_metrics: None,
            terminal_font_metrics: None,
            last_editor_font: RwLock::new(FontMetrics::default_monospace()),
            os_drop_overlay: None,
            pointer_hover: crate::hover::PointerHover::default(),
            defer_search_execution: false,
        }
    }

    /// Update the active `Localizer` across the workbench shell and child views.
    pub fn set_localizer(&mut self, localizer: Localizer) {
        self.localizer = localizer.clone();
        self.title_bar.localizer = localizer.clone();
        self.activity_bar.localizer = localizer.clone();
        self.explorer.localizer = localizer.clone();
        self.scm_view.localizer = localizer.clone();
        self.search_view.localizer = localizer.clone();
        self.extensions_view.localizer = localizer.clone();
        self.testing_view.localizer = localizer.clone();
        self.status_bar.localizer = localizer.clone();
        if let Some(palette) = &mut self.command_palette {
            palette.localizer = localizer;
        }
    }

    /// Update the polite live-region announcement text exposed to screen readers.
    pub fn announce_live(&mut self, message: impl Into<String>) {
        self.live_announcement = Some(message.into());
    }

    pub fn sync_chrome_focus(&mut self) {
        self.status_bar
            .set_focused(self.focused_region == FocusedRegion::StatusBar);
        self.activity_bar
            .set_focused(self.focused_region == FocusedRegion::ActivityBar);
    }

    fn process_activity_bar_actions(&mut self) {
        if let Some(ActivityBarMenuAction::ExecuteCommand(cmd)) =
            self.activity_bar.take_menu_action()
        {
            self.last_action = Some(WorkbenchAction::ExecuteCommand(cmd));
        } else if let Some(action) = self.activity_bar.last_action.take() {
            match action {
                ActivityBarAction::ToggleSidebar => self.toggle_sidebar(),
                ActivityBarAction::SelectView(v) => {
                    self.layout.set_sidebar_view(&v);
                    self.secondary_sidebar_focused = false;
                    if v == "search" || v == "workbench.view.search" {
                        self.focused_region = FocusedRegion::Sidebar;
                        self.sync_chrome_focus();
                        self.search_view.focused_input = SearchInputFocus::Query;
                        self.search_view.select_all_in_focused_input();
                    } else if v == "extensions" || v == "workbench.view.extensions" {
                        self.focused_region = FocusedRegion::Sidebar;
                        self.sync_chrome_focus();
                        self.extensions_view.focus_search(true);
                    }
                }
                // Manage & Accounts popups are toggled directly by `ActivityBarView::handle_event`.
                ActivityBarAction::Manage | ActivityBarAction::Accounts => {}
            }
        }
    }

    fn process_status_bar_actions(&mut self) {
        if let Some(action) = self.status_bar.last_action.take() {
            match action {
                StatusBarAction::ExecuteCommand(cmd) => {
                    if cmd == "workbench.action.problems.focus" {
                        self.layout.mutate(|l| {
                            l.panel_visible = true;
                            l.set_panel_tab("problems");
                        });
                        self.focused_region = FocusedRegion::Panel;
                        self.secondary_sidebar_focused = false;
                        self.sync_chrome_focus();
                    } else if cmd == "workbench.view.scm" {
                        self.layout.mutate(|l| {
                            l.sidebar_visible = true;
                            l.set_sidebar_view("scm");
                        });
                        self.focused_region = FocusedRegion::Sidebar;
                        self.secondary_sidebar_focused = false;
                        self.sync_chrome_focus();
                    }
                    self.last_action = Some(WorkbenchAction::ExecuteCommand(cmd));
                }
            }
        }
    }

    /// Whether an editable text widget currently holds focus so OS IME should be allowed.
    pub fn is_editable_focused(&self) -> bool {
        if self.prompt_overlay.is_open() || self.is_command_palette_open {
            return true;
        }
        match self.focused_region {
            FocusedRegion::Editor => {
                self.editor_area.active_editor().is_some()
                    || self
                        .editor_area
                        .model
                        .current_group_ref()
                        .active_tab()
                        .is_some_and(|t| {
                            self.search_editors.contains_key(&t.uri)
                                || self.editor_area.diff_editors.contains_key(&t.uri)
                                || self.editor_area.merge_editors.contains_key(&t.uri)
                                || self.editor_area.notebooks.contains_key(&t.uri)
                                || self.simple_browsers.contains_key(&t.uri)
                                || self.pdf_previews.contains_key(&t.uri)
                                || terminal_id_from_editor_uri(&t.uri).is_some()
                        })
            }
            FocusedRegion::Panel => {
                self.layout.panel_visible
                    && ((self.layout.active_panel_tab == "terminal"
                        && self.terminal_panel.is_focused)
                        || (self.layout.active_panel_tab == "debug_console"
                            && self.debug_console.input_focused))
            }
            FocusedRegion::Sidebar => {
                let active_view = if self.secondary_sidebar_focused
                    && self.layout.secondary_sidebar_visible
                {
                    self.layout.active_secondary_sidebar_view.as_str()
                } else if self.layout.sidebar_visible {
                    self.layout.active_sidebar_view.as_str()
                } else {
                    return false;
                };
                match ViewPlacementRegistry::normalize_view_id(active_view) {
                    "explorer" => self.explorer.is_input_active(),
                    "scm" => self.scm_view.is_repo_active() && self.scm_view.commit_input_focused,
                    "extensions" => self.extensions_view.search_focused,
                    "search" => self.search_view.is_text_input_focused(),
                    "terminal" => self.terminal_panel.is_focused,
                    "debug_console" => self.debug_console.input_focused,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Compute the active IME caret rectangle in window pixel coordinates for OS candidate placement.
    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return None;
        }
        let eff_editor = self.effective_font_metrics(font);
        let eff_ui = self.effective_ui_font_metrics(font);
        let eff_terminal = self.effective_terminal_font_metrics(font);
        let regions = self.compute_regions(bounds);
        if self.prompt_overlay.is_open() {
            return self.prompt_overlay.ime_cursor_area(bounds, &eff_ui);
        }
        if self.is_command_palette_open {
            if let Some(palette) = &self.command_palette {
                return palette.ime_cursor_area(regions.command_palette, &eff_ui);
            }
        }
        match self.focused_region {
            FocusedRegion::Panel
                if self.layout.panel_visible && self.layout.active_panel_tab == "terminal" =>
            {
                let content_rect = self.panel_content_rect(regions.panel);
                self.terminal_panel
                    .ime_cursor_area(content_rect, &eff_terminal)
            }
            FocusedRegion::Editor => {
                let eff_editor_rect = regions.editor_area;
                if let Some(tab) = self.editor_area.model.current_group_ref().active_tab() {
                    if let Some(nb) = self.editor_area.notebooks.get(&tab.uri) {
                        if let Some(area) = nb.active_ime_cursor_area() {
                            return Some(area);
                        }
                    }
                    if terminal_id_from_editor_uri(&tab.uri).is_some() {
                        let gid = self.editor_area.model.active_group_id();
                        let group_rect = self
                            .editor_area
                            .model
                            .compute_group_rects(eff_editor_rect)
                            .into_iter()
                            .find(|(id, _)| *id == gid)
                            .map(|(_, r)| r)
                            .unwrap_or(eff_editor_rect);
                        let content_rect = self
                            .editor_area
                            .content_rect_for_group(gid, group_rect);
                        return self
                            .terminal_panel
                            .ime_cursor_area(content_rect, &eff_terminal);
                    }
                }
                self.editor_area
                    .ime_cursor_area(eff_editor_rect, &eff_editor)
            }
            FocusedRegion::Sidebar
                if self.layout.sidebar_visible
                    && matches!(
                        self.layout.active_sidebar_view.as_str(),
                        "search" | "workbench.view.search"
                    ) =>
            {
                self.search_view.ime_cursor_area(regions.sidebar, &eff_ui)
            }
            FocusedRegion::Sidebar
                if self.layout.sidebar_visible
                    && matches!(
                        self.layout.active_sidebar_view.as_str(),
                        "scm" | "workbench.view.scm"
                    ) =>
            {
                self.scm_view.ime_cursor_area(regions.sidebar, &eff_ui)
            }
            FocusedRegion::Sidebar
                if self.layout.sidebar_visible
                    && matches!(
                        self.layout.active_sidebar_view.as_str(),
                        "extensions" | "workbench.view.extensions"
                    ) =>
            {
                self.extensions_view
                    .ime_cursor_area(regions.sidebar, &eff_ui)
            }
            _ => None,
        }
    }

    pub fn register_view_container(&mut self, container: ViewContainerContribution) {
        self.view_containers.retain(|c| c.id != container.id);
        self.view_containers.push(container.clone());
        if !self
            .activity_bar
            .model
            .items
            .iter()
            .any(|i| i.view_container_id == container.id)
        {
            self.activity_bar.model.items.push(crate::activitybar::ActivityBarItem {
                id: format!("workbench.view.extension.{}", container.id),
                title: container.title.clone(),
                icon: container.icon.clone().unwrap_or_else(|| "extensions".to_string()),
                view_container_id: container.id,
                badge: None,
            });
        }
    }

    pub fn sync_webview_views(&mut self, views: Vec<WebviewViewState>) {
        for v in views {
            let vid = v.view_id.clone();
            let title = v.title.clone().unwrap_or_else(|| vid.clone());
            let html = v.html.clone();
            let ed = WebviewEditorView::new(
                &vid,
                &vid,
                &title,
                &html,
                WebviewOptions {
                    enable_scripts: v.options.enable_scripts,
                    local_resource_roots: v.options.local_resource_roots.clone(),
                },
                None,
            );
            self.webview_views.insert(vid.clone(), v);
            self.sidebar_webview_editors.insert(vid, ed);
        }
    }

    /// The UI font the chrome was last drawn with, for hit testing between frames.
    pub(crate) fn last_ui_font(&self) -> FontMetrics {
        self.effective_ui_font_metrics(&self.last_editor_font.read())
    }

    pub(crate) fn merged_status_bar(&self) -> Option<StatusBar> {
        let ext_guard = self.pending_ext_status_bar.read();
        let ext_items = ext_guard.as_ref()?;
        let mut bar = self.status_bar.model.clone();
        for item in ext_items {
            bar.set_item(item.clone());
        }
        Some(bar)
    }

    pub fn sync_scm_status_bar(&mut self) {
        if !self.scm_view.is_repo_active() {
            self.explorer.git_decorations.clear();
            self.status_bar.model.set_git_branch(None, false);
            self.activity_bar.set_badge("workbench.view.scm", None);
            return;
        }
        let repo = &self.scm_view.repo;
        self.explorer.git_decorations = repo
            .staged
            .iter()
            .chain(&repo.changes)
            .chain(&repo.untracked)
            .map(|entry| (repo.root.join(&entry.path), entry.status))
            .collect();
        let branch = self.scm_view.branch_name().map(str::to_string);
        let dirty = !self.scm_view.repo.staged.is_empty()
            || !self.scm_view.repo.changes.is_empty()
            || !self.scm_view.repo.untracked.is_empty();
        self.status_bar.model.set_git_branch(branch.as_deref(), dirty);
        let change_count = self.scm_view.change_count();
        let badge = (change_count > 0).then_some(change_count as u32);
        self.activity_bar.set_badge("workbench.view.scm", badge);
    }

    pub fn open_workspace_git(
        &mut self,
        workspace_root: &std::path::Path,
    ) -> Result<bool, rustcode_protocols::git::GitError> {
        let result = self.scm_view.open_workspace_git(workspace_root);
        self.sync_scm_status_bar();
        result
    }

    pub fn set_git_backend(&mut self, backend: Arc<dyn rustcode_protocols::git::GitBackend>) {
        self.scm_view.set_git_backend(backend);
        self.sync_scm_status_bar();
    }

    pub fn refresh_scm(&mut self) -> Result<(), rustcode_protocols::git::GitError> {
        self.scm_view.refresh_from_git()?;
        self.sync_scm_status_bar();
        Ok(())
    }

    pub fn update_problems(&mut self, uri: &str, diags: Vec<rustcode_editor::viewmodel::EditorDiagnostic>) {
        let file_errors = diags
            .iter()
            .filter(|d| d.severity == rustcode_editor::viewmodel::DiagnosticSeverity::Error)
            .count();
        let file_warnings = diags
            .iter()
            .filter(|d| d.severity == rustcode_editor::viewmodel::DiagnosticSeverity::Warning)
            .count();
        let file_path = rustcode_platform::file_uri_to_path(uri);
        self.explorer
            .set_file_diagnostics(file_path, file_errors, file_warnings);
        self.editor_area
            .for_each_editor_for_uri_mut(uri, |editor| editor.set_diagnostics(diags.clone()));
        self.problems_panel.set_file_diagnostics(uri, diags);
        let badge_text = self.problems_panel.status_badge_text();
        let err_count = self.problems_panel.total_errors();
        let warn_count = self.problems_panel.total_warnings();
        let tooltip = if err_count == 0 && warn_count == 0 {
            self.localizer.t("statusBar.noProblems", "0 errors, 0 warnings")
        } else {
            let e_str = err_count.to_string();
            let w_str = warn_count.to_string();
            self.localizer.localize(
                "statusBar.problemsSummary",
                "{0} errors, {1} warnings",
                &[&e_str, &w_str],
            )
        };
        self.status_bar.model.set_item(StatusBarItem {
            id: "workbench.status.problems".to_string(),
            text: badge_text,
            tooltip: Some(tooltip),
            command: Some("workbench.action.problems.focus".to_string()),
            alignment: StatusBarAlignment::Left,
            priority: 100,
        });
    }

    pub fn update_lsp_problems(&mut self, uri: &str, diags: &[rustcode_protocols::lsp::types::LspDiagnostic]) {
        let editor_diags: Vec<rustcode_editor::viewmodel::EditorDiagnostic> =
            diags.iter().map(crate::problems::lsp_diagnostic_to_editor).collect();
        self.update_problems(uri, editor_diags);
    }

    pub fn open_command_palette(&mut self, mut palette_view: CommandPaletteView) {
        self.clear_goto_line_highlight();
        self.goto_line_preview = None;
        self.editor_area.clear_all_drag_state();
        palette_view.localizer = self.localizer.clone();
        palette_view.file_icons = self.explorer.file_icons.clone();
        self.command_palette = Some(palette_view);
        self.is_command_palette_open = true;
        self.focused_region = FocusedRegion::CommandPalette;
    }

    /// Remember a command run from the palette, most recent first, like VS Code's
    /// `workbench.commandPalette.history` (50 entries).
    pub fn record_palette_command(&mut self, command_id: &str) {
        self.command_palette_history.retain(|id| id != command_id);
        self.command_palette_history.insert(0, command_id.to_string());
        self.command_palette_history.truncate(50);
    }

    pub fn close_command_palette(&mut self) {
        self.clear_goto_line_highlight();
        self.is_command_palette_open = false;
        self.focused_region = FocusedRegion::Editor;
    }

    /// While Go to Line is open, scroll the active editor so the typed line is in the
    /// middle of the view, as VS Code does before the line is picked.
    fn preview_goto_line(&mut self) {
        let Some(palette) = self.command_palette.as_ref() else {
            return;
        };
        if palette.model.mode != QuickInputMode::Line {
            return;
        }
        let crate::quickinput::GotoLineParseResult::Valid { line_1based, .. } =
            crate::quickinput::parse_goto_line_query(&palette.model.query)
        else {
            // Nothing (valid) typed: no line is previewed, as in VS Code.
            self.clear_goto_line_highlight();
            if let Some(p) = self.goto_line_preview.as_mut() {
                p.line = None;
            }
            return;
        };
        let Some(uri) = self
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
        else {
            return;
        };
        let Some(editor) = self.editor_area.active_editor_mut() else {
            return;
        };
        let line = line_1based.saturating_sub(1);
        match &self.goto_line_preview {
            Some(p) if p.uri == uri && p.line == Some(line) => return,
            Some(p) if p.uri == uri => {}
            _ => {
                self.goto_line_preview = Some(GotoLinePreview {
                    uri: uri.clone(),
                    scroll_top: editor.scroll_top,
                    scroll_left: editor.scroll_left,
                    line: None,
                });
            }
        }
        let line = line.min(editor.buffer.read().line_count().saturating_sub(1));
        let pos = rustcode_editor::Position::new(line, 0);
        editor.reveal_range(rustcode_editor::Range::new(pos, pos), 1);
        editor.range_highlight = Some((line, line));
        if let Some(p) = self.goto_line_preview.as_mut() {
            p.line = Some(line);
        }
    }

    /// Take away the line highlight Go to Line draws while it previews a line.
    fn clear_goto_line_highlight(&mut self) {
        let Some(uri) = self.goto_line_preview.as_ref().map(|p| p.uri.clone()) else {
            return;
        };
        let same_editor = self
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .is_some_and(|t| t.uri == uri);
        if same_editor {
            if let Some(editor) = self.editor_area.active_editor_mut() {
                editor.range_highlight = None;
            }
        }
    }

    /// Put the editor back where it was before Go to Line previewed a line.
    fn restore_goto_line_preview(&mut self) {
        self.clear_goto_line_highlight();
        let Some(preview) = self.goto_line_preview.take() else {
            return;
        };
        let same_editor = self
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .is_some_and(|t| t.uri == preview.uri);
        if !same_editor {
            return;
        }
        if let Some(editor) = self.editor_area.active_editor_mut() {
            editor.scroll_top = preview.scroll_top;
            editor.scroll_left = preview.scroll_left;
        }
    }

    /// Returns `true` when any modal popup, overlay dialog, context menu, or titlebar dropdown is open.
    pub fn has_modal_overlay(&self) -> bool {
        self.is_command_palette_open
            || self.prompt_overlay.is_open()
            || self.refactor_preview.is_visible
            || self.notifications.has_modal()
            || self.notifications.is_center_open()
            || self.context_menu.is_open
            || self.activity_bar.is_popup_open()
            || self.status_bar.has_overlay_open()
            || self.peek_hierarchy.is_open
            || self.gutter_diff_peek.is_open
            || self.testing_view.is_peek_open()
            || (self.layout.title_bar_visible && self.title_bar.is_dropdown_open())
    }

    /// Returns `true` when the currently focused view renders a blinking text caret.
    pub fn has_blinking_caret(&self) -> bool {
        if self.has_modal_overlay() {
            return false;
        }
        match self.focused_region {
            FocusedRegion::Editor => {
                let active_gid = self.editor_area.model.active_group_id();
                self.editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .and_then(|tab| self.editor_area.editor_for_group(active_gid, &tab.uri))
                    .is_some_and(|ed| ed.is_focused)
            }
            FocusedRegion::Panel
                if self.layout.panel_visible && self.layout.active_panel_tab == "terminal" =>
            {
                self.terminal_panel.is_focused
                    && self
                        .terminal_panel
                        .manager
                        .active_terminal()
                        .is_some_and(|t| !t.exited)
            }
            FocusedRegion::Sidebar
                if self.layout.sidebar_visible
                    && matches!(
                        self.layout.active_sidebar_view.as_str(),
                        "search" | "workbench.view.search"
                    ) =>
            {
                self.search_view.is_text_input_focused()
            }
            FocusedRegion::Sidebar
                if self.layout.sidebar_visible
                    && matches!(
                        self.layout.active_sidebar_view.as_str(),
                        "scm" | "workbench.view.scm"
                    ) =>
            {
                self.scm_view.is_repo_active() && self.scm_view.commit_input_focused
            }
            FocusedRegion::Sidebar
                if self.layout.sidebar_visible
                    && matches!(
                        self.layout.active_sidebar_view.as_str(),
                        "extensions" | "workbench.view.extensions"
                    ) =>
            {
                self.extensions_view.search_focused
            }
            _ => false,
        }
    }

    /// Updates caret visibility across all open text editors, sidebar inputs, and the active terminal panel.
    pub fn set_caret_blink_visible(&mut self, visible: bool) {
        self.editor_area.for_each_editor_mut(|_, ed| {
            ed.cursor_blink_visible = visible;
        });
        self.terminal_panel.cursor_blink_visible = visible;
        self.search_view.cursor_blink_visible = visible;
        self.scm_view.cursor_blink_visible = visible;
        self.extensions_view.search_input.cursor_blink_visible = visible;
    }

    /// Determines the desired mouse cursor shape for `pos` within `bounds`.
    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive()
            || !pos.x.is_finite()
            || !pos.y.is_finite()
            || !bounds.contains(pos)
        {
            return CursorShape::Default;
        }

        let regions = self.compute_regions(bounds);
        let base_font = self.last_editor_font.read().clone();
        let eff_ui = self.effective_ui_font_metrics(&base_font);

        // Active drags take highest priority so cursor remains consistent while pointer moves rapidly.
        if let Some(sash) = self.active_sash {
            return match sash {
                WorkbenchSash::Sidebar | WorkbenchSash::SecondarySidebar => CursorShape::ColResize,
                WorkbenchSash::Panel => {
                    if self.layout.effective_panel_position().is_horizontal() {
                        CursorShape::RowResize
                    } else {
                        CursorShape::ColResize
                    }
                }
            };
        }
        if self.editor_area.active_tab_drag.as_ref().is_some_and(|d| d.active) {
            return CursorShape::Grab;
        }
        if self.editor_area.active_sash_drag.is_some() {
            return self.editor_area.cursor_shape_at(pos, regions.editor_area);
        }

        // Topmost overlays
        let k = self.layout.title_scale();
        let title_pos = Point::new(pos.x / k, pos.y / k);
        let title_rect = regions.title_bar.scaled_by(1.0 / k);
        let title_window = bounds.scaled_by(1.0 / k);
        if self.layout.title_bar_visible && self.title_bar.is_dropdown_open() {
            if self
                .title_bar
                .submenu_rect(title_rect, title_window, &eff_ui)
                .is_some_and(|r| r.contains(title_pos))
            {
                return CursorShape::Pointer;
            }
            if let Some(menu_idx) = self.title_bar.open_menu_index {
                if let Some(dd_rect) =
                    self.title_bar
                        .dropdown_rect(title_rect, title_window, menu_idx, &eff_ui)
                {
                    if dd_rect.contains(title_pos) {
                        return CursorShape::Pointer;
                    }
                }
            }
        }
        if self.context_menu.is_open {
            if self
                .context_menu
                .compute_level_rects(bounds, &eff_ui)
                .iter()
                .any(|r| r.contains(pos))
            {
                return CursorShape::Pointer;
            }
            return CursorShape::Default;
        }
        if self.prompt_overlay.is_open() {
            let dialog = PromptOverlay::compute_dialog_bounds(bounds);
            if dialog.contains(pos) {
                if let Some(ime_rect) = self.prompt_overlay.ime_cursor_area(bounds, &eff_ui) {
                    let input_band = Rect::from_xywh(
                        dialog.min_x(),
                        ime_rect.min_y() - 4.0,
                        dialog.width(),
                        ime_rect.height() + 8.0,
                    );
                    if input_band.contains(pos) {
                        return CursorShape::Text;
                    }
                }
                return CursorShape::Pointer;
            }
            return CursorShape::Default;
        }
        if self.refactor_preview.is_visible {
            if (*self.refactor_preview.last_bounds.lock()).is_some_and(|r| r.contains(pos)) {
                return CursorShape::Pointer;
            }
            return CursorShape::Default;
        }
        if self.notifications.has_modal() {
            return CursorShape::Pointer;
        }
        if self.is_command_palette_open {
            if regions.command_palette.contains(pos) {
                let input_h = 36.0f32.min(regions.command_palette.height());
                if pos.y < regions.command_palette.min_y() + input_h {
                    return CursorShape::Text;
                }
                return CursorShape::Pointer;
            }
            return CursorShape::Default;
        }

        if self.activity_bar.is_popup_open() {
            return self
                .activity_bar
                .cursor_shape_at_with_overlay(pos, regions.activity_bar, bounds);
        }
        if self.status_bar.has_overlay_open() {
            return CursorShape::Pointer;
        }
        if self.peek_hierarchy.is_open
            || self.gutter_diff_peek.is_open
            || self.testing_view.is_peek_open()
        {
            return CursorShape::Pointer;
        }

        // Hovered workbench sashes
        for (sash_kind, sash_rect) in self.compute_sashes_for_bounds(bounds) {
            if sash_rect.contains(pos) {
                return match sash_kind {
                    WorkbenchSash::Sidebar | WorkbenchSash::SecondarySidebar => CursorShape::ColResize,
                    WorkbenchSash::Panel => {
                        if self.layout.effective_panel_position().is_horizontal() {
                            CursorShape::RowResize
                        } else {
                            CursorShape::ColResize
                        }
                    }
                };
            }
        }

        if self.layout.title_bar_visible && regions.title_bar.contains(pos) {
            return self
                .title_bar
                .cursor_shape_at(title_pos, title_rect, title_window);
        }
        if regions.trust_banner.is_finite_positive() && regions.trust_banner.contains(pos) {
            let rects = (*self.trust_banner_rects.read())
                .filter(|r| r.banner == regions.trust_banner)
                .unwrap_or_else(|| self.compute_trust_banner_rects(regions.trust_banner, &eff_ui));
            if rects.manage.contains(pos)
                || rects.learn_more.contains(pos)
                || rects.close.contains(pos)
            {
                return CursorShape::Pointer;
            }
            return CursorShape::Default;
        }
        if self.layout.activity_bar_visible && regions.activity_bar.contains(pos) {
            return self.activity_bar.cursor_shape_at(pos, regions.activity_bar);
        }
        if self.layout.status_bar_visible && regions.status_bar.contains(pos) {
            return self.status_bar.cursor_shape_at(pos, regions.status_bar);
        }
        if self.layout.sidebar_visible && regions.sidebar.contains(pos) {
            let view_id = self.layout.active_sidebar_view.as_str();
            return if view_id == "scm" || view_id == "workbench.view.scm" {
                self.scm_view.cursor_shape_at(pos, regions.sidebar)
            } else if view_id == "search" || view_id == "workbench.view.search" {
                self.search_view.cursor_shape_at(pos, regions.sidebar)
            } else if view_id == "extensions" || view_id == "workbench.view.extensions" {
                self.extensions_view.cursor_shape_at(pos, regions.sidebar)
            } else if view_id == "debug"
                || view_id == "workbench.view.debug"
                || view_id == "testing"
                || view_id == "workbench.view.testing"
                || view_id == "hierarchy"
                || view_id == "workbench.view.hierarchy"
                || view_id == "workbench.view.remote"
            {
                CursorShape::Pointer
            } else if self.sidebar_webview_editors.contains_key(view_id) {
                CursorShape::Default
            } else {
                self.explorer.cursor_shape_at(pos, regions.sidebar)
            };
        }
        if self.layout.secondary_sidebar_visible && regions.secondary_sidebar.contains(pos) {
            let (tab_outline, tab_hierarchy, close_rect, content_rect) =
                self.secondary_sidebar_rects(regions.secondary_sidebar);
            if tab_outline.contains(pos)
                || tab_hierarchy.contains(pos)
                || close_rect.contains(pos)
                || content_rect.contains(pos)
            {
                return CursorShape::Pointer;
            }
            return CursorShape::Default;
        }
        if self.layout.panel_visible && regions.panel.contains(pos) {
            if self
                .panel_tab_bounds
                .read()
                .iter()
                .any(|(_, r)| r.contains(pos))
                || (self.layout.active_panel_tab == "terminal"
                    && pos.y < regions.panel.min_y() + self.part_header_height()
                    && self.terminal_panel.toolbar_hover_target(pos).is_some())
            {
                return CursorShape::Pointer;
            }
            let content_rect = self.panel_content_rect(regions.panel);
            if content_rect.contains(pos) {
                return match self.layout.active_panel_tab.as_str() {
                    "terminal" => self.terminal_panel.cursor_shape_at(pos, content_rect),
                    "debug_console" => {
                        if pos.y >= (content_rect.max_y() - 28.0).max(content_rect.min_y()) {
                            CursorShape::Text
                        } else {
                            CursorShape::Default
                        }
                    }
                    "problems" => CursorShape::Pointer,
                    _ => CursorShape::Default,
                };
            }
            return CursorShape::Default;
        }
        if regions.editor_area.contains(pos) {
            return self.editor_area.cursor_shape_at(pos, regions.editor_area);
        }

        CursorShape::Default
    }

    pub fn toggle_sidebar(&mut self) {
        self.layout.toggle_sidebar();
        self.last_action = Some(WorkbenchAction::SidebarToggled(self.layout.sidebar_visible));
    }

    /// The part of the panel title bar between the view tabs (ending at `min_x`) and the panel's
    /// own Maximize/Close actions (starting at `max_x`), where the terminal toolbar goes.
    pub fn panel_terminal_title_slot(
        height: f32,
        min_x: f32,
        max_x: f32,
        hover: Option<Point>,
    ) -> crate::terminal_panel::TerminalTitleBarSlot {
        crate::terminal_panel::TerminalTitleBarSlot {
            height,
            min_x,
            max_x,
            hover,
        }
    }

    /// Height of the row of view tabs on top of the panel and the secondary side bar.
    pub fn part_header_height(&self) -> f32 {
        if self.layout.modern_ui {
            32.0
        } else {
            26.0
        }
    }

    pub fn panel_content_rect(&self, panel_rect: Rect) -> Rect {
        let tab_h = self.part_header_height();
        Rect::from_xywh(
            panel_rect.min_x(),
            panel_rect.min_y() + tab_h,
            panel_rect.width(),
            (panel_rect.height() - tab_h).max(0.0),
        )
    }

    pub fn toggle_panel(&mut self) {
        self.layout.toggle_panel();
        if !self.layout.panel_visible && self.focused_region == FocusedRegion::Panel {
            self.focused_region = FocusedRegion::Editor;
        }
        let shows_terminal = self.layout.panel_visible
            && ViewPlacementRegistry::normalize_view_id(&self.layout.active_panel_tab) == "terminal";
        if shows_terminal {
            // Opening the terminal view starts a shell, as in VS Code.
            let cwd = self.workspace.folders().first().map(|f| f.path.clone());
            self.terminal_panel.ensure_default_terminal(cwd);
        }
        if self.layout.panel_visible {
            self.focused_region = FocusedRegion::Panel;
        }
        self.last_action = Some(WorkbenchAction::PanelToggled(self.layout.panel_visible));
    }

    pub fn open_settings(&mut self, config: Option<ConfigurationService>) {
        self.pending_settings_open.store(false, Ordering::SeqCst);
        self.editor_area.open_settings(config);
        self.editor_area.sync_breadcrumbs(Some(&self.workspace));
        self.focused_region = FocusedRegion::Editor;
    }

    pub fn open_trust_manager(
        &mut self,
        trust_service: rustcode_platform::trust::WorkspaceTrustService,
        folders: Vec<String>,
    ) {
        self.editor_area.open_trust_manager(trust_service, folders);
        self.editor_area.sync_breadcrumbs(Some(&self.workspace));
        self.focused_region = FocusedRegion::Editor;
    }

    /// Returns `true` when the Restricted Mode banner should be displayed according to
    /// `is_restricted_mode`, `security.workspace.trust.banner`, and dismissal state.
    pub fn is_trust_banner_visible(&self) -> bool {
        if !self.is_restricted_mode {
            return false;
        }
        match self.trust_banner_mode {
            WorkspaceTrustBannerMode::Never => false,
            WorkspaceTrustBannerMode::UntilDismissed | WorkspaceTrustBannerMode::Always => {
                !self.trust_banner_dismissed
            }
        }
    }

    fn active_banner_height(&self) -> f32 {
        if self.is_trust_banner_visible() {
            crate::layout::WorkbenchLayout::BANNER_HEIGHT
        } else {
            0.0
        }
    }

    /// Returns the localized Restricted Mode banner message matching VS Code's folder,
    /// workspace, or window wording (`workspace.contribution.ts`).
    pub fn trust_banner_message(&self) -> String {
        let specific_key = if self.workspace.is_multi_root()
            || self.workspace.configuration_file.is_some()
        {
            "trust.bannerMessageWorkspace"
        } else if !self.workspace.folders().is_empty() {
            "trust.bannerMessageFolder"
        } else {
            "trust.bannerMessage"
        };
        if specific_key != "trust.bannerMessage" {
            let specific = self.localizer.chrome(specific_key);
            let default_specific = rustcode_platform::i18n::find_chrome_entry(specific_key)
                .map(|e| e.default_en)
                .unwrap_or("");
            if specific != default_specific {
                return specific;
            }
            // Honor translations registered on the generic `trust.bannerMessage` catalog key.
            let generic = self.localizer.chrome("trust.bannerMessage");
            let default_generic = rustcode_platform::i18n::find_chrome_entry("trust.bannerMessage")
                .map(|e| e.default_en)
                .unwrap_or("");
            if generic != default_generic {
                return generic;
            }
            return specific;
        }
        self.localizer.chrome("trust.bannerMessage")
    }

    pub fn trust_banner_manage_label(&self) -> String {
        self.localizer.chrome("trust.manageAction")
    }

    pub fn trust_banner_learn_more_label(&self) -> String {
        self.localizer.chrome("trust.learnMoreAction")
    }

    /// Compute exact hit-test rectangles for the Restricted Mode banner's links and close button.
    pub fn compute_trust_banner_rects(
        &self,
        banner_rect: Rect,
        ui_font: &FontMetrics,
    ) -> TrustBannerRects {
        let text_font_size = (ui_font.font_size * 0.88).max(1.0);
        let icon_font_size = (ui_font.font_size * 0.96).max(1.0);
        let close_size = 20.0f32.min(banner_rect.height());
        let close_y = banner_rect.min_y() + ((banner_rect.height() - close_size) * 0.5).max(0.0);
        let close = Rect::from_xywh(
            (banner_rect.max_x() - close_size - 8.0).max(banner_rect.min_x()),
            close_y,
            close_size,
            close_size,
        );

        let shield_x = banner_rect.min_x() + 12.0;
        let shield_w = measure_label_width("$(shield)", ui_font, icon_font_size).max(14.0);
        let msg_x = shield_x + shield_w + 8.0;

        let msg = self.trust_banner_message();
        let manage_label = self.trust_banner_manage_label();
        let learn_more_label = self.trust_banner_learn_more_label();

        let msg_w = ui_font.text_width_sized(&msg, text_font_size);
        let manage_w = ui_font
            .text_width_sized(&manage_label, text_font_size)
            .max(36.0);
        let learn_more_w = ui_font
            .text_width_sized(&learn_more_label, text_font_size)
            .max(52.0);
        let link_gap = 12.0;
        let msg_links_gap = 12.0;
        let links_total_w = manage_w + link_gap + learn_more_w;

        let right_limit = (close.min_x() - 10.0).max(msg_x);
        let avail_for_msg = (right_limit - msg_x - msg_links_gap - links_total_w).max(0.0);
        let rendered_msg_w = msg_w.min(avail_for_msg);

        let link_h = banner_rect.height().min(22.0);
        let link_y = banner_rect.min_y() + ((banner_rect.height() - link_h) * 0.5).max(0.0);

        let manage_x = (msg_x
            + rendered_msg_w
            + if rendered_msg_w > 0.0 {
                msg_links_gap
            } else {
                0.0
            })
        .min((right_limit - links_total_w).max(msg_x));
        let manage = Rect::from_xywh(
            manage_x,
            link_y,
            manage_w.min((right_limit - manage_x).max(0.0)),
            link_h,
        );
        let learn_more_x = manage.max_x() + link_gap;
        let learn_more = Rect::from_xywh(
            learn_more_x,
            link_y,
            learn_more_w.min((right_limit - learn_more_x).max(0.0)),
            link_h,
        );

        TrustBannerRects {
            banner: banner_rect,
            manage,
            learn_more,
            close,
        }
    }

    /// Legacy helper preserved for callers expecting `(banner, editor_rect)`.
    /// The Restricted Mode banner now spans the full window width directly beneath the title bar
    /// via `compute_regions(bounds).trust_banner`, so `regions.editor_area` is already shifted.
    pub fn split_trust_banner_rect(&self, editor_rect: Rect) -> (Option<Rect>, Rect) {
        (None, editor_rect)
    }

    pub fn open_notebook(&mut self, uri: &str, title: &str, content: &str, is_preview: bool) {
        self.editor_area.open_notebook(uri, title, content, is_preview);
        self.editor_area.sync_breadcrumbs(Some(&self.workspace));
        self.focused_region = FocusedRegion::Editor;
    }

    pub fn new_untitled_notebook(&mut self) {
        let mut n = 1usize;
        let uri = loop {
            let candidate = format!("untitled://Untitled-{}.ipynb", n);
            if !self.editor_area.notebooks.contains_key(&candidate) {
                break candidate;
            }
            n += 1;
        };
        let title = format!("Untitled-{}.ipynb", n);
        self.editor_area.open_notebook(&uri, &title, "", false);
        self.editor_area.sync_breadcrumbs(Some(&self.workspace));
        self.focused_region = FocusedRegion::Editor;
    }

    fn process_extensions_action(&mut self) {
        if let Some(act) = self.extensions_view.last_action.take() {
            self.last_action = Some(WorkbenchAction::ExtensionsAction(act));
        }
    }

    fn process_search_action(&mut self) {
        let Some(act) = self.search_view.last_action.take() else {
            return;
        };
        match act {
            SearchAction::OpenMatch { path, line, col } => {
                let target_uri = self
                    .editor_area
                    .find_open_tab_uri_for_path(&path)
                    .unwrap_or_else(|| rustcode_platform::path_to_file_uri(&path));
                let title = path
                    .file_name()
                    .map_or("untitled", |n| n.to_str().unwrap_or(""));
                self.open_path_in_editor(&target_uri, title, &path, true);
                if let Some(active_editor) = self.editor_area.active_editor_mut() {
                    active_editor.jump_to_position_and_unfold(rustcode_editor::Position::new(
                        line.saturating_sub(1),
                        col,
                    ));
                }
                self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                self.last_action = Some(WorkbenchAction::OpenFile(path));
            }
            SearchAction::ExecuteSearch
            | SearchAction::Refresh
            | SearchAction::ToggleMatchCase
            | SearchAction::ToggleWholeWord
            | SearchAction::ToggleRegex => {
                if self.defer_search_execution {
                    self.last_action = Some(WorkbenchAction::SearchAction(act));
                } else if !self.search_view.query.query.trim().is_empty()
                    || matches!(act, SearchAction::ExecuteSearch | SearchAction::Refresh)
                {
                    self.search_view.execute_search(self.workspace.folders());
                }
            }
            SearchAction::ClearSearch => {
                self.search_view.clear();
                self.last_action = Some(WorkbenchAction::SearchAction(SearchAction::ClearSearch));
            }
            other => {
                self.last_action = Some(WorkbenchAction::SearchAction(other));
            }
        }
    }

    pub fn is_prompt_open(&self) -> bool {
        self.prompt_overlay.is_open()
    }

    pub fn is_explorer_input_active(&self) -> bool {
        self.focused_region == FocusedRegion::Sidebar && self.explorer.is_input_active()
    }

    pub fn is_extensions_search_focused(&self) -> bool {
        self.focused_region == FocusedRegion::Sidebar
            && self.layout.sidebar_visible
            && matches!(
                self.layout.active_sidebar_view.as_str(),
                "extensions" | "workbench.view.extensions"
            )
            && self.extensions_view.search_focused
    }

    fn focused_sidebar_view_id(&self) -> Option<&str> {
        if self.focused_region != FocusedRegion::Sidebar {
            return None;
        }
        let raw = if self.secondary_sidebar_focused {
            if !self.layout.secondary_sidebar_visible {
                return None;
            }
            self.layout.active_secondary_sidebar_view.as_str()
        } else {
            if !self.layout.sidebar_visible {
                return None;
            }
            self.layout.active_sidebar_view.as_str()
        };
        let norm = ViewPlacementRegistry::normalize_view_id(raw);
        if norm.is_empty() {
            Some("explorer")
        } else {
            Some(norm)
        }
    }

    fn is_view_input_focused(&self, norm_view_id: &str) -> bool {
        match norm_view_id {
            "explorer" | "" => self.explorer.is_input_active(),
            "search" => self.search_view.is_text_input_focused(),
            "scm" => self.scm_view.is_input_focused(),
            "extensions" => self.extensions_view.search_focused,
            "debug" => {
                self.debug_sidebar.editing_variable.is_some()
                    || self.debug_sidebar.watch.add_input_active
                    || self.debug_sidebar.watch.editing_id.is_some()
                    || self.debug_sidebar.breakpoints_state.condition_editor.is_some()
                    || self.debug_sidebar.breakpoints_state.adding_function_bp
            }
            "debug_console" => self.debug_console.input_focused || self.debug_console.filter_focused,
            "problems" => self.problems_panel.filter_focused,
            "output" => self.output_panel.filter.focused,
            "terminal" => {
                self.terminal_panel.is_focused
                    || self.terminal_panel.tabs_sidebar.inline_rename_id.is_some()
                    || self.terminal_panel.find.open
            }
            "remote" => self.remote_explorer.pending_ssh_prompt.is_some(),
            _ => false,
        }
    }

    /// Returns `true` whenever any text input, textarea, search/replace/filter box, SCM commit
    /// input, Explorer inline rename/new-file/new-folder/filter input, command palette / quick
    /// input, modal prompt overlay, debug variable/watch/breakpoint input, terminal input/rename/
    /// find bar, or editor-hosted input has keyboard focus (`inputFocus`).
    pub fn is_input_focused(&self) -> bool {
        if self.prompt_overlay.is_open()
            || self.is_command_palette_open
            || self.focused_region == FocusedRegion::CommandPalette
        {
            return true;
        }
        match self.focused_region {
            FocusedRegion::Sidebar => self
                .focused_sidebar_view_id()
                .is_some_and(|id| self.is_view_input_focused(id)),
            FocusedRegion::Panel => {
                if !self.layout.panel_visible {
                    return false;
                }
                let norm = ViewPlacementRegistry::normalize_view_id(&self.layout.active_panel_tab);
                self.is_view_input_focused(norm)
            }
            FocusedRegion::Editor => {
                if self.editor_area.active_editor().is_some() {
                    return true;
                }
                self.editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .is_some_and(|t| {
                        self.search_editors
                            .get(&t.uri)
                            .is_some_and(|v| !matches!(v.focus, SearchEditorFocus::Results))
                            || self
                                .editor_area
                                .settings_views
                                .get(&t.uri)
                                .is_some_and(|v| !matches!(v.focus, SettingsFocus::None))
                            || self
                                .editor_area
                                .keybindings_views
                                .get(&t.uri)
                                .is_some_and(|v| v.editing_when || v.record_keys_mode)
                            || self
                                .editor_area
                                .trust_views
                                .get(&t.uri)
                                .is_some_and(|v| v.input_focused)
                            || self.editor_area.diff_editors.contains_key(&t.uri)
                            || self
                                .editor_area
                                .merge_editors
                                .get(&t.uri)
                                .is_some_and(|v| v.result_focused)
                            || self
                                .editor_area
                                .notebooks
                                .get(&t.uri)
                                .is_some_and(|v| v.editing_cell)
                            || self
                                .memory_views
                                .get(&t.uri)
                                .is_some_and(|v| v.address_input_focused)
                            || self
                                .simple_browsers
                                .get(&t.uri)
                                .is_some_and(|v| v.url_focused)
                            || (terminal_id_from_editor_uri(&t.uri).is_some()
                                && (self.terminal_panel.is_focused
                                    || self.terminal_panel.tabs_sidebar.inline_rename_id.is_some()
                                    || self.terminal_panel.find.open))
                    })
            }
            FocusedRegion::StatusBar | FocusedRegion::ActivityBar => false,
            FocusedRegion::CommandPalette => true,
        }
    }

    /// Returns `true` only when the Explorer view is visible and focused (primary sidebar,
    /// secondary sidebar, or panel), no modal overlay or context menu is open, and the Explorer
    /// tree itself holds focus (not an inline rename, new-file/folder, delete-confirm, or filter).
    pub fn is_files_explorer_focused(&self) -> bool {
        if self.prompt_overlay.is_open()
            || self.is_command_palette_open
            || self.context_menu.is_open
            || self.explorer.is_input_active()
        {
            return false;
        }
        match self.focused_region {
            FocusedRegion::Sidebar => self.focused_sidebar_view_id() == Some("explorer"),
            FocusedRegion::Panel => {
                self.layout.panel_visible
                    && ViewPlacementRegistry::normalize_view_id(&self.layout.active_panel_tab)
                        == "explorer"
            }
            FocusedRegion::Editor
            | FocusedRegion::StatusBar
            | FocusedRegion::ActivityBar
            | FocusedRegion::CommandPalette => false,
        }
    }

    /// Returns `true` when the Explorer Folders section is visible (`foldersViewVisible`).
    pub fn is_folders_view_visible(&self) -> bool {
        if !self.explorer.show_folders {
            return false;
        }
        let in_primary = self.layout.sidebar_visible
            && matches!(
                ViewPlacementRegistry::normalize_view_id(&self.layout.active_sidebar_view),
                "explorer" | ""
            );
        let in_secondary = self.layout.secondary_sidebar_visible
            && ViewPlacementRegistry::normalize_view_id(&self.layout.active_secondary_sidebar_view)
                == "explorer";
        let in_panel = self.layout.panel_visible
            && ViewPlacementRegistry::normalize_view_id(&self.layout.active_panel_tab)
                == "explorer";
        in_primary || in_secondary || in_panel
    }

    /// Returns `true` when the selected Explorer path is a workspace root folder
    /// (`explorerResourceIsRoot`).
    pub fn is_explorer_resource_root(&self) -> bool {
        let Some(selected) = self.explorer.model.selected_path.as_deref() else {
            return false;
        };
        self.explorer.model.is_root_path(selected)
            || self
                .workspace
                .folders()
                .iter()
                .any(|f| rustcode_platform::paths_equivalent(&f.path, selected))
    }

    /// Returns the VS Code `scmResourceGroup` id (`"index"`, `"workingTree"`, `"untracked"`, or
    /// `"merge"`) of the most recently right-clicked SCM target, if any.
    pub fn active_scm_resource_group(&self) -> Option<&'static str> {
        self.scm_view.context_group()
    }

    /// Double-clicking a file in the explorer keeps its preview tab open.
    fn keep_selected_explorer_file_open(&mut self) {
        let Some(path) = self.explorer.model.selected_path.as_deref() else {
            return;
        };
        let selected = self.editor_area.find_open_tab_uri_for_path(path);
        let active = self.editor_area.model.current_group_ref().active_tab();
        if selected.is_some_and(|uri| active.is_some_and(|tab| tab.uri == uri)) {
            self.editor_area.keep_editor_open(None);
        }
    }

    fn process_explorer_action(&mut self) {
        if let Some(action) = self.explorer.last_action.take() {
            match action {
                ExplorerAction::OpenFile(path) => {
                    let started = std::time::Instant::now();
                    let target_uri = self
                        .editor_area
                        .find_open_tab_uri_for_path(&path)
                        .unwrap_or_else(|| rustcode_platform::path_to_file_uri(&path));
                    let title = path
                        .file_name()
                        .map_or("untitled", |n| n.to_str().unwrap_or(""));
                    self.open_path_in_editor(&target_uri, title, &path, true);
                    crate::window::report_slow("open: read file and create editor", started);
                    let started = std::time::Instant::now();
                    self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                    crate::window::report_slow("open: breadcrumbs", started);
                    self.last_action = Some(WorkbenchAction::OpenFile(path));
                }
                ExplorerAction::CreateFile(path) => {
                    let target_uri = self
                        .editor_area
                        .find_open_tab_uri_for_path(&path)
                        .unwrap_or_else(|| rustcode_platform::path_to_file_uri(&path));
                    let title = path
                        .file_name()
                        .map_or("untitled", |n| n.to_str().unwrap_or(""));
                    self.open_path_in_editor(&target_uri, title, &path, false);
                    self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                    self.last_action =
                        Some(WorkbenchAction::ExplorerAction(ExplorerAction::CreateFile(path)));
                }
                ExplorerAction::Renamed { old_path, new_path } => {
                    self.editor_area.rename_tab(&old_path, &new_path);
                    self.last_action =
                        Some(WorkbenchAction::ExplorerAction(ExplorerAction::Renamed {
                            old_path,
                            new_path,
                        }));
                }
                ExplorerAction::Deleted(path) => {
                    self.editor_area.close_tabs_for_path(&path);
                    self.last_action =
                        Some(WorkbenchAction::ExplorerAction(ExplorerAction::Deleted(path)));
                }
                ExplorerAction::ToggleDir(_) => {}
                other => {
                    self.last_action = Some(WorkbenchAction::ExplorerAction(other));
                }
            }
        }
    }

    fn process_editor_area_action(&mut self) {
        match self.editor_area.last_action.take() {
            Some(EditorAreaAction::TitleCommand(command)) => {
                self.last_action = Some(WorkbenchAction::ExecuteCommand(command));
            }
            Some(EditorAreaAction::TitleMenu) => {
                let anchor = self.editor_area.title_menu_anchor;
                self.open_editor_title_menu(anchor);
            }
            Some(EditorAreaAction::MergeEditor(act)) => {
                if let MergeEditorAction::CompareConflict {
                    ref relative_path,
                    ref current_label,
                    ref incoming_label,
                    ref current_text,
                    ref incoming_text,
                } = act
                {
                    let uri = format!("merge-compare://{}", relative_path);
                    let title = format!(
                        "{} ({} ↔ {})",
                        relative_path, current_label, incoming_label
                    );
                    self.editor_area
                        .open_diff(&uri, &title, current_text, incoming_text);
                }
                self.last_action = Some(WorkbenchAction::MergeEditor(act));
            }
            Some(EditorAreaAction::Trust(act)) => {
                self.last_action = Some(WorkbenchAction::TrustAction(act));
            }
            Some(EditorAreaAction::Keybindings(act)) => {
                self.last_action = Some(WorkbenchAction::KeybindingsAction(act));
            }
            Some(EditorAreaAction::ExtensionDetail(act)) => {
                self.last_action = Some(WorkbenchAction::ExtensionDetailAction(act));
            }
            Some(EditorAreaAction::MarkdownPreview(
                crate::markdown_preview::MarkdownPreviewAction::OpenUrl(url),
            )) => {
                if let Some(cmd) = url.strip_prefix("command:") {
                    let cmd_id = cmd.split('?').next().unwrap_or(cmd).trim();
                    if !cmd_id.is_empty() {
                        self.last_action = Some(WorkbenchAction::ExecuteCommand(cmd_id.to_string()));
                    }
                } else {
                    self.last_action = Some(WorkbenchAction::ExtensionDetailAction(
                        ExtensionDetailAction::OpenExternalUrl(url),
                    ));
                }
            }
            Some(EditorAreaAction::Welcome(act)) => {
                self.last_action = Some(match act {
                    crate::welcome::WelcomeAction::Command(command) => {
                        WorkbenchAction::ExecuteCommand(command)
                    }
                    crate::welcome::WelcomeAction::OpenRecent(path) => {
                        WorkbenchAction::OpenRecentFolder(path)
                    }
                });
            }
            _ => {}
        }
    }

    fn process_testing_action(&mut self) {
        if let Some(act) = self.testing_view.last_action.take() {
            match act {
                TestingAction::FindTestExtensions => {
                    self.layout.set_sidebar_view("workbench.view.extensions");
                    self.extensions_view
                        .apply_search_query("@category:\"testing\"");
                    self.focused_region = FocusedRegion::Sidebar;
                }
                TestingAction::OpenUri(uri) => {
                    if let Some(path) = decode_test_uri_to_path(&uri) {
                        let target_uri = self
                            .editor_area
                            .find_open_tab_uri_for_path(&path)
                            .unwrap_or_else(|| rustcode_platform::path_to_file_uri(&path));
                        let title = path
                            .file_name()
                            .map_or("untitled", |n| n.to_str().unwrap_or(""));
                        self.open_path_in_editor(&target_uri, title, &path, false);
                        self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                        self.focused_region = FocusedRegion::Editor;
                        self.last_action = Some(WorkbenchAction::OpenFile(path));
                    }
                }
                other => {
                    self.last_action = Some(WorkbenchAction::TestingAction(other));
                }
            }
        }
    }

    // --- Layout Region Calculations ---

    /// `window.zoomLevel` scales the whole window through the surface scale factor, so fonts
    /// keep their configured size here.
    pub fn effective_font_metrics(&self, base: &FontMetrics) -> FontMetrics {
        base.clone()
    }

    pub fn effective_ui_font_metrics(&self, fallback: &FontMetrics) -> FontMetrics {
        self.effective_font_metrics(self.ui_font_metrics.as_ref().unwrap_or(fallback))
    }

    pub fn effective_terminal_font_metrics(&self, fallback: &FontMetrics) -> FontMetrics {
        self.effective_font_metrics(self.terminal_font_metrics.as_ref().unwrap_or(fallback))
    }

    pub(crate) fn compute_sashes_for_bounds(&self, bounds: Rect) -> Vec<(WorkbenchSash, Rect)> {
        self.layout
            .compute_sashes_with_banner(bounds, self.active_banner_height())
            .into_iter()
            .map(|s| {
                let kind = match s.kind {
                    LayoutSashKind::PrimarySidebar => WorkbenchSash::Sidebar,
                    LayoutSashKind::SecondarySidebar => WorkbenchSash::SecondarySidebar,
                    LayoutSashKind::Panel => WorkbenchSash::Panel,
                };
                (kind, s.rect)
            })
            .collect()
    }

    fn update_sash_drag(&mut self, sash: WorkbenchSash, pos: Point, bounds: Rect) {
        if !pos.x.is_finite() || !pos.y.is_finite() || !bounds.is_finite_positive() {
            return;
        }
        let kind = match sash {
            WorkbenchSash::Sidebar => LayoutSashKind::PrimarySidebar,
            WorkbenchSash::SecondarySidebar => LayoutSashKind::SecondarySidebar,
            WorkbenchSash::Panel => LayoutSashKind::Panel,
        };
        let banner_h = self.active_banner_height();
        self.layout
            .mutate(|l| l.apply_sash_drag_with_banner(kind, pos, bounds, banner_h));
    }

    fn secondary_sidebar_outline_items(&self) -> Vec<(String, u32)> {
        let outline_rows = self.explorer.outline.flattened_rows();
        if !outline_rows.is_empty() {
            return outline_rows
                .into_iter()
                .map(|r| {
                    let indent = "  ".repeat(r.depth);
                    (format!("{}{}", indent, r.name), r.selection_range.start.line)
                })
                .collect();
        }
        let Some(tab) = self.editor_area.model.current_group_ref().active_tab() else {
            return Vec::new();
        };
        let Some(ed) = self
            .editor_area
            .editor_for_group(self.editor_area.model.active_group_id(), &tab.uri)
        else {
            return Vec::new();
        };
        let text = ed.text();
        let path = if rustcode_platform::is_file_uri(&tab.uri) {
            rustcode_platform::file_uri_to_path(&tab.uri)
        } else {
            PathBuf::from(&tab.title)
        };
        search_document_symbols(&text, &path)
            .into_iter()
            .map(|s| (s.name, s.location.range.start.line))
            .collect()
    }

    /// Return ordered `(view_id, display_label)` tabs currently placed in the Secondary Sidebar.
    pub fn secondary_sidebar_tabs(&self) -> Vec<(String, String)> {
        let mut tabs: Vec<(String, String)> = self
            .layout
            .view_placements
            .views_in(ViewLocation::SecondarySidebar)
            .into_iter()
            // Title case, like the side bar and panel titles (`Outline`, not `OUTLINE`).
            .map(|e| (e.view_id.clone(), e.title.clone()))
            .collect();
        let active_norm = ViewPlacementRegistry::normalize_view_id(
            &self.layout.active_secondary_sidebar_view,
        );
        if !active_norm.is_empty() && !tabs.iter().any(|(id, _)| id == active_norm) {
            let label = self
                .layout
                .view_placements
                .entries()
                .iter()
                .find(|e| e.view_id == active_norm)
                .map(|e| e.title.clone())
                .unwrap_or_else(|| active_norm.to_string());
            tabs.push((active_norm.to_string(), label));
        }
        if tabs.is_empty() {
            tabs.push(("outline".to_string(), "Outline".to_string()));
            tabs.push(("hierarchy".to_string(), "Hierarchy".to_string()));
        }
        tabs
    }

    /// Return ordered `(tab_id, display_label)` tabs currently placed in the Panel.
    pub fn panel_tabs(&self) -> Vec<(String, String)> {
        let mut placed: Vec<(String, String)> = self
            .layout
            .view_placements
            .views_in(ViewLocation::Panel)
            .into_iter()
            .map(|e| {
                // Title case, like current VS Code (`Terminal`, not `TERMINAL`). The problem count
                // is a badge next to the label, shown only when there are problems.
                (e.view_id.clone(), e.title.clone())
            })
            .collect();

        // Keep standard VS Code panel tab order for built-in panel tabs.
        let priority = |id: &str| -> usize {
            match id {
                "problems" => 0,
                "output" => 1,
                "debug_console" => 2,
                "terminal" => 3,
                "ports" => 4,
                "test_results" => 5,
                _ => 10,
            }
        };
        if !placed.iter().any(|(id, _)| id == "test_results") {
            placed.push(("test_results".to_string(), "Test Results".to_string()));
        }
        placed.sort_by_key(|(id, _)| priority(id));

        let active_norm = ViewPlacementRegistry::normalize_view_id(&self.layout.active_panel_tab);
        if !active_norm.is_empty() && !placed.iter().any(|(id, _)| id == active_norm) {
            let label = self
                .layout
                .view_placements
                .entries()
                .iter()
                .find(|e| e.view_id == active_norm)
                .map(|e| e.title.clone())
                .unwrap_or_else(|| active_norm.to_string());
            placed.push((active_norm.to_string(), label));
        }
        placed
    }

    /// Draw the 1 px rounded outline of each visible part and cover what its content painted
    /// outside the rounded corners with the shell colour.
    fn render_modern_cards(
        &self,
        regions: &WorkbenchRegions,
        theme: &WorkbenchThemeStyles,
        scene: &mut Scene,
    ) {
        let modern = theme.modern;
        let bar_is_rail = self.layout.activity_bar_location
            == crate::layout::ActivityBarLocation::Default;
        let rail = if self.layout.activity_bar_visible && bar_is_rail {
            regions.activity_bar
        } else {
            Rect::zero()
        };
        // The compact activity bar sits inside the side bar card.
        let sidebar = if self.layout.sidebar_visible {
            union_rects(regions.sidebar, if bar_is_rail { rail } else { regions.activity_bar })
        } else {
            rail
        };
        let mut cards = vec![(sidebar, modern.card_border)];
        if rail.is_finite_positive() && self.layout.sidebar_visible {
            // The rail and the side bar are one card with a line between them.
            let x = match self.layout.sidebar_location {
                crate::layout::SideBarLocation::Left => rail.max_x() - 1.0,
                crate::layout::SideBarLocation::Right => rail.min_x(),
            };
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(x, rail.min_y(), 1.0, rail.height()))
                    .with_background(modern.card_border),
            );
        }
        cards.push((regions.editor_area, modern.editor_border));
        if self.layout.panel_visible {
            cards.push((regions.panel, modern.card_border));
        }
        if self.layout.secondary_sidebar_visible {
            cards.push((regions.secondary_sidebar, modern.card_border));
        }
        let radius = modern.card_radius();
        for (card, border) in cards {
            if !card.is_finite_positive() {
                continue;
            }
            if radius > 0.0 {
                push_corner_mask(scene, card, radius, modern.shell_bg);
            }
            scene.push_finite_quad(
                Quad::new(card)
                    .with_border(border, 1.0)
                    .with_corner_radius(radius),
            );
        }
    }

    /// Render any built-in or extension-contributed view into `rect`, enabling flexible
    /// view placement across Primary Sidebar, Secondary Sidebar, and Panel.
    #[allow(clippy::too_many_arguments)]
    fn render_placed_view(
        &self,
        view_id: &str,
        rect: Rect,
        theme: &WorkbenchThemeStyles,
        ui_font: &FontMetrics,
        terminal_font: &FontMetrics,
        scene: &mut Scene,
        fallback_to_explorer: bool,
    ) {
        if !rect.is_finite_positive() {
            return;
        }
        let norm = ViewPlacementRegistry::normalize_view_id(view_id);
        match norm {
            "explorer" => self.explorer.render(rect, theme, ui_font, scene),
            "scm" => self.scm_view.render(rect, theme, ui_font, scene),
            "debug" => self.debug_sidebar.render(rect, theme, ui_font, scene),
            "search" => self.search_view.render(rect, theme, ui_font, scene),
            "extensions" => self.extensions_view.render(rect, theme, ui_font, scene),
            "testing" => self.testing_view.render(rect, theme, ui_font, scene),
            "hierarchy" => self.hierarchy_view.render(rect, theme, ui_font, scene),
            "remote" => self.remote_explorer.render(rect, theme, ui_font, scene),
            "problems" => self.problems_panel.render(rect, theme, ui_font, scene),
            "output" => self.output_panel.render(rect, theme, ui_font, scene),
            "debug_console" => self.debug_console.render(rect, theme, ui_font, scene),
            "terminal" => self
                .terminal_panel
                .render_with_fonts(rect, theme, ui_font, terminal_font, scene),
            "ports" => self.ports_view.render(rect, theme, ui_font, scene),
            "test_results" => self
                .testing_view
                .render_results_panel(rect, theme, ui_font, scene),
            "outline" => {
                scene.push_finite_quad(Quad::new(rect).with_background(theme.sidebar_bg));
                let symbols = self.secondary_sidebar_outline_items();
                if symbols.is_empty() {
                    scene.push_finite_text(
                        GlyphRun::new(
                            "No symbols in active editor".to_string(),
                            Point::new(rect.min_x() + 10.0, rect.min_y() + 10.0),
                            rect,
                            theme.breadcrumb_fg,
                            ui_font.font_size * 0.9,
                        )
                        .with_font_metrics(ui_font),
                    );
                } else {
                    for (idx, (sym_name, _)) in symbols.iter().enumerate() {
                        let ry = rect.min_y() + 4.0 + (idx as f32) * 22.0;
                        if ry + 20.0 > rect.max_y() {
                            break;
                        }
                        let row_rect = Rect::from_xywh(
                            rect.min_x() + 4.0,
                            ry,
                            (rect.width() - 8.0).max(0.0),
                            20.0,
                        );
                        scene.push_finite_text(
                            GlyphRun::new(
                                sym_name.clone(),
                                Point::new(row_rect.min_x() + 6.0, ry + 3.0),
                                row_rect,
                                theme.sidebar_fg,
                                ui_font.font_size * 0.9,
                            )
                            .with_font_metrics(ui_font),
                        );
                    }
                }
            }
            "timeline" => {
                scene.push_finite_quad(Quad::new(rect).with_background(theme.sidebar_bg));
                let local_len = self.explorer.timeline.local_history.len();
                let commit_len = self.explorer.timeline.commits.len();
                if local_len == 0 && commit_len == 0 {
                    scene.push_finite_text(
                        GlyphRun::new(
                            "No timeline entries".to_string(),
                            Point::new(rect.min_x() + 10.0, rect.min_y() + 10.0),
                            rect,
                            theme.breadcrumb_fg,
                            ui_font.font_size * 0.9,
                        )
                        .with_font_metrics(ui_font),
                    );
                } else {
                    let labels = self
                        .explorer
                        .timeline
                        .local_history
                        .iter()
                        .map(|h| h.label.clone())
                        .chain(
                            self.explorer
                                .timeline
                                .commits
                                .iter()
                                .map(|c| c.message.clone()),
                        );
                    for (idx, label) in labels.enumerate() {
                        let ry = rect.min_y() + 4.0 + (idx as f32) * 22.0;
                        if ry + 20.0 > rect.max_y() {
                            break;
                        }
                        let row_rect = Rect::from_xywh(
                            rect.min_x() + 4.0,
                            ry,
                            (rect.width() - 8.0).max(0.0),
                            20.0,
                        );
                        scene.push_finite_text(
                            GlyphRun::new(
                                label,
                                Point::new(row_rect.min_x() + 6.0, ry + 3.0),
                                row_rect,
                                theme.sidebar_fg,
                                ui_font.font_size * 0.9,
                            )
                            .with_font_metrics(ui_font),
                        );
                    }
                }
            }
            other => {
                if let Some(wv_ed) = self
                    .sidebar_webview_editors
                    .get(view_id)
                    .or_else(|| self.sidebar_webview_editors.get(other))
                {
                    wv_ed.render(rect, theme, ui_font, scene);
                } else if fallback_to_explorer {
                    self.explorer.render(rect, theme, ui_font, scene);
                } else {
                    scene.push_finite_quad(Quad::new(rect).with_background(theme.panel_bg));
                }
            }
        }
    }

    fn process_problems_action(&mut self) {
        if let Some(act) = self.problems_panel.last_action.take() {
            match act {
                ProblemsAction::JumpToLocation { uri, position } => {
                    let path = rustcode_platform::file_uri_to_path(&uri);
                    let title = path
                        .file_name()
                        .map_or("untitled", |n| n.to_str().unwrap_or(""));
                    let target_uri = if !uri.contains("://") && !path.is_absolute() {
                        uri.clone()
                    } else {
                        self.editor_area
                            .find_open_tab_uri_for_path(&path)
                            .unwrap_or_else(|| uri.clone())
                    };
                    self.open_path_in_editor(&target_uri, title, &path, true);
                    if let Some(active_editor) = self.editor_area.active_editor_mut() {
                        active_editor.jump_to_position_and_unfold(position);
                        if let Some(file_diags) = self.problems_panel.files.get(&uri) {
                            active_editor.set_diagnostics(file_diags.clone());
                        }
                    }
                    self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                    self.focused_region = FocusedRegion::Editor;
                    self.secondary_sidebar_focused = false;
                    self.last_action = Some(WorkbenchAction::JumpToDiagnostic {
                        uri,
                        line: position.line,
                        column: position.column,
                    });
                }
                other => {
                    // Leave non-jump actions (RequestQuickFix, CopyMessage, CopyAll) for
                    // `WorkbenchWindow` which has LSP and clipboard access.
                    self.problems_panel.last_action = Some(other);
                }
            }
        }
    }

    fn process_debug_sidebar_action(&mut self) {
        if let Some(act) = self.debug_sidebar.last_action.take() {
            match &act {
                DebugViewAction::SelectFrame {
                    path: Some(p),
                    line,
                    ..
                } => {
                    let path_buf = PathBuf::from(p);
                    let title = path_buf
                        .file_name()
                        .map_or("untitled", |n| n.to_str().unwrap_or(""));
                    self.open_path_in_editor(p, title, &path_buf, true);
                    if let Some(active_editor) = self.editor_area.active_editor_mut() {
                        active_editor.set_primary_position(rustcode_editor::Position::new(
                            (*line as usize).saturating_sub(1),
                            0,
                        ));
                        active_editor.set_execution_line(Some(*line as usize));
                        if let Some(bps) = self.debug_sidebar.session.breakpoints.get(p) {
                            for bp in bps {
                                active_editor.add_breakpoint(bp.line as usize);
                            }
                        }
                    }
                    self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                }
                DebugViewAction::SelectFrame { path: None, .. } => {}
                DebugViewAction::JumpToBreakpoint { path, line } => {
                    let path_buf = PathBuf::from(path);
                    let title = path_buf
                        .file_name()
                        .map_or("untitled", |n| n.to_str().unwrap_or(""));
                    self.open_path_in_editor(path, title, &path_buf, true);
                    if let Some(active_editor) = self.editor_area.active_editor_mut() {
                        active_editor.set_primary_position(rustcode_editor::Position::new(
                            (*line as usize).saturating_sub(1),
                            0,
                        ));
                        if let Some(bps) = self.debug_sidebar.session.breakpoints.get(path) {
                            for bp in bps {
                                active_editor.add_breakpoint(bp.line as usize);
                            }
                        }
                    }
                    self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                }
                _ => {}
            }
            self.last_action = Some(WorkbenchAction::DebugAction(act));
        }
    }

    /// Route an input event to any view placed in Primary Sidebar, Secondary Sidebar, or Panel.
    fn handle_placed_view_event(
        &mut self,
        view_id: &str,
        event: &InputEvent,
        rect: Rect,
        fallback_to_explorer: bool,
    ) -> EventResult {
        let norm = ViewPlacementRegistry::normalize_view_id(view_id);
        match norm {
            "explorer" => {
                let started = std::time::Instant::now();
                let res = self.explorer.handle_event(event, rect);
                crate::window::report_slow("explorer tree event", started);
                self.process_explorer_action();
                if matches!(event, InputEvent::MouseDown(m) if m.is_double_click()) {
                    self.keep_selected_explorer_file_open();
                }
                res
            }
            "scm" => {
                let res = self.scm_view.handle_event(event, rect);
                if let Some(anchor) = self.scm_view.commit_menu_request.take() {
                    self.open_scm_commit_menu(anchor);
                }
                self.sync_scm_status_bar();
                if let Some(scm_act) = self.scm_view.last_action.take() {
                    if let ScmAction::OpenDiff {
                        path,
                        title,
                        original,
                        modified,
                    } = &scm_act
                    {
                        let norm_path = path.to_string_lossy().replace('\\', "/");
                        let path_str = if title.ends_with("(Index)") {
                            format!("diff://staged/{norm_path}")
                        } else {
                            format!("diff://{norm_path}")
                        };
                        self.editor_area
                            .open_diff(&path_str, title, original, modified);
                        self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                        self.last_action = Some(WorkbenchAction::OpenDiff {
                            path: path.clone(),
                            title: title.clone(),
                            original: original.clone(),
                            modified: modified.clone(),
                        });
                    } else {
                        self.last_action = Some(WorkbenchAction::ScmAction(scm_act));
                    }
                }
                res
            }
            "debug" => {
                let res = self.debug_sidebar.handle_event(event, rect);
                self.process_debug_sidebar_action();
                res
            }
            "search" => {
                let res = self.search_view.handle_event(event, rect);
                self.process_search_action();
                res
            }
            "extensions" => {
                let res = self.extensions_view.handle_event(event, rect);
                self.process_extensions_action();
                res
            }
            "testing" => {
                let res = self.testing_view.handle_event(event, rect);
                self.process_testing_action();
                res
            }
            "hierarchy" => {
                let res = self.hierarchy_view.handle_event(event, rect);
                if let Some(act) = self.hierarchy_view.last_action.take() {
                    self.last_action = Some(WorkbenchAction::HierarchyAction(act));
                }
                res
            }
            "remote" => {
                let res = self.remote_explorer.handle_event(event, rect);
                if let Some(act) = self.remote_explorer.take_last_action() {
                    self.last_action = Some(WorkbenchAction::RemoteViewAction(act));
                }
                res
            }
            "problems" => {
                let res = self.problems_panel.handle_event(event, rect);
                self.process_problems_action();
                res
            }
            "debug_console" => {
                let res = self.debug_console.handle_event(event, rect);
                if let Some(act) = self.debug_console.last_action.take() {
                    self.last_action = Some(WorkbenchAction::DebugAction(act));
                }
                res
            }
            "terminal" => {
                let res = self.terminal_panel.handle_event(event, rect);
                if let Some(act) = self.terminal_panel.last_action.take() {
                    self.last_action = Some(WorkbenchAction::TerminalAction(act));
                }
                res
            }
            "output" => {
                let res = self.output_panel.handle_event(event, rect);
                if let Some(act) = self.output_panel.last_action.take() {
                    self.last_action = Some(WorkbenchAction::OutputAction(act));
                }
                res
            }
            "ports" => {
                let res = self.ports_view.handle_event(event, rect);
                if let Some(act) = self.ports_view.take_last_action() {
                    self.last_action = Some(WorkbenchAction::RemoteViewAction(act));
                }
                res
            }
            "test_results" => self.testing_view.handle_results_panel_event(event, rect),
            "outline" => {
                if let InputEvent::MouseDown(mouse) = event {
                    if rect.contains(mouse.position) {
                        let rel_y = mouse.position.y - (rect.min_y() + 4.0);
                        if rel_y >= 0.0 {
                            let idx = (rel_y / 22.0).floor() as usize;
                            let syms = self.secondary_sidebar_outline_items();
                            if let Some((_, line)) = syms.get(idx) {
                                if let Some(ed) = self.editor_area.active_editor_mut() {
                                    ed.jump_to_position_and_unfold(rustcode_editor::Position::new(
                                        *line as usize,
                                        0,
                                    ));
                                }
                                self.focused_region = FocusedRegion::Editor;
                                self.secondary_sidebar_focused = false;
                            }
                        }
                        return EventResult::Consumed;
                    }
                }
                EventResult::Ignored
            }
            "timeline" => {
                if let InputEvent::MouseDown(mouse) = event {
                    if rect.contains(mouse.position) {
                        let rel_y = mouse.position.y - (rect.min_y() + 4.0);
                        if rel_y >= 0.0 {
                            let idx = (rel_y / 22.0).floor() as usize;
                            let local_len = self.explorer.timeline.local_history.len();
                            if idx < local_len {
                                if let Some(entry) =
                                    self.explorer.timeline.local_history.get(idx).cloned()
                                {
                                    self.explorer.last_extended_action = Some(
                                        crate::explorer::ExplorerExtendedAction::LocalHistoryOpenDiff {
                                            file_path: entry.file_path.clone(),
                                            entry,
                                        },
                                    );
                                }
                            } else if let (Some(fp), Some(commit)) = (
                                self.explorer.timeline.file_path.clone(),
                                self.explorer
                                    .timeline
                                    .commits
                                    .get(idx - local_len)
                                    .cloned(),
                            ) {
                                self.last_action = Some(WorkbenchAction::ExplorerAction(
                                    ExplorerAction::SelectTimelineCommit {
                                        file_path: fp,
                                        commit,
                                    },
                                ));
                            }
                        }
                        return EventResult::Consumed;
                    }
                }
                EventResult::Ignored
            }
            _ => {
                if let Some(wv_ed) = self.sidebar_webview_editors.get_mut(view_id) {
                    wv_ed.handle_event(event, rect)
                } else if fallback_to_explorer {
                    let res = self.explorer.handle_event(event, rect);
                    self.process_explorer_action();
                    res
                } else {
                    EventResult::Ignored
                }
            }
        }
    }

    fn secondary_sidebar_rects(&self, sec_rect: Rect) -> (Rect, Rect, Rect, Rect) {
        let hdr_h = self.part_header_height().min(sec_rect.height());
        let tab_outline = Rect::from_xywh(sec_rect.min_x() + 6.0, sec_rect.min_y(), 66.0, hdr_h);
        let tab_hierarchy = Rect::from_xywh(sec_rect.min_x() + 74.0, sec_rect.min_y(), 78.0, hdr_h);
        let close_rect = Rect::from_xywh(
            (sec_rect.max_x() - 24.0).max(sec_rect.min_x()),
            sec_rect.min_y(),
            24.0_f32.min(sec_rect.width()),
            hdr_h,
        );
        let content_rect = Rect::from_xywh(
            sec_rect.min_x(),
            sec_rect.min_y() + hdr_h,
            sec_rect.width(),
            (sec_rect.height() - hdr_h).max(0.0),
        );
        (tab_outline, tab_hierarchy, close_rect, content_rect)
    }

    /// Return whether the active editor tab in `group_id` is backed by a Phase 5/6 custom tab
    /// (`SearchEditorView`, `DisassemblyView`, or `MemoryHexView`).
    fn active_special_tab_uri(&self, group_id: usize) -> Option<String> {
        let uri = self
            .editor_area
            .model
            .group_by_id(group_id)
            .and_then(|g| g.active_tab())
            .map(|t| t.uri.clone())?;
        if self.search_editors.contains_key(&uri)
            || self.disassembly_views.contains_key(&uri)
            || self.memory_views.contains_key(&uri)
            || self.simple_browsers.contains_key(&uri)
            || self.pdf_previews.contains_key(&uri)
            || terminal_id_from_editor_uri(&uri).is_some()
        {
            Some(uri)
        } else {
            None
        }
    }

    /// Route an event to a Phase 5/6 custom tab view if the active tab in the target group is one.
    fn try_route_special_editor_tab(
        &mut self,
        event: &InputEvent,
        eff_editor_rect: Rect,
    ) -> Option<EventResult> {
        let group_rects = self.editor_area.model.compute_group_rects(eff_editor_rect);
        let target_gid = match event {
            InputEvent::MouseDown(m) => self
                .editor_area
                .group_id_at_point(eff_editor_rect, m.position)
                .unwrap_or_else(|| self.editor_area.model.active_group_id()),
            InputEvent::ScrollWheel(s) => self
                .editor_area
                .group_id_at_point(eff_editor_rect, s.position)
                .unwrap_or_else(|| self.editor_area.model.active_group_id()),
            InputEvent::MouseMove(m) => self
                .editor_area
                .group_id_at_point(eff_editor_rect, m.position)
                .unwrap_or_else(|| self.editor_area.model.active_group_id()),
            _ => self.editor_area.model.active_group_id(),
        };
        let uri = self.active_special_tab_uri(target_gid)?;
        let group_rect = group_rects
            .iter()
            .find(|(gid, _)| *gid == target_gid)
            .map(|(_, r)| *r)
            .unwrap_or(eff_editor_rect);
        let content_rect = self
            .editor_area
            .content_rect_for_group(target_gid, group_rect);
        match event {
            InputEvent::MouseDown(m) if !content_rect.contains(m.position) => return None,
            InputEvent::ScrollWheel(s) if !content_rect.contains(s.position) => return None,
            InputEvent::MouseMove(m) if !content_rect.contains(m.position) => return None,
            _ => {}
        }
        if let Some(se) = self.search_editors.get_mut(&uri) {
            return Some(se.handle_event(event, content_rect));
        }
        if let Some(dv) = self.disassembly_views.get_mut(&uri) {
            return Some(dv.handle_event(event, content_rect));
        }
        if let Some(mv) = self.memory_views.get_mut(&uri) {
            return Some(mv.handle_event(event, content_rect));
        }
        if let Some(sb) = self.simple_browsers.get_mut(&uri) {
            return Some(sb.handle_event(event, content_rect));
        }
        if let Some(pdf) = self.pdf_previews.get_mut(&uri) {
            return Some(pdf.handle_event(event, content_rect));
        }
        if let Some(term_id) = terminal_id_from_editor_uri(&uri).map(str::to_string) {
            return Some(
                self.terminal_panel
                    .handle_editor_terminal_event(&term_id, event, content_rect),
            );
        }
        None
    }

    fn compute_inline_peek_rect(eff_editor_rect: Rect) -> Rect {
        let margin = 20.0f32.min(eff_editor_rect.width() * 0.08);
        let w = (eff_editor_rect.width() - margin * 2.0)
            .max(200.0)
            .min(eff_editor_rect.width());
        let h = (eff_editor_rect.height() * 0.48)
            .clamp(160.0, 360.0)
            .min(eff_editor_rect.height());
        let x = eff_editor_rect.min_x() + ((eff_editor_rect.width() - w) * 0.5).max(0.0);
        let y = eff_editor_rect.min_y()
            + ((eff_editor_rect.height() - h) * 0.35)
                .max(36.0)
                .min((eff_editor_rect.height() - h).max(0.0));
        Rect::from_xywh(x, y, w, h)
    }

    /// The explorer's `...` menu: which of its sections are shown.
    pub fn open_explorer_view_menu(&mut self, pos: Point) {
        let item = |label: &str, command: &str, checked: bool| MenuDisplayEntry::Item {
            command: command.to_string(),
            label: format!("{}{label}", if checked { "\u{2713} " } else { "    " }),
            shortcut: None,
        };
        let entries = vec![
            item(
                "Open Editors",
                "explorer.view.toggleOpenEditors",
                self.explorer.show_open_editors,
            ),
            item(
                "Folders",
                "explorer.view.toggleFolders",
                self.explorer.show_folders,
            ),
            item(
                "Timeline",
                "explorer.view.toggleTimeline",
                self.explorer.show_timeline,
            ),
        ];
        self.context_menu.open("explorer/title", pos, entries, None);
    }

    /// The menu under the arrow beside the Commit button, with the other kinds of commit
    /// VS Code offers there and in its `...` > Commit menu.
    pub fn open_scm_commit_menu(&mut self, pos: Point) {
        let item = |label: &str, command: &str| MenuDisplayEntry::Item {
            command: command.to_string(),
            label: label.to_string(),
            shortcut: None,
        };
        let entries = vec![
            item("Commit", "git.commit"),
            item("Commit (Amend)", "git.commitAmend"),
            item("Commit Staged (Signed Off)", "git.commitStagedSigned"),
            item("Commit (No Verify)", "git.commitNoVerify"),
            MenuDisplayEntry::Separator,
            item("Undo Last Commit", "git.undoCommit"),
        ];
        self.context_menu.open("scm/commit", pos, entries, None);
    }

    /// The `...` menu of the editor title.
    pub fn open_editor_title_menu(&mut self, pos: Point) {
        let item = |label: &str, command: &str| MenuDisplayEntry::Item {
            command: command.to_string(),
            label: label.to_string(),
            shortcut: None,
        };
        let preview = if self.editor_area.preview_enabled {
            "\u{2713} Enable Preview Editors"
        } else {
            "    Enable Preview Editors"
        };
        let entries = vec![
            item(
                "Show Opened Editors",
                "workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup",
            ),
            MenuDisplayEntry::Separator,
            item("Close All", "workbench.action.closeAllEditors"),
            item("Close Saved", "workbench.action.closeUnmodifiedEditors"),
            MenuDisplayEntry::Separator,
            item(preview, "workbench.action.toggleEnablePreview"),
            MenuDisplayEntry::Separator,
            item("Configure Editors", "workbench.action.configureEditors"),
        ];
        self.context_menu.open("editor/title", pos, entries, None);
    }

    fn scoped_menu_context(&self) -> ContextKeyService {
        self.cached_context_keys
            .as_ref()
            .map(ContextKeyService::create_scoped)
            .unwrap_or_default()
    }

    fn is_plain_filesystem_path(uri: &str) -> bool {
        if uri.is_empty() || uri.contains("://") {
            return false;
        }
        match uri.find(':') {
            None => true,
            Some(1) => uri.as_bytes()[0].is_ascii_alphabetic(),
            Some(_) => false,
        }
    }

    fn tab_context_target(
        &self,
        group_id: usize,
        tab_index: usize,
        tab: &EditorTab,
    ) -> TabContextTarget {
        let path = if rustcode_platform::is_file_uri(&tab.uri)
            || Self::is_plain_filesystem_path(&tab.uri)
        {
            Some(rustcode_platform::file_uri_to_path(&tab.uri))
        } else {
            self.editor_area
                .editor_for_group(group_id, &tab.uri)
                .and_then(|e| e.document.as_ref())
                .and_then(|d| d.read().path.clone())
        };
        TabContextTarget {
            group_id,
            tab_index,
            uri: tab.uri.clone(),
            path,
            is_pinned: tab.is_pinned,
            is_preview: tab.is_preview,
        }
    }

    fn is_on_tab_bar_chrome(
        &self,
        group_id: usize,
        group_rect: Rect,
        _ui_font: &FontMetrics,
        pos: Point,
    ) -> bool {
        const TITLE_ACTIONS_W: f32 = 58.0;
        const LOCK_BADGE_W: f32 = 22.0;
        let tab_row_height = self.editor_area.tab_row_height;
        let Some(group) = self.editor_area.model.group_by_id(group_id) else {
            return false;
        };
        if group.tabs.is_empty() {
            return false;
        }
        if self
            .editor_area
            .lock_badge_rect_for_group(group_id, group_rect)
            .is_some_and(|r| r.contains(pos))
        {
            return true;
        }
        let reserved_w = if group.is_locked {
            TITLE_ACTIONS_W + LOCK_BADGE_W
        } else {
            TITLE_ACTIONS_W
        };
        let strip_max_x = (group_rect.max_x() - reserved_w).max(group_rect.min_x());
        if !self.editor_area.wrap_tabs {
            return pos.x >= strip_max_x;
        }
        pos.y < group_rect.min_y() + tab_row_height && pos.x >= strip_max_x
    }

    /// Hit-test the visible editor tab under `pos` across all rendered editor groups using the
    /// effective UI font metrics without modifying the active tab or group selection. Excludes
    /// title action buttons, lock badge, overflow scroll buttons, and clipped tab overflow.
    pub fn hit_test_tab_at(&self, editor_rect: Rect, pos: Point) -> Option<TabContextTarget> {
        if !editor_rect.is_finite_positive() || !editor_rect.contains(pos) {
            return None;
        }
        let ui_font = self.effective_ui_font_metrics(&self.last_editor_font.read());
        let (group_id, group_rect) = self
            .editor_area
            .model
            .compute_group_rects(editor_rect)
            .into_iter()
            .find(|(_, rect)| rect.contains(pos))?;
        let tab_bar_h = self
            .editor_area
            .tab_bar_height_for_group(group_id, group_rect.width(), &ui_font);
        if pos.y >= group_rect.min_y() + tab_bar_h {
            return None;
        }
        if self.is_on_tab_bar_chrome(group_id, group_rect, &ui_font, pos) {
            return None;
        }
        let tab_index = self
            .editor_area
            .tab_rects_for_group(group_id, group_rect, &ui_font)
            .into_iter()
            .find(|(_, rect, _)| rect.contains(pos))
            .map(|(idx, _, _)| idx)?;
        let tab = self
            .editor_area
            .model
            .group_by_id(group_id)?
            .tabs
            .get(tab_index)?;
        Some(self.tab_context_target(group_id, tab_index, tab))
    }

    fn open_explorer_context_menu_at(&mut self, container_rect: Rect, pos: Point) {
        let path = self.explorer.entry_path_at_point(container_rect, pos);
        if let Some(p) = &path {
            self.explorer.model.selected_path = Some(p.clone());
        }
        self.open_context_menu_at(MenuLocation::ExplorerContext, pos, path);
    }

    fn open_scm_context_menu_at(&mut self, pos: Point) {
        let Some(hit) = self.scm_view.set_context_target_at(pos) else {
            return;
        };
        let ctx = self.scoped_menu_context();
        match hit {
            ScmContextHit::Resource(row) => {
                ctx.set_string("scmResourceGroup", row.group);
                let abs_path = self.scm_view.resolve_entry_path(&row.path);
                let entries = self
                    .context_menu_registry
                    .resolve(MenuLocation::ScmResourceStateContext.as_id(), &ctx);
                self.context_menu.open(
                    MenuLocation::ScmResourceStateContext.as_id(),
                    pos,
                    entries,
                    Some(abs_path),
                );
                self.context_menu
                    .set_context_scm_group(Some(row.group.to_string()));
            }
            ScmContextHit::Group { group } => {
                ctx.set_string("scmResourceGroup", group);
                let entries = self
                    .context_menu_registry
                    .resolve(MenuLocation::ScmResourceGroupContext.as_id(), &ctx);
                self.context_menu.open(
                    MenuLocation::ScmResourceGroupContext.as_id(),
                    pos,
                    entries,
                    None,
                );
                self.context_menu
                    .set_context_scm_group(Some(group.to_string()));
            }
            ScmContextHit::Folder { dir, group } => {
                ctx.set_string("scmResourceGroup", group);
                let abs_dir = self.scm_view.resolve_entry_path(&dir);
                let entries = self
                    .context_menu_registry
                    .resolve(MenuLocation::ScmResourceFolderContext.as_id(), &ctx);
                self.context_menu.open(
                    MenuLocation::ScmResourceFolderContext.as_id(),
                    pos,
                    entries,
                    Some(abs_dir),
                );
                self.context_menu
                    .set_context_scm_group(Some(group.to_string()));
            }
        }
    }

    fn open_tab_context_menu_at(&mut self, eff_editor_rect: Rect, pos: Point) {
        self.scm_view.clear_context_target();
        let ui_font = self.effective_ui_font_metrics(&self.last_editor_font.read());
        let Some((gid, group_rect)) = self
            .editor_area
            .model
            .compute_group_rects(eff_editor_rect)
            .into_iter()
            .find(|(_, rect)| rect.contains(pos))
        else {
            return;
        };
        if self.is_on_tab_bar_chrome(gid, group_rect, &ui_font, pos) {
            return;
        }
        let target = self.hit_test_tab_at(eff_editor_rect, pos).or_else(|| {
            let group = self.editor_area.model.group_by_id(gid)?;
            let tab_index = group.active_tab_index?;
            let tab = group.tabs.get(tab_index)?;
            Some(self.tab_context_target(gid, tab_index, tab))
        });
        let Some(target) = target else {
            return;
        };
        let ctx = self.scoped_menu_context();
        ctx.set_bool("activeEditorIsPinned", target.is_pinned);
        ctx.set_bool("activeEditorIsPreview", target.is_preview);
        let entries = self
            .context_menu_registry
            .resolve(MenuLocation::EditorTitleContext.as_id(), &ctx);
        let context_path = target.path.clone();
        self.context_menu.open(
            MenuLocation::EditorTitleContext.as_id(),
            pos,
            entries,
            context_path,
        );
        self.context_menu.set_context_tab(Some(target));
    }

    fn clear_editor_tab_hover(&mut self, eff_editor_rect: Rect) -> EventResult {
        if self.editor_area.is_minimap_or_sash_dragging()
            || self.editor_area.active_tab_drag.is_some()
            || self.editor_area.active_sash_drag.is_some()
        {
            return EventResult::Ignored;
        }
        let outside = Point::new(eff_editor_rect.min_x() - 10.0, eff_editor_rect.min_y() - 10.0);
        self.editor_area.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent { position: outside }),
            eff_editor_rect,
        )
    }

    fn open_context_menu_at(&mut self, location: MenuLocation, pos: Point, context_path: Option<PathBuf>) {
        self.scm_view.clear_context_target();
        let ctx = self.scoped_menu_context();
        if let Some(p) = &context_path {
            let is_root = self.explorer.model.is_root_path(p)
                || self
                    .workspace
                    .folders()
                    .iter()
                    .any(|f| rustcode_platform::paths_equivalent(&f.path, p));
            ctx.set_bool("explorerResourceSelected", true);
            ctx.set_bool("explorerResourceIsFolder", p.is_dir());
            ctx.set_bool("explorerResourceIsRoot", is_root);
        } else {
            ctx.set_bool("explorerResourceSelected", false);
            ctx.set_bool("explorerResourceIsFolder", false);
            ctx.set_bool("explorerResourceIsRoot", false);
        }
        ctx.set_bool("filesExplorerCanPaste", self.explorer.can_paste());
        ctx.set_bool(
            "resourceSelectedForCompare",
            self.explorer.compare_source.is_some(),
        );
        let entries = self.context_menu_registry.resolve(location.as_id(), &ctx);
        self.context_menu.open(location.as_id(), pos, entries, context_path);
    }

    pub fn compute_regions(&self, bounds: Rect) -> WorkbenchRegions {
        if !bounds.is_finite_positive() {
            let zero = Rect::zero();
            return WorkbenchRegions {
                title_bar: zero,
                trust_banner: zero,
                activity_bar: zero,
                sidebar: zero,
                secondary_sidebar: zero,
                editor_area: zero,
                panel: zero,
                status_bar: zero,
                command_palette: zero,
            };
        }
        let sanitize = |r: Rect| -> Rect {
            if r.is_finite() {
                r
            } else {
                Rect::zero()
            }
        };

        let g = self
            .layout
            .compute_regions_with_banner(bounds, self.active_banner_height());
        let use_centered = self.layout.centered_layout.enabled
            && (!self.layout.centered_layout.auto_resize
                || self.editor_area.model.groups.len() <= 1);
        let editor_area = if use_centered {
            g.centered_editor_area
        } else {
            g.editor_area
        };

        let pal_w = (600.0f32).min((bounds.width() - 40.0).max(0.0));
        let pal_h = (320.0f32).min((bounds.height() - 80.0).max(0.0));
        let command_palette = sanitize(Rect::from_xywh(
            bounds.min_x() + (bounds.width() - pal_w) / 2.0,
            bounds.min_y() + 40.0,
            pal_w,
            pal_h,
        ));

        WorkbenchRegions {
            title_bar: sanitize(g.title_bar),
            trust_banner: sanitize(g.banner),
            activity_bar: sanitize(g.activity_bar),
            sidebar: sanitize(g.primary_sidebar_content),
            secondary_sidebar: sanitize(g.secondary_sidebar),
            editor_area: sanitize(editor_area),
            panel: sanitize(g.panel),
            status_bar: sanitize(g.status_bar),
            command_palette,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn populate_accessible_editor_group(
        &self,
        parent: &mut AccessibleNode,
        group_id: usize,
        group_rect: Rect,
        font: &FontMetrics,
        is_active_group: bool,
        editor_focused: bool,
        legacy_ids: bool,
    ) {
        let Some(group) = self.editor_area.model.group_by_id(group_id) else {
            return;
        };
        let tab_bar_h = self.editor_area.tab_row_height;
        let tab_bar_rect = Rect::from_xywh(
            group_rect.min_x(),
            group_rect.min_y(),
            group_rect.width(),
            tab_bar_h,
        );
        let tabs_id = if legacy_ids {
            "workbench.editorArea.tabs".to_string()
        } else {
            format!("workbench.editorArea.group.{}.tabs", group_id)
        };
        let mut tab_list =
            AccessibleNode::new(tabs_id, AccessibleRole::TabList, "Open Editors", tab_bar_rect);

        let mut cur_x = group_rect.min_x();
        for (idx, tab) in group.tabs.iter().enumerate() {
            let tab_w = (font.text_width(&tab.title) + 40.0).clamp(80.0, 220.0);
            let tab_rect = Rect::from_xywh(cur_x, group_rect.min_y(), tab_w, tab_bar_h);
            if !tab_rect.is_finite() {
                break;
            }
            let tab_id = if legacy_ids {
                format!("editor.tab.{}", idx)
            } else {
                format!("editor.group.{}.tab.{}", group_id, idx)
            };
            tab_list.add_child(
                AccessibleNode::new(tab_id, AccessibleRole::Tab, tab.title.clone(), tab_rect)
                    .with_selected(group.active_tab_index == Some(idx))
                    .with_action("select"),
            );
            cur_x += tab_w;
        }
        parent.add_child(tab_list);

        if let Some(bc_rect) = self
            .editor_area
            .breadcrumbs_rect_for_group(group_id, group_rect)
        {
            let bc_bar = self
                .editor_area
                .group_breadcrumbs
                .get(&group_id)
                .unwrap_or(&self.editor_area.breadcrumbs);
            let bc_id = if legacy_ids {
                "workbench.editorArea.breadcrumbs".to_string()
            } else {
                format!("workbench.editorArea.group.{}.breadcrumbs", group_id)
            };
            let mut bc_node =
                AccessibleNode::new(bc_id, AccessibleRole::Breadcrumb, "Breadcrumbs", bc_rect);
            let item_rects = bc_bar.compute_item_rects(bc_rect, font);
            for (idx, item_rect) in item_rects {
                if let Some(item) = bc_bar.items.get(idx) {
                    let item_id = if legacy_ids {
                        format!("breadcrumbs.item.{}", idx)
                    } else {
                        format!("breadcrumbs.group.{}.item.{}", group_id, idx)
                    };
                    bc_node.add_child(
                        AccessibleNode::new(
                            item_id,
                            AccessibleRole::BreadcrumbItem,
                            item.label.clone(),
                            item_rect,
                        )
                        .with_selected(bc_bar.selected_index == Some(idx))
                        .with_action("select"),
                    );
                }
            }
            parent.add_child(bc_node);
        }

        let content_rect = self
            .editor_area
            .content_rect_for_group(group_id, group_rect);
        let pane_focused = editor_focused && is_active_group;
        let first_content_child = parent.children.len();

        if let Some(tab) = group.active_tab() {
            if let Some(diff_view) = self.editor_area.diff_editors.get(&tab.uri) {
                parent.add_child(
                    AccessibleNode::new(
                        format!("workbench.editor.diff.{}", tab.uri),
                        AccessibleRole::TextEditor,
                        diff_view.title.clone(),
                        content_rect,
                    )
                    .with_read_only(true)
                    .with_focused(pane_focused),
                );
            } else if let Some(webview) = self.editor_area.webview_for_group(group_id, &tab.uri) {
                let mut wv_node = AccessibleNode::new(
                    format!("workbench.editor.webview.{}", tab.uri),
                    AccessibleRole::Panel,
                    webview.title.clone(),
                    content_rect,
                )
                .with_focused(pane_focused);
                for (idx, node) in webview.nodes.iter().enumerate() {
                    match &node.kind {
                        WebviewElementKind::Button { label, .. } => {
                            wv_node.add_child(AccessibleNode::new(
                                format!("webview.btn.{}", idx),
                                AccessibleRole::Button,
                                label.clone(),
                                content_rect,
                            ));
                        }
                        WebviewElementKind::Heading1(t)
                        | WebviewElementKind::Heading2(t)
                        | WebviewElementKind::Heading3(t)
                        | WebviewElementKind::Paragraph(t) => {
                            wv_node.add_child(AccessibleNode::new(
                                format!("webview.text.{}", idx),
                                AccessibleRole::StaticText,
                                t.clone(),
                                content_rect,
                            ));
                        }
                        _ => {}
                    }
                }
                parent.add_child(wv_node);
            } else if let Some(settings_view) = self.editor_area.settings_views.get(&tab.uri) {
                let search_focused = pane_focused && settings_view.focus == SettingsFocus::Search;
                let mut settings_node = AccessibleNode::new(
                    "workbench.editor.settings",
                    AccessibleRole::Panel,
                    "Settings",
                    content_rect,
                )
                .with_focused(pane_focused && !search_focused);

                settings_node.add_child(
                    AccessibleNode::new(
                        "settings.search",
                        AccessibleRole::TextInput,
                        "Search Settings",
                        Rect::from_xywh(
                            content_rect.min_x() + 16.0,
                            content_rect.min_y() + 12.0,
                            (content_rect.width() - 32.0).max(0.0),
                            28.0,
                        ),
                    )
                    .with_value(settings_view.state.search_query.clone())
                    .with_focused(search_focused)
                    .with_action("input"),
                );

                let mut list_node = AccessibleNode::new(
                    "settings.items",
                    AccessibleRole::List,
                    "Settings Items",
                    Rect::from_xywh(
                        content_rect.min_x(),
                        content_rect.min_y() + 48.0,
                        content_rect.width(),
                        (content_rect.height() - 48.0).max(0.0),
                    ),
                );
                for (idx, item) in settings_view.state.get_filtered().into_iter().enumerate() {
                    list_node.add_child(
                        AccessibleNode::new(
                            format!("settings.item.{}", item.key),
                            AccessibleRole::ListItem,
                            item.title.clone(),
                            Rect::from_xywh(
                                content_rect.min_x() + 160.0,
                                content_rect.min_y() + 48.0 + idx as f32 * 56.0,
                                (content_rect.width() - 176.0).max(0.0),
                                52.0,
                            ),
                        )
                        .with_value(item.current_value.to_string()),
                    );
                }
                settings_node.add_child(list_node);
                parent.add_child(settings_node);
            } else if let Some(notebook) = self.editor_area.notebooks.get(&tab.uri) {
                let mut nb_node = AccessibleNode::new(
                    format!("workbench.editor.notebook.{}", tab.uri),
                    AccessibleRole::Panel,
                    tab.title.clone(),
                    content_rect,
                )
                .with_focused(pane_focused);
                nb_node.add_child(AccessibleNode::new(
                    "notebook.toolbar",
                    AccessibleRole::Toolbar,
                    "Notebook Toolbar",
                    Rect::from_xywh(
                        content_rect.min_x(),
                        content_rect.min_y(),
                        content_rect.width(),
                        32.0,
                    ),
                ));
                let mut cells_list = AccessibleNode::new(
                    "notebook.cells",
                    AccessibleRole::List,
                    "Notebook Cells",
                    Rect::from_xywh(
                        content_rect.min_x(),
                        content_rect.min_y() + 32.0,
                        content_rect.width(),
                        (content_rect.height() - 32.0).max(0.0),
                    ),
                );
                for (idx, cell) in notebook.document.cells.iter().enumerate() {
                    cells_list.add_child(
                        AccessibleNode::new(
                            format!("notebook.cell.{}", idx),
                            AccessibleRole::ListItem,
                            format!("Cell {} ({:?})", idx + 1, cell.kind),
                            Rect::from_xywh(
                                content_rect.min_x() + 12.0,
                                content_rect.min_y() + 40.0 + idx as f32 * 64.0,
                                (content_rect.width() - 24.0).max(0.0),
                                60.0,
                            ),
                        )
                        .with_value(cell.source.clone())
                        .with_selected(notebook.active_cell_index == Some(idx)),
                    );
                }
                nb_node.add_child(cells_list);
                parent.add_child(nb_node);
            } else if let Some(editor) = self.editor_area.editor_for_group(group_id, &tab.uri) {
                let mut ed_node = editor.accessibility_node(
                    &format!("workbench.editor.text.{}", tab.uri),
                    content_rect,
                    font,
                );
                ed_node.state.focused = pane_focused && editor.is_focused;
                parent.add_child(ed_node);
            } else {
                let empty_id = if legacy_ids {
                    "workbench.editor.empty".to_string()
                } else {
                    format!("workbench.editor.group.{}.empty", group_id)
                };
                parent.add_child(
                    AccessibleNode::new(
                        empty_id,
                        AccessibleRole::StaticText,
                        "No Active Editor",
                        content_rect,
                    )
                    .with_focused(pane_focused),
                );
            }
        } else {
            let empty_id = if legacy_ids {
                "workbench.editor.empty".to_string()
            } else {
                format!("workbench.editor.group.{}.empty", group_id)
            };
            parent.add_child(
                AccessibleNode::new(
                    empty_id,
                    AccessibleRole::StaticText,
                    "No Active Editor",
                    content_rect,
                )
                .with_focused(pane_focused),
            );
        }

        // The same file can be shown in several groups. Keep the active group's ids as they
        // are and scope the other groups' copies by group, so no two nodes share an id.
        let shown_elsewhere = group.active_tab().is_some_and(|tab| {
            self.editor_area.model.groups.iter().any(|g| {
                g.id != group_id && g.active_tab().is_some_and(|t| t.uri == tab.uri)
            })
        });
        if !legacy_ids && !is_active_group && shown_elsewhere {
            let scope = format!("workbench.editorGroup.{group_id}/");
            for child in &mut parent.children[first_content_child..] {
                scope_accessible_ids(child, &scope);
            }
        }
    }

    pub fn accessibility_tree(&self, bounds: Rect, font: &FontMetrics) -> AccessibilityTree {
        let safe_bounds = if bounds.is_finite() {
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), bounds.height())
        } else {
            Rect::zero()
        };
        let fallback_font = FontMetrics::default_monospace();
        let font = if font.is_finite() {
            font
        } else {
            &fallback_font
        };
        let regions = self.compute_regions(safe_bounds);
        let mut root = AccessibleNode::new(
            "workbench.window",
            AccessibleRole::Window,
            "RustCode Workbench",
            safe_bounds,
        );

        // 1. Activity bar
        if self.layout.is_activity_bar_effectively_visible() {
            let act_focused = self.focused_region == FocusedRegion::ActivityBar;
            let mut act_node = AccessibleNode::new(
                "workbench.activityBar",
                AccessibleRole::Toolbar,
                "Activity Bar",
                regions.activity_bar,
            )
            .with_focused(act_focused);
            let slots = self.activity_bar.item_rects(regions.activity_bar);
            for (idx, item) in self.activity_bar.model.items.iter().enumerate() {
                // Items without a slot of their own are in the bar's "Additional Views" menu.
                let slot_rect = slots
                    .iter()
                    .find(|(slot_idx, _)| *slot_idx == idx)
                    .map_or(regions.activity_bar, |(_, rect)| *rect);
                let mut btn = AccessibleNode::new(
                    format!("activityBar.{}", item.id),
                    AccessibleRole::Button,
                    self.activity_bar.localized_title(item),
                    slot_rect,
                )
                .with_selected(idx == self.activity_bar.model.active_item_index)
                .with_action("activate");
                if let Some(badge) = &item.badge {
                    btn = btn.with_description(badge.to_string());
                }
                act_node.add_child(btn);
            }
            root.add_child(act_node);
        }

        // 2. Primary sidebar
        if self.layout.sidebar_visible {
            let sidebar_focused = self.focused_region == FocusedRegion::Sidebar;
            let view_id = self.layout.active_sidebar_view.as_str();
            let (sidebar_title, children, child_has_focus) =
                if view_id == "scm" || view_id == "workbench.view.scm" {
                    let mut list = Vec::new();
                    let input_focused = match self.scm_view.repo_state() {
                        ScmRepoState::Repository => {
                            let focused = sidebar_focused && self.scm_view.commit_input_focused;
                            let input_rect = Rect::from_xywh(
                                regions.sidebar.min_x() + 10.0,
                                regions.sidebar.min_y() + 44.0,
                                (regions.sidebar.width() - 20.0).max(0.0),
                                32.0,
                            );
                            list.push(
                                AccessibleNode::new(
                                    "workbench.sidebar.scm.commitInput",
                                    AccessibleRole::TextInput,
                                    "Commit Message",
                                    input_rect,
                                )
                                .with_value(self.scm_view.commit_message.clone())
                                .with_focused(focused)
                                .with_action("input"),
                            );
                            let btn_rect = Rect::from_xywh(
                                regions.sidebar.min_x() + 10.0,
                                regions.sidebar.min_y() + 84.0,
                                (regions.sidebar.width() - 20.0).max(0.0),
                                28.0,
                            );
                            list.push(
                                AccessibleNode::new(
                                    "workbench.sidebar.scm.commitButton",
                                    AccessibleRole::Button,
                                    "Commit",
                                    btn_rect,
                                )
                                .with_action("press"),
                            );
                            let mut tree = AccessibleNode::new(
                                "workbench.sidebar.scm.changes",
                                AccessibleRole::Tree,
                                "Source Control Changes",
                                Rect::from_xywh(
                                    regions.sidebar.min_x(),
                                    regions.sidebar.min_y() + 120.0,
                                    regions.sidebar.width(),
                                    (regions.sidebar.height() - 120.0).max(0.0),
                                ),
                            );
                            for (idx, entry) in self.scm_view.repo.changes.iter().enumerate() {
                                let label = entry
                                    .path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("change");
                                tree.add_child(AccessibleNode::new(
                                    format!("scm.change.{}", idx),
                                    AccessibleRole::TreeItem,
                                    label,
                                    Rect::from_xywh(
                                        regions.sidebar.min_x(),
                                        regions.sidebar.min_y() + 120.0 + idx as f32 * 22.0,
                                        regions.sidebar.width(),
                                        22.0,
                                    ),
                                ));
                            }
                            list.push(tree);
                            focused
                        }
                        ScmRepoState::NotAGitRepository(_) => {
                            let btn_rect = Rect::from_xywh(
                                regions.sidebar.min_x() + 16.0,
                                regions.sidebar.min_y() + 120.0,
                                (regions.sidebar.width() - 32.0).max(0.0),
                                30.0,
                            );
                            list.push(
                                AccessibleNode::new(
                                    "workbench.sidebar.scm.initializeButton",
                                    AccessibleRole::Button,
                                    "Initialize Repository",
                                    btn_rect,
                                )
                                .with_action("press"),
                            );
                            false
                        }
                        ScmRepoState::NoFolder => {
                            let btn_rect = Rect::from_xywh(
                                regions.sidebar.min_x() + 16.0,
                                regions.sidebar.min_y() + 100.0,
                                (regions.sidebar.width() - 32.0).max(0.0),
                                30.0,
                            );
                            list.push(
                                AccessibleNode::new(
                                    "workbench.sidebar.scm.openFolderButton",
                                    AccessibleRole::Button,
                                    "Open Folder",
                                    btn_rect,
                                )
                                .with_action("press"),
                            );
                            false
                        }
                    };
                    ("Source Control", list, input_focused)
                } else if view_id == "debug" || view_id == "workbench.view.debug" {
                    let tree = AccessibleNode::new(
                        "workbench.sidebar.debug.tree",
                        AccessibleRole::Tree,
                        "Run and Debug",
                        regions.sidebar,
                    );
                    ("Run and Debug", vec![tree], false)
                } else if view_id == "search" || view_id == "workbench.view.search" {
                    let eff_ui = self.effective_ui_font_metrics(font);
                    let input_focused =
                        sidebar_focused && self.search_view.focused_input == SearchInputFocus::Query;
                    let input_rect = self.search_view.query_input_bounds(regions.sidebar, &eff_ui);
                    let mut children = Vec::new();
                    children.push(
                        AccessibleNode::new(
                            "workbench.sidebar.search.query",
                            AccessibleRole::TextInput,
                            "Search",
                            input_rect,
                        )
                        .with_value(self.search_view.query.query.clone())
                        .with_focused(input_focused)
                        .with_action("input"),
                    );
                    let replace_focused = sidebar_focused
                        && self.search_view.focused_input == SearchInputFocus::Replace;
                    if let Some(rep_rect) =
                        self.search_view.replace_input_bounds(regions.sidebar, &eff_ui)
                    {
                        children.push(
                            AccessibleNode::new(
                                "workbench.sidebar.search.replace",
                                AccessibleRole::TextInput,
                                "Replace",
                                rep_rect,
                            )
                            .with_value(self.search_view.replace_text.clone())
                            .with_focused(replace_focused)
                            .with_action("input"),
                        );
                    }
                    let results_rect = self.search_view.results_bounds(regions.sidebar, &eff_ui);
                    let mut results_tree = AccessibleNode::new(
                        "workbench.sidebar.search.results",
                        AccessibleRole::Tree,
                        "Search Results",
                        results_rect,
                    );
                    for (idx, row) in self.search_view.visible_rows().iter().enumerate() {
                        let label = match row {
                            crate::search::SearchRow::FolderHeader { label, .. } => label.clone(),
                            crate::search::SearchRow::FileHeader { relative_path, .. } => {
                                relative_path.to_string_lossy().to_string()
                            }
                            crate::search::SearchRow::MatchLine { line_content, .. } => {
                                line_content.trim().to_string()
                            }
                        };
                        results_tree.add_child(AccessibleNode::new(
                            format!("search.row.{}", idx),
                            AccessibleRole::TreeItem,
                            label,
                            Rect::from_xywh(
                                results_rect.min_x(),
                                results_rect.min_y() + idx as f32 * 22.0,
                                results_rect.width(),
                                22.0,
                            ),
                        ));
                    }
                    children.push(results_tree);
                    let any_input_focused =
                        sidebar_focused && self.search_view.is_text_input_focused();
                    ("Search", children, any_input_focused)
                } else if view_id == "extensions" || view_id == "workbench.view.extensions" {
                    let input_focused = sidebar_focused && self.extensions_view.search_focused;
                    let ext_layout = self.extensions_view.compute_layout(regions.sidebar);
                    let search_node = AccessibleNode::new(
                        "workbench.sidebar.extensions.search",
                        AccessibleRole::TextInput,
                        "Search Extensions",
                        ext_layout.search_rect,
                    )
                    .with_value(self.extensions_view.search_query.clone())
                    .with_focused(input_focused)
                    .with_action("input");

                    let mut installed_list = AccessibleNode::new(
                        "workbench.sidebar.extensions.installed",
                        AccessibleRole::List,
                        "Installed Extensions",
                        ext_layout.installed_list_rect,
                    )
                    .with_expanded(!self.extensions_view.installed_collapsed);
                    for (ext, (_, row_rect)) in self
                        .extensions_view
                        .filtered_installed()
                        .into_iter()
                        .zip(ext_layout.installed_rows.iter())
                    {
                        if let Some(clipped) = row_rect.intersect(&ext_layout.body_rect) {
                            installed_list.add_child(
                                AccessibleNode::new(
                                    format!("extensions.installed.{}", ext.id),
                                    AccessibleRole::ListItem,
                                    ext.display_name.clone(),
                                    clipped,
                                )
                                .with_description(format!("v{}", ext.version))
                                .with_selected(
                                    self.extensions_view.selected_id.as_deref()
                                        == Some(ext.id.as_str()),
                                ),
                            );
                        }
                    }

                    let mut marketplace_list = AccessibleNode::new(
                        "workbench.sidebar.extensions.marketplace",
                        AccessibleRole::List,
                        "Marketplace Extensions",
                        ext_layout.marketplace_list_rect,
                    )
                    .with_expanded(!self.extensions_view.marketplace_collapsed);
                    for (ext, (_, row_rect)) in self
                        .extensions_view
                        .filtered_marketplace()
                        .into_iter()
                        .zip(ext_layout.marketplace_rows.iter())
                    {
                        if let Some(clipped) = row_rect.intersect(&ext_layout.body_rect) {
                            marketplace_list.add_child(
                                AccessibleNode::new(
                                    format!("extensions.marketplace.{}", ext.id),
                                    AccessibleRole::ListItem,
                                    ext.display_name.clone(),
                                    clipped,
                                )
                                .with_description(format!("v{}", ext.version))
                                .with_selected(
                                    self.extensions_view.selected_id.as_deref()
                                        == Some(ext.id.as_str()),
                                ),
                            );
                        }
                    }

                    (
                        "Extensions",
                        vec![search_node, installed_list, marketplace_list],
                        input_focused,
                    )
                } else if view_id == "testing" || view_id == "workbench.view.testing" {
                    let nodes = self.testing_view.accessibility_nodes(regions.sidebar, font);
                    ("Testing", nodes, false)
                } else if view_id == "hierarchy" || view_id == "workbench.view.hierarchy" {
                    ("Hierarchy", Vec::new(), false)
                } else {
                    let nodes = self.explorer.accessibility_nodes(regions.sidebar, font);
                    let input_focused = sidebar_focused && self.explorer.is_input_active();
                    ("Explorer", nodes, input_focused)
                };

            let sidebar_node = AccessibleNode::new(
                "workbench.sidebar",
                AccessibleRole::Sidebar,
                sidebar_title,
                regions.sidebar,
            )
            .with_focused(sidebar_focused && !child_has_focus)
            .with_children(children);
            root.add_child(sidebar_node);
        }

        // 3. Editor area
        let mut editor_area_node = AccessibleNode::new(
            "workbench.editorArea",
            AccessibleRole::Panel,
            "Editor Area",
            regions.editor_area,
        );
        let group_rects = self.editor_area.model.compute_group_rects(regions.editor_area);
        let active_gid = self.editor_area.model.active_group_id();
        let multi_group = self.editor_area.model.groups.len() > 1;
        let editor_focused = self.focused_region == FocusedRegion::Editor;

        if !multi_group {
            let group_id = self.editor_area.model.active_group_id();
            let group_rect = group_rects
                .first()
                .map(|(_, r)| *r)
                .unwrap_or(regions.editor_area);
            self.populate_accessible_editor_group(
                &mut editor_area_node,
                group_id,
                group_rect,
                font,
                true,
                editor_focused,
                true,
            );
        } else {
            for (group_id, group_rect) in group_rects {
                let is_active_group = group_id == active_gid;
                let mut group_node = AccessibleNode::new(
                    format!("workbench.editorGroup.{}", group_id),
                    AccessibleRole::Panel,
                    format!("Editor Group {}", group_id),
                    group_rect,
                );
                self.populate_accessible_editor_group(
                    &mut group_node,
                    group_id,
                    group_rect,
                    font,
                    is_active_group,
                    editor_focused,
                    false,
                );
                editor_area_node.add_child(group_node);
            }
        }
        root.add_child(editor_area_node);

        if self.pending_settings_open.load(Ordering::SeqCst)
            && !self.editor_area.settings_views.contains_key("rustcode://settings")
        {
            if let Some(last) = root.children.last_mut() {
                last.add_child(AccessibleNode::new(
                    "workbench.editor.settings",
                    AccessibleRole::Panel,
                    "Settings",
                    regions.editor_area,
                ));
            }
        }

        // 4. Bottom Panel
        if self.layout.panel_visible {
            let panel_focused = self.focused_region == FocusedRegion::Panel;
            let debug_input_focused = panel_focused
                && self.layout.active_panel_tab == "debug_console"
                && self.debug_console.input_focused;
            let terminal_input_focused = panel_focused
                && self.layout.active_panel_tab == "terminal"
                && self.terminal_panel.has_active_terminal()
                && self.terminal_panel.is_focused;
            let mut panel_node = AccessibleNode::new(
                "workbench.panel",
                AccessibleRole::Panel,
                "Panel",
                regions.panel,
            )
            .with_focused(panel_focused && !debug_input_focused && !terminal_input_focused);

            let tab_h = self.part_header_height();
            let drawn_tabs = self.panel_tab_bounds.read().clone();
            let mut panel_tabs = AccessibleNode::new(
                "workbench.panel.tabs",
                AccessibleRole::TabList,
                "Panel Tabs",
                Rect::from_xywh(regions.panel.min_x(), regions.panel.min_y(), regions.panel.width(), tab_h),
            );
            for (idx, (id, label)) in [
                ("problems", "Problems"),
                ("output", "Output"),
                ("debug_console", "Debug Console"),
                ("terminal", "Terminal"),
                ("ports", "Ports"),
            ]
            .iter()
            .enumerate()
            {
                panel_tabs.add_child(
                    AccessibleNode::new(
                        format!("panel.tab.{}", id),
                        AccessibleRole::Tab,
                        *label,
                        drawn_tabs.iter().find(|(tab, _)| tab == id).map_or_else(
                            || {
                                Rect::from_xywh(
                                    regions.panel.min_x() + idx as f32 * 100.0,
                                    regions.panel.min_y(),
                                    100.0,
                                    tab_h,
                                )
                            },
                            |(_, rect)| *rect,
                        ),
                    )
                    .with_selected(self.layout.active_panel_tab == *id),
                );
            }
            panel_node.add_child(panel_tabs);

            let panel_content_rect = self.panel_content_rect(regions.panel);
            if self.layout.active_panel_tab == "problems" {
                let mut tree = AccessibleNode::new(
                    "workbench.panel.problems",
                    AccessibleRole::Tree,
                    "Problems",
                    panel_content_rect,
                );
                for (uri, diags) in &self.problems_panel.files {
                    for (idx, diag) in diags.iter().enumerate() {
                        tree.add_child(AccessibleNode::new(
                            format!("problems.{}.{}", uri, idx),
                            AccessibleRole::TreeItem,
                            diag.message.clone(),
                            panel_content_rect,
                        ));
                    }
                }
                panel_node.add_child(tree);
            } else if self.layout.active_panel_tab == "debug_console" {
                panel_node.add_child(
                    AccessibleNode::new(
                        "workbench.panel.debugConsole.input",
                        AccessibleRole::TextInput,
                        "Debug Console Input",
                        Rect::from_xywh(
                            panel_content_rect.min_x(),
                            (panel_content_rect.max_y() - 28.0).max(panel_content_rect.min_y()),
                            panel_content_rect.width(),
                            28.0,
                        ),
                    )
                    .with_value(self.debug_console.input_text.clone())
                    .with_focused(debug_input_focused)
                    .with_action("input"),
                );
            } else if self.layout.active_panel_tab == "terminal" {
                panel_node.add_child(
                    self.terminal_panel
                        .accessibility_node(panel_content_rect, panel_focused),
                );
            } else if self.layout.active_panel_tab == "output" {
                panel_node.add_child(
                    self.output_panel
                        .accessibility_node(panel_content_rect, font),
                );
            } else {
                panel_node.add_child(AccessibleNode::new(
                    format!("workbench.panel.{}", self.layout.active_panel_tab),
                    AccessibleRole::StaticText,
                    self.layout.active_panel_tab.clone(),
                    panel_content_rect,
                ));
            }
            root.add_child(panel_node);
        }

        // 5. Status bar
        if self.layout.status_bar_visible {
            let sb_focused = self.focused_region == FocusedRegion::StatusBar;
            let mut sb_node = AccessibleNode::new(
                "workbench.statusBar",
                AccessibleRole::StatusBar,
                "Status Bar",
                regions.status_bar,
            )
            .with_focused(sb_focused);
            let merged_view = self.merged_status_bar().map(|merged| {
                let mut view = StatusBarView::new(merged);
                view.localizer = self.localizer.clone();
                view
            });
            let active_sb = merged_view.as_ref().unwrap_or(&self.status_bar);
            let eff_ui_font = self.effective_ui_font_metrics(font);
            let item_rects = active_sb.item_rects(regions.status_bar, &eff_ui_font);
            for (item, rect) in item_rects {
                let role = if item.command.is_some() {
                    AccessibleRole::Button
                } else {
                    AccessibleRole::StaticText
                };
                let mut item_node = AccessibleNode::new(
                    format!("statusBar.{}", item.id),
                    role,
                    item.text.clone(),
                    rect,
                );
                if let Some(tooltip) = active_sb.localized_item_tooltip(&item) {
                    item_node = item_node.with_description(tooltip);
                }
                if item.command.is_some() {
                    item_node = item_node.with_action("press");
                }
                sb_node.add_child(item_node);
            }
            root.add_child(sb_node);
        }

        // 6. Command palette overlay (added last so hit_test reverse-order picks it first)
        if self.is_command_palette_open {
            if let Some(palette) = &self.command_palette {
                let pal_focused = self.focused_region == FocusedRegion::CommandPalette;
                let mut dialog = AccessibleNode::new(
                    "workbench.commandPalette",
                    AccessibleRole::Dialog,
                    "Command Palette",
                    regions.command_palette,
                );
                dialog.add_child(
                    AccessibleNode::new(
                        "commandPalette.input",
                        AccessibleRole::TextInput,
                        "Command Input",
                        Rect::from_xywh(
                            regions.command_palette.min_x() + 10.0,
                            regions.command_palette.min_y() + 8.0,
                            (regions.command_palette.width() - 20.0).max(0.0),
                            28.0,
                        ),
                    )
                    .with_value(palette.model.query.clone())
                    .with_focused(pal_focused)
                    .with_action("input"),
                );

                let mut results_list = AccessibleNode::new(
                    "commandPalette.results",
                    AccessibleRole::List,
                    "Command Palette Results",
                    Rect::from_xywh(
                        regions.command_palette.min_x(),
                        (regions.command_palette.min_y() + 42.0).min(regions.command_palette.max_y()),
                        regions.command_palette.width(),
                        (regions.command_palette.height() - 42.0).max(0.0),
                    ),
                );
                if palette.model.mode == QuickInputMode::Line {
                    let row_y = (regions.command_palette.min_y() + 42.0).min(regions.command_palette.max_y());
                    let row_h = 26.0f32.min((regions.command_palette.max_y() - row_y).max(0.0));
                    results_list.add_child(
                        AccessibleNode::new(
                            "commandPalette.item.0",
                            AccessibleRole::ListItem,
                            palette.model.line_prompt_text(),
                            Rect::from_xywh(
                                regions.command_palette.min_x() + 4.0f32.min(regions.command_palette.width() * 0.5),
                                row_y,
                                (regions.command_palette.width() - 8.0).max(0.0),
                                row_h,
                            ),
                        )
                        .with_selected(true),
                    );
                } else {
                    for (vis_idx, &item_idx) in palette.model.filtered.iter().enumerate() {
                        let row_y = regions.command_palette.min_y() + 42.0 + vis_idx as f32 * 26.0;
                        if row_y >= regions.command_palette.max_y() {
                            break;
                        }
                        let row_h = 26.0f32.min((regions.command_palette.max_y() - row_y).max(0.0));
                        if let Some(item) = palette.model.items.get(item_idx) {
                            results_list.add_child(
                                AccessibleNode::new(
                                    format!("commandPalette.item.{}", vis_idx),
                                    AccessibleRole::ListItem,
                                    item.label.clone(),
                                    Rect::from_xywh(
                                        regions.command_palette.min_x() + 4.0f32.min(regions.command_palette.width() * 0.5),
                                        row_y,
                                        (regions.command_palette.width() - 8.0).max(0.0),
                                        row_h,
                                    ),
                                )
                                .with_selected(vis_idx == palette.model.selected_index),
                            );
                        }
                    }
                }
                dialog.add_child(results_list);
                root.add_child(dialog);
            }
        }

        // 7. Notifications overlay (toasts & modal dialogs)
        for notif_node in self.notifications.accessibility_nodes(safe_bounds, font) {
            root.add_child(notif_node);
        }

        // 8. Interactive prompt overlay (showQuickPick / showInputBox)
        if let Some(prompt_node) = self.prompt_overlay.accessibility_node(safe_bounds, font) {
            root.add_child(prompt_node);
        }

        // 9. Workbench polite live-region announcements (e.g. Accessibility Help / HC toggle)
        if let Some(msg) = &self.live_announcement {
            if !msg.is_empty() {
                root.add_child(
                    AccessibleNode::new(
                        "workbench.liveAnnouncement",
                        AccessibleRole::StaticText,
                        msg.clone(),
                        Rect::from_xywh(safe_bounds.min_x(), safe_bounds.min_y(), 1.0, 1.0),
                    )
                    .with_live(AccessibleLive::Polite),
                );
            }
        }

        AccessibilityTree::new(root)
    }
}

pub struct WorkbenchRegions {
    pub title_bar: Rect,
    pub trust_banner: Rect,
    pub activity_bar: Rect,
    pub sidebar: Rect,
    pub secondary_sidebar: Rect,
    pub editor_area: Rect,
    pub panel: Rect,
    pub status_bar: Rect,
    pub command_palette: Rect,
}

impl View for WorkbenchView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }
        *self.last_editor_font.write() = font.clone();
        let eff_editor_font = self.effective_font_metrics(font);
        let eff_ui_font = self.effective_ui_font_metrics(font);
        let eff_terminal_font = self.effective_terminal_font_metrics(font);
        let ui_font = &eff_ui_font;
        let regions = self.compute_regions(bounds);

        // 1. Overall base background & GPU clear color
        // In the Modern UI the shell shows around the part cards.
        let modern = theme.modern;
        let base_bg = if modern.enabled {
            modern.shell_bg
        } else {
            theme.editor_background
        };
        scene.set_clear_color(base_bg);
        scene.push_quad(Quad::new(bounds).with_background(base_bg));

        // 1b. Title bar
        if self.layout.title_bar_visible {
            *self.title_bar.chrome.write() = crate::titlebar::TitleBarState {
                workspace: self
                    .workspace
                    .folders()
                    .first()
                    .map(|folder| folder.name.clone())
                    .unwrap_or_default(),
                primary_visible: self.layout.sidebar_visible,
                panel_visible: self.layout.panel_visible,
                secondary_visible: self.layout.secondary_sidebar_visible,
            };
            let k = self.layout.title_scale();
            let mut bar = Scene::new();
            self.title_bar
                .render_bar(regions.title_bar.scaled_by(1.0 / k), theme, ui_font, &mut bar);
            scene.append_scaled(&bar, k);
        }

        // 1c. Restricted Mode banner (full window width directly under title bar)
        if regions.trust_banner.is_finite_positive() {
            let banner_rect = regions.trust_banner;
            let rects = self.compute_trust_banner_rects(banner_rect, ui_font);
            let text_font_size = (ui_font.font_size * 0.88).max(1.0);
            let icon_font_size = (ui_font.font_size * 0.96).max(1.0);
            let text_y =
                banner_rect.min_y() + ((banner_rect.height() - ui_font.line_height) * 0.5).max(0.0);

            scene.push_clip(banner_rect);
            scene.push_finite_quad(
                Quad::new(banner_rect)
                    .with_background(theme.list_active_selection_bg)
                    .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
            );

            // Shield icon on the left
            let shield_x = banner_rect.min_x() + 12.0;
            let shield_w = measure_label_width("$(shield)", ui_font, icon_font_size).max(14.0);
            let _ = push_label_glyph_runs(
                scene,
                "$(shield)",
                Point::new(shield_x, text_y),
                Rect::from_xywh(
                    shield_x,
                    banner_rect.min_y(),
                    shield_w + 4.0,
                    banner_rect.height(),
                ),
                ui_font,
                icon_font_size,
                theme.editor_info_foreground,
                false,
                false,
                false,
            );

            // Localized Restricted Mode message (folder / workspace / window)
            let msg = self.trust_banner_message();
            let msg_x = shield_x + shield_w + 8.0;
            let msg_clip_w = (rects.manage.min_x() - msg_x - 8.0).max(0.0);
            if msg_clip_w > 4.0 {
                let msg_clip = Rect::from_xywh(
                    msg_x,
                    banner_rect.min_y(),
                    msg_clip_w,
                    banner_rect.height(),
                );
                scene.push_clip(msg_clip);
                scene.push_finite_text(
                    GlyphRun::new(
                        msg,
                        Point::new(msg_x, text_y),
                        msg_clip,
                        theme.chrome.list_selection_fg,
                        text_font_size,
                    )
                    .with_font_metrics(ui_font),
                );
                scene.pop_clip();
            }

            // "Manage" and "Learn More" links
            let manage_label = self.trust_banner_manage_label();
            let _ = push_label_glyph_runs(
                scene,
                &manage_label,
                Point::new(rects.manage.min_x(), text_y),
                rects.manage,
                ui_font,
                text_font_size,
                theme.chrome.link_fg,
                false,
                false,
                true,
            );
            let learn_more_label = self.trust_banner_learn_more_label();
            let _ = push_label_glyph_runs(
                scene,
                &learn_more_label,
                Point::new(rects.learn_more.min_x(), text_y),
                rects.learn_more,
                ui_font,
                text_font_size,
                theme.chrome.link_fg,
                false,
                false,
                true,
            );

            // Right-aligned close button (× / $(close))
            let close_w = measure_label_width("$(close)", ui_font, icon_font_size);
            let close_x = rects.close.min_x() + ((rects.close.width() - close_w) * 0.5).max(0.0);
            let _ = push_label_glyph_runs(
                scene,
                "$(close)",
                Point::new(close_x, text_y),
                rects.close,
                ui_font,
                icon_font_size,
                theme.chrome.list_selection_fg,
                false,
                false,
                false,
            );
            scene.pop_clip();
            *self.trust_banner_rects.write() = Some(rects);
        } else {
            *self.trust_banner_rects.write() = None;
        }

        // 2. Activity bar
        if self.layout.activity_bar_visible {
            self.activity_bar
                .render(regions.activity_bar, theme, ui_font, scene);
        }

        // 3. Primary sidebar (flexible ViewPlacementRegistry host)
        *self.explorer.open_editors.write() = self.editor_area.open_editor_entries();
        *self.explorer.is_focused.write() = self.is_files_explorer_focused();
        if self.layout.sidebar_visible && regions.sidebar.is_finite_positive() {
            let view_id = self.layout.active_sidebar_view.clone();
            if ViewPlacementRegistry::normalize_view_id(&view_id) == "terminal" {
                // Outside the panel the terminal keeps a toolbar row of its own.
                self.terminal_panel.set_title_bar_slot(None);
            }
            self.render_placed_view(
                &view_id,
                regions.sidebar,
                theme,
                ui_font,
                &eff_terminal_font,
                scene,
                true,
            );
        }

        // 4. Editor area (with optional Centered Layout margins)
        if self.layout.centered_layout.enabled
            && (!self.layout.centered_layout.auto_resize
                || self.editor_area.model.groups.len() <= 1)
            && regions.editor_area.is_finite_positive()
        {
            let g = self
                .layout
                .compute_regions_with_banner(bounds, self.active_banner_height());
            if g.centered_left_margin.is_finite_positive() {
                scene.push_finite_quad(
                    Quad::new(g.centered_left_margin)
                        .with_background(theme.editor_background)
                        .with_border_edges(theme.panel_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
                );
            }
            if g.centered_right_margin.is_finite_positive() {
                scene.push_finite_quad(
                    Quad::new(g.centered_right_margin)
                        .with_background(theme.editor_background)
                        .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 0.0, 1.0)),
                );
            }
        }
        let eff_editor_rect = regions.editor_area;

        self.editor_area
            .render_with_fonts(eff_editor_rect, theme, ui_font, &eff_editor_font, scene);

        // 4a-cov. Render editor gutter code coverage bars (Covered=green, Uncovered=red, Partial=amber)
        if eff_editor_rect.is_finite_positive() {
            let line_h = eff_editor_font.line_height.max(1.0);
            for (group_id, group_rect) in self.editor_area.model.compute_group_rects(eff_editor_rect)
            {
                let Some(tab_uri) = self
                    .editor_area
                    .model
                    .group_by_id(group_id)
                    .and_then(|g| g.active_tab())
                    .map(|t| t.uri.clone())
                else {
                    continue;
                };
                let markers = self.testing_view.gutter_coverage_for_uri(&tab_uri);
                if markers.is_empty() {
                    continue;
                }
                let scroll_top = self
                    .editor_area
                    .split_editors
                    .get(&(group_id, tab_uri.clone()))
                    .or_else(|| self.editor_area.editors.get(&tab_uri))
                    .map(|ed| ed.scroll_top)
                    .unwrap_or(0.0);
                let content_rect = self
                    .editor_area
                    .content_rect_for_group(group_id, group_rect);
                if !content_rect.is_finite_positive() {
                    continue;
                }
                let bar_x = content_rect.min_x() + 2.0;
                let bar_w = 3.0f32.min(content_rect.width());
                for marker in markers {
                    let y = content_rect.min_y() + (marker.line_0based as f32) * line_h - scroll_top;
                    if y + line_h <= content_rect.min_y() || y >= content_rect.max_y() {
                        continue;
                    }
                    let color = match marker.status {
                        LineCoverageStatus::Covered => Rgba::new(0.24, 0.72, 0.36, 0.90),
                        LineCoverageStatus::Uncovered => Rgba::new(0.86, 0.28, 0.28, 0.90),
                        LineCoverageStatus::Partial => Rgba::new(0.90, 0.72, 0.20, 0.90),
                    };
                    let top = y.max(content_rect.min_y());
                    let bottom = (y + line_h).min(content_rect.max_y());
                    let bar_rect = Rect::from_xywh(bar_x, top, bar_w, (bottom - top).max(0.0));
                    scene.push_finite_quad(Quad::new(bar_rect).with_background(color));
                }
            }
        }

        // 4b. Render custom editor tab views (Search Editor, Disassembly, Memory Hex, Simple Browser, PDF, Terminal)
        if eff_editor_rect.is_finite_positive()
            && (!self.search_editors.is_empty()
                || !self.disassembly_views.is_empty()
                || !self.memory_views.is_empty()
                || !self.simple_browsers.is_empty()
                || !self.pdf_previews.is_empty()
                || !self.terminal_panel.editor_terminal_descriptors().is_empty())
        {
            let active_group_id = self.editor_area.model.active_group_id();
            for (group_id, group_rect) in self.editor_area.model.compute_group_rects(eff_editor_rect)
            {
                let Some(uri) = self.active_special_tab_uri(group_id) else {
                    continue;
                };
                let content_rect = self
                    .editor_area
                    .content_rect_for_group(group_id, group_rect);
                if !content_rect.is_finite_positive() {
                    continue;
                }
                if let Some(se) = self.search_editors.get(&uri) {
                    se.render(content_rect, theme, ui_font, scene);
                } else if let Some(dv) = self.disassembly_views.get(&uri) {
                    dv.render(content_rect, theme, &eff_editor_font, scene);
                } else if let Some(mv) = self.memory_views.get(&uri) {
                    mv.render(content_rect, theme, &eff_editor_font, scene);
                } else if let Some(sb) = self.simple_browsers.get(&uri) {
                    sb.render(content_rect, theme, ui_font, scene);
                } else if let Some(pdf) = self.pdf_previews.get(&uri) {
                    pdf.render(content_rect, theme, ui_font, scene);
                } else if let Some(term_id) = terminal_id_from_editor_uri(&uri) {
                    let focused =
                        self.focused_region == FocusedRegion::Editor && group_id == active_group_id;
                    self.terminal_panel.render_editor_terminal(
                        term_id,
                        content_rect,
                        focused,
                        theme,
                        &eff_terminal_font,
                        scene,
                    );
                }
            }
        }

        // 4c. Inline editor overlays (Peek Hierarchy, Git Gutter Diff Peek, Test Failure Peek, Debug Hover)
        if self.peek_hierarchy.is_open && eff_editor_rect.is_finite_positive() {
            let peek_rect = Self::compute_inline_peek_rect(eff_editor_rect);
            self.peek_hierarchy
                .render(peek_rect, theme, ui_font, scene);
        }
        if self.gutter_diff_peek.is_open && eff_editor_rect.is_finite_positive() {
            let peek_rect = Self::compute_inline_peek_rect(eff_editor_rect);
            self.gutter_diff_peek
                .render(peek_rect, theme, &eff_editor_font, scene);
        }
        if self.testing_view.is_peek_open() && eff_editor_rect.is_finite_positive() {
            let peek_rect = Self::compute_inline_peek_rect(eff_editor_rect);
            self.testing_view
                .render_peek(peek_rect, theme, &eff_editor_font, scene);
        }
        if self.debug_hover.is_visible && eff_editor_rect.is_finite_positive() {
            self.debug_hover
                .render(eff_editor_rect, theme, ui_font, scene);
        }

        if self.pending_settings_open.load(Ordering::SeqCst)
            && !self.editor_area.settings_views.contains_key("rustcode://settings")
        {
            let tab_bar_h = self.editor_area.tab_row_height;
            let tab_rect = Rect::from_xywh(
                eff_editor_rect.min_x(),
                eff_editor_rect.min_y(),
                100.0f32.min(eff_editor_rect.width()),
                tab_bar_h,
            );
            if tab_rect.is_finite_positive() {
                scene.push_quad(Quad::new(tab_rect).with_background(theme.tab_active_bg));
                scene.push_text(
                    GlyphRun::new(
                        "Settings".to_string(),
                        Point::new(
                            tab_rect.min_x() + 10.0,
                            tab_rect.min_y() + (tab_bar_h - ui_font.line_height) / 2.0,
                        ),
                        tab_rect,
                        theme.tab_active_fg,
                        ui_font.font_size,
                    )
                    .with_font_metrics(ui_font),
                );
            }
            let content_rect = Rect::from_xywh(
                eff_editor_rect.min_x(),
                eff_editor_rect.min_y() + tab_bar_h,
                eff_editor_rect.width(),
                (eff_editor_rect.height() - tab_bar_h).max(0.0),
            );
            if content_rect.is_finite_positive() {
                let mut settings_view = SettingsUiView::default();
                settings_view.state.open();
                if let Some(cfg) = &self.cached_config {
                    settings_view.set_config(cfg.clone());
                }
                settings_view.render(content_rect, theme, ui_font, scene);
            }
        }

        if self.debug_toolbar.is_visible {
            let tb_bounds = self.debug_toolbar.toolbar_bounds(eff_editor_rect);
            self.debug_toolbar.render(tb_bounds, theme, ui_font, scene);
        }

        // 5. Panel (flexible ViewPlacementRegistry host; supports Bottom/Top/Left/Right & Maximize)
        if self.layout.panel_visible && regions.panel.is_finite_positive() {
            let tab_h = self.part_header_height();
            let tab_bar_rect = Rect::from_xywh(
                regions.panel.min_x(),
                regions.panel.min_y(),
                regions.panel.width(),
                tab_h,
            );
            if modern.enabled {
                push_part_tab_strip(scene, tab_bar_rect, theme.panel_bg, theme);
            } else {
                scene.push_quad(
                    Quad::new(tab_bar_rect)
                        .with_background(theme.panel_bg)
                        .with_border_edges(theme.panel_border, Edges::new(1.0, 0.0, 1.0, 0.0)),
                );
            }

            let mut tab_bounds = Vec::new();
            let mut cur_x = regions.panel.min_x() + if modern.enabled { 0.0 } else { 8.0 };
            let active_panel_norm =
                ViewPlacementRegistry::normalize_view_id(&self.layout.active_panel_tab);

            let tabs = self.panel_tabs();
            let (tab_font_size, tab_pad, tab_gap) = if modern.enabled {
                (ui_font.font_size, 16.0, 0.0)
            } else {
                (ui_font.font_size * 0.85, 8.0, 4.0)
            };
            let tab_text_y = regions.panel.min_y() + ((tab_h - ui_font.line_height) * 0.5).max(0.0);
            for (tab_id, label) in tabs {
                let is_active = active_panel_norm == tab_id;
                let text_w = measure_label_width(&label, ui_font, tab_font_size);
                let badge = (tab_id == "problems")
                    .then(|| self.problems_panel.total_count())
                    .filter(|count| *count > 0);
                let badge_w = badge.map_or(0.0, |count| 6.0 + crate::section::badge_width(count, ui_font));
                let tab_w = text_w + badge_w + tab_pad * 2.0;
                let tab_rect = Rect::from_xywh(cur_x, regions.panel.min_y(), tab_w, tab_h);
                tab_bounds.push((tab_id.clone(), tab_rect));

                if modern.enabled {
                    let hovered = crate::hover::is_hovered(self.pointer_hover.pos, tab_rect);
                    push_part_tab(scene, tab_rect, is_active, hovered, theme.panel_bg, theme);
                } else if is_active {
                    scene.push_quad(
                        Quad::new(tab_rect)
                            .with_background(theme.tab_active_bg)
                            .with_border_edges(
                                theme.chrome.panel_title_active_border,
                                Edges::new(0.0, 0.0, 2.0, 0.0),
                            ),
                    );
                }

                let text_color = if is_active {
                    theme.chrome.panel_title_active_fg
                } else {
                    theme.chrome.panel_title_inactive_fg
                };

                push_label_glyph_runs(
                    scene,
                    &label,
                    Point::new(cur_x + tab_pad, tab_text_y),
                    Rect::from_xywh(cur_x + tab_pad, tab_text_y, text_w, ui_font.line_height),
                    ui_font,
                    tab_font_size,
                    text_color,
                    false,
                    false,
                    false,
                );

                if let Some(count) = badge {
                    crate::section::push_count_badge(
                        scene,
                        count,
                        tab_rect.max_x() - tab_pad,
                        tab_rect.min_y() + tab_rect.height() * 0.5,
                        theme,
                        ui_font,
                    );
                }

                cur_x += tab_w + tab_gap;
            }
            let tabs_end_x = cur_x + 4.0;

            // Maximize / Restore toggle button next to Close
            let max_rect = Rect::from_xywh(
                (regions.panel.max_x() - 54.0).max(regions.panel.min_x()),
                regions.panel.min_y(),
                24.0,
                tab_h,
            );
            tab_bounds.push(("maximize".to_string(), max_rect));
            let close_rect = Rect::from_xywh(
                (regions.panel.max_x() - 28.0).max(regions.panel.min_x()),
                regions.panel.min_y(),
                24.0,
                tab_h,
            );
            tab_bounds.push(("close".to_string(), close_rect));
            let max_icon = if self.layout.panel_maximized {
                "$(screen-normal)"
            } else {
                "$(screen-full)"
            };
            for (rect, icon) in [(max_rect, max_icon), (close_rect, "$(close)")] {
                let hover_rect = crate::hover::toolbar_hover_rect(rect);
                if crate::hover::is_hovered(self.pointer_hover.pos, rect) {
                    crate::hover::push_toolbar_hover(scene, hover_rect, theme);
                }
                crate::hover::push_centered_codicon(
                    scene,
                    icon,
                    rect,
                    16.0,
                    theme.interactive.icon_foreground,
                    ui_font,
                );
            }

            *self.panel_tab_bounds.write() = tab_bounds;

            // Content below tab bar
            let content_rect = self.panel_content_rect(regions.panel);
            let active_tab = self.layout.active_panel_tab.clone();
            if active_panel_norm == "terminal" {
                // VS Code puts the terminal actions in the panel title bar, right of the tabs.
                self.terminal_panel
                    .set_title_bar_slot(Some(Self::panel_terminal_title_slot(
                        tab_h,
                        tabs_end_x,
                        max_rect.min_x(),
                        self.pointer_hover.pos,
                    )));
            }
            self.render_placed_view(
                &active_tab,
                content_rect,
                theme,
                ui_font,
                &eff_terminal_font,
                scene,
                false,
            );
        }

        // 6. Status bar
        if self.layout.status_bar_visible {
            let mut status_theme = theme.clone();
            if self.debug_sidebar.session.is_active {
                status_theme.statusbar_bg = theme.chrome.status_debug_bg;
                status_theme.statusbar_fg = theme.chrome.status_debug_fg;
            } else if self.workspace.folders().is_empty() {
                status_theme.statusbar_bg = theme.chrome.status_no_folder_bg;
            }
            if let Some(merged) = self.merged_status_bar() {
                let mut view = StatusBarView::new(merged);
                view.modern = self.status_bar.modern;
                view.localizer = self.localizer.clone();
                view.is_focused = self.focused_region == FocusedRegion::StatusBar;
                view.focused_item_index = self.status_bar.focused_item_index;
                view.hover_pos = self.status_bar.hover_pos;
                view.render(regions.status_bar, &status_theme, ui_font, scene);
            } else {
                self.status_bar
                    .render(regions.status_bar, &status_theme, ui_font, scene);
            }
        }

        // 6b. Secondary Sidebar (flexible ViewPlacementRegistry host — renders ANY placed view!)
        if self.layout.secondary_sidebar_visible && regions.secondary_sidebar.is_finite_positive() {
            let sr = regions.secondary_sidebar;
            let border_edges = match self.layout.sidebar_location {
                crate::layout::SideBarLocation::Left => Edges::new(0.0, 0.0, 0.0, 1.0),
                crate::layout::SideBarLocation::Right => Edges::new(0.0, 1.0, 0.0, 0.0),
            };
            scene.push_finite_quad(
                Quad::new(sr)
                    .with_background(theme.sidebar_bg)
                    .with_border_edges(theme.sidebar_border, border_edges),
            );
            let hdr_h = self.part_header_height().min(sr.height());
            let close_rect = Rect::from_xywh(
                (sr.max_x() - 24.0).max(sr.min_x()),
                sr.min_y(),
                24.0_f32.min(sr.width()),
                hdr_h,
            );
            let content_rect = Rect::from_xywh(
                sr.min_x(),
                sr.min_y() + hdr_h,
                sr.width(),
                (sr.height() - hdr_h).max(0.0),
            );
            let sec_tabs = self.secondary_sidebar_tabs();
            let active_sec_norm = ViewPlacementRegistry::normalize_view_id(
                &self.layout.active_secondary_sidebar_view,
            );
            let tab_font_size = ui_font.font_size * if modern.enabled { 1.0 } else { 0.85 };
            if modern.enabled {
                let strip = Rect::from_xywh(sr.min_x(), sr.min_y(), sr.width(), hdr_h);
                push_part_tab_strip(scene, strip, theme.sidebar_bg, theme);
            }
            let tab_text_y = sr.min_y() + ((hdr_h - ui_font.line_height) * 0.5).max(0.0);
            let tab_pad = if modern.enabled { 16.0 } else { 5.0 };
            let mut cur_x = sr.min_x() + if modern.enabled { 0.0 } else { 6.0 };
            let mut recorded_tabs = Vec::new();
            for (view_id, label) in &sec_tabs {
                let text_w = measure_label_width(label, ui_font, tab_font_size);
                let tab_w = (text_w + tab_pad * 2.0).min((close_rect.min_x() - cur_x).max(0.0));
                if tab_w < 12.0 {
                    break;
                }
                let tab_rect = Rect::from_xywh(cur_x, sr.min_y(), tab_w, hdr_h);
                recorded_tabs.push((view_id.clone(), tab_rect));
                let is_active = active_sec_norm == view_id.as_str();
                if modern.enabled {
                    let hovered = crate::hover::is_hovered(self.pointer_hover.pos, tab_rect);
                    push_part_tab(scene, tab_rect, is_active, hovered, theme.sidebar_bg, theme);
                } else if is_active {
                    scene.push_finite_quad(
                        Quad::new(tab_rect).with_border_edges(
                            theme.chrome.panel_title_active_border,
                            Edges::new(0.0, 0.0, 2.0, 0.0),
                        ),
                    );
                }
                scene.push_finite_text(
                    GlyphRun::new(
                        label.clone(),
                        Point::new(tab_rect.min_x() + tab_pad - 1.0, tab_text_y),
                        tab_rect,
                        if is_active {
                            theme.tab_active_fg
                        } else {
                            theme.tab_inactive_fg
                        },
                        tab_font_size,
                    )
                    .with_font_metrics(ui_font),
                );
                cur_x += tab_w + if modern.enabled { 0.0 } else { 4.0 };
            }
            recorded_tabs.push(("close".to_string(), close_rect));
            *self.secondary_tab_bounds.write() = recorded_tabs;

            if crate::hover::is_hovered(self.pointer_hover.pos, close_rect) {
                let hover_rect = crate::hover::toolbar_hover_rect(close_rect);
                crate::hover::push_toolbar_hover(scene, hover_rect, theme);
            }
            crate::hover::push_centered_codicon(
                scene,
                "$(close)",
                close_rect,
                16.0,
                theme.interactive.icon_foreground,
                ui_font,
            );
            let active_sec = self.layout.active_secondary_sidebar_view.clone();
            if ViewPlacementRegistry::normalize_view_id(&active_sec) == "terminal" {
                self.terminal_panel.set_title_bar_slot(None);
            }
            self.render_placed_view(
                &active_sec,
                content_rect,
                theme,
                ui_font,
                &eff_terminal_font,
                scene,
                false,
            );
        }

        // 6b-2. Modern UI: round the part cards and mark the resizable gaps between them.
        if modern.enabled && !self.layout.zen_mode {
            self.render_modern_cards(&regions, theme, scene);
            if !modern.compact {
                for (_, sash) in self.compute_sashes_for_bounds(bounds) {
                    push_sash_grip(scene, sash, theme);
                }
            }
        }

        // 6c. Workbench sashes: invisible 4 px drag areas over the parts' 1 px borders, shown
        // in `sash.hoverBorder` only while hovered or dragged.
        for (sash_kind, sash_rect) in self.compute_sashes_for_bounds(bounds) {
            if self.active_sash == Some(sash_kind) || self.pointer_hover.sash == Some(sash_kind) {
                scene.push_finite_quad(Quad::new(sash_rect).with_background(theme.sash_hover));
            }
        }

        // 6d. High Contrast focus outline on active workbench region when configured
        if theme.has_contrast_border() {
            let focus_rect = match self.focused_region {
                FocusedRegion::Sidebar if self.layout.sidebar_visible => Some(regions.sidebar),
                FocusedRegion::Editor => Some(regions.editor_area),
                FocusedRegion::Panel if self.layout.panel_visible => Some(regions.panel),
                FocusedRegion::StatusBar if self.layout.status_bar_visible => {
                    Some(regions.status_bar)
                }
                FocusedRegion::ActivityBar if self.layout.is_activity_bar_effectively_visible() => {
                    Some(regions.activity_bar)
                }
                FocusedRegion::CommandPalette if self.is_command_palette_open => {
                    Some(regions.command_palette)
                }
                _ => None,
            };
            if let Some(r) = focus_rect {
                theme.push_contrast_outline(scene, r, true);
            }
        }

        // 6e. Tooltip of the hovered chrome item
        self.pointer_hover.tooltip.render(bounds, theme, ui_font, scene);

        // 7. Command Palette modal overlay
        if self.is_command_palette_open {
            if let Some(palette) = &self.command_palette {
                // No backdrop: VS Code's quick input floats over the undimmed window.
                palette.render(regions.command_palette, theme, ui_font, scene);
            }
        }

        // 8. Notifications overlay (toasts & modal dialogs)
        self.notifications.render(bounds, theme, ui_font, scene);

        // 9. Interactive prompt overlay (showQuickPick / showInputBox)
        if self.prompt_overlay.is_open() {
            self.prompt_overlay.render(bounds, theme, ui_font, scene);
        }

        // 10. Multi-file Refactoring Preview overlay
        if self.refactor_preview.is_visible {
            scene.push_quad(Quad::new(bounds).with_background(Rgba::new(0.0, 0.0, 0.0, 0.35)));
            self.refactor_preview.render(bounds, theme, ui_font, scene);
        }

        // 10b. OS file/folder drag-over highlight
        if let Some(count) = self.os_drop_overlay.filter(|&c| c > 0) {
            scene.push_finite_quad(
                Quad::new(bounds)
                    .with_background(theme.interactive.editor_group_drop_bg)
                    .with_border_edges(theme.focus_border, Edges::all(2.0)),
            );
            let label = if count == 1 {
                "Drop file or folder to open".to_string()
            } else {
                format!("Drop {} items to open", count)
            };
            let pill_w = (ui_font.text_width(&label) + 32.0).min(bounds.width().max(80.0));
            let pill_h = 34.0f32.min(bounds.height());
            let pill_rect = Rect::from_xywh(
                bounds.min_x() + (bounds.width() - pill_w) * 0.5,
                bounds.min_y() + (bounds.height() - pill_h) * 0.5,
                pill_w,
                pill_h,
            );
            scene.push_finite_quad(
                Quad::new(pill_rect)
                    .with_background(theme.command_palette_bg)
                    .with_border_edges(theme.focus_border, Edges::all(1.0))
                    .with_corner_radius(4.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    label,
                    Point::new(
                        pill_rect.min_x() + 16.0,
                        pill_rect.min_y() + ((pill_rect.height() - ui_font.line_height) * 0.5).max(0.0),
                    ),
                    pill_rect,
                    theme.command_palette_fg,
                    ui_font.font_size,
                )
                .with_font_metrics(ui_font),
            );
        }

        // A file dragged from the Explorer: mark the target group and label the pointer.
        if let Some(drag) = self.explorer.drag_state.as_ref().filter(|d| d.active) {
            let editors = regions.editor_area;
            if !drag.is_dir && editors.contains(drag.current_pos) {
                let target = self
                    .editor_area
                    .model
                    .compute_group_rects(editors)
                    .into_iter()
                    .map(|(_, rect)| rect)
                    .find(|rect| rect.contains(drag.current_pos))
                    .unwrap_or(editors);
                scene.push_finite_quad(
                    Quad::new(target)
                        .with_background(theme.interactive.editor_group_drop_bg)
                        .with_border_edges(theme.focus_border, Edges::all(1.0)),
                );
            }
            let name = drag
                .source_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let label = Rect::from_xywh(
                drag.current_pos.x + 12.0,
                drag.current_pos.y + 8.0,
                ui_font.text_width(&name) + 16.0,
                ui_font.line_height + 6.0,
            );
            scene.push_finite_quad(
                Quad::new(label)
                    .with_background(theme.command_palette_bg)
                    .with_border_edges(theme.focus_border, Edges::all(1.0))
                    .with_corner_radius(3.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    name,
                    Point::new(label.min_x() + 8.0, label.min_y() + 3.0),
                    label,
                    theme.command_palette_fg,
                    ui_font.font_size,
                )
                .with_font_metrics(ui_font),
            );
        }

        // 11. Top-z-order shell popups: ActivityBar Manage/Accounts, StatusBar Pickers/Menu,
        // Custom TitleBar dropdown menu & Workbench Context Menu overlays
        if self.activity_bar.is_popup_open() {
            self.activity_bar
                .render_popup(regions.activity_bar, bounds, theme, ui_font, scene);
        }
        if self.status_bar.has_overlay_open() {
            self.status_bar
                .render_overlay(bounds, theme, ui_font, scene);
        }
        if self.layout.title_bar_visible {
            let k = self.layout.title_scale();
            let mut menu = Scene::new();
            self.title_bar.render_dropdown(
                regions.title_bar.scaled_by(1.0 / k),
                bounds.scaled_by(1.0 / k),
                theme,
                ui_font,
                &mut menu,
            );
            scene.append_scaled(&menu, k);
        }
        if self.context_menu.is_open {
            self.context_menu.render(bounds, theme, ui_font, scene);
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseMove(mm) => self.update_pointer_hover(mm.position, bounds),
            InputEvent::MouseDown(_) | InputEvent::ScrollWheel(_) | InputEvent::KeyDown(_) => {
                self.dismiss_tooltip()
            }
            _ => {}
        }
        let regions = self.compute_regions(bounds);

        // Modal prompt overlay intercept (showQuickPick / showInputBox)
        if self.prompt_overlay.is_open() {
            if matches!(event, InputEvent::MouseUp(_)) {
                self.editor_area.clear_all_drag_state();
            }
            let res = self.prompt_overlay.handle_event(event, bounds);
            if let Some(act) = self.prompt_overlay.last_action.take() {
                self.last_action = Some(WorkbenchAction::PromptAction(act));
            }
            return res;
        }

        // Modal refactor preview overlay intercept
        if self.refactor_preview.is_visible {
            if matches!(event, InputEvent::MouseUp(_)) {
                self.editor_area.clear_all_drag_state();
            }
            let res = self.refactor_preview.handle_event(event, bounds);
            if let Some(act) = self.refactor_preview.last_action.take() {
                self.last_action = Some(WorkbenchAction::RefactorPreviewAction(act));
            }
            return res;
        }

        // Notifications overlay (modal dialog intercepts all events; toasts intercept only button clicks)
        let notif_res = self.notifications.handle_event(event, bounds);
        if let Some(act) = self.notifications.last_action.take() {
            self.last_action = Some(WorkbenchAction::NotificationAction(act));
        }
        if notif_res == EventResult::Consumed {
            return EventResult::Consumed;
        }

        // Modal command palette intercept
        if self.is_command_palette_open {
            if matches!(event, InputEvent::MouseUp(_)) {
                self.editor_area.clear_all_drag_state();
            }
            if let Some(palette) = &mut self.command_palette {
                let res = palette.handle_event(event, regions.command_palette);
                if palette.last_action.is_none() {
                    self.preview_goto_line();
                }
                let Some(palette) = self.command_palette.as_mut() else {
                    return res;
                };
                if palette.last_action.is_some() {
                    self.clear_goto_line_highlight();
                }
                let Some(palette) = self.command_palette.as_mut() else {
                    return res;
                };
                if let Some(action) = &palette.last_action {
                    if !matches!(action, PaletteAction::Close) {
                        self.goto_line_preview = None;
                    }
                    match action {
                        PaletteAction::Execute(cmd) => {
                            let cmd_str = cmd.clone();
                            if palette.model.mode == crate::quickinput::QuickInputMode::Command {
                                self.record_palette_command(&cmd_str);
                            }
                            self.close_command_palette();
                            self.last_action = Some(WorkbenchAction::ExecuteCommand(cmd_str));
                            return EventResult::Consumed;
                        }
                        PaletteAction::OpenFile { path, line, column } => {
                            let path_clone = path.clone();
                            let line_val = *line;
                            let col_val = *column;
                            self.close_command_palette();
                            let target_uri = self
                                .editor_area
                                .find_open_tab_uri_for_path(&path_clone)
                                .unwrap_or_else(|| rustcode_platform::path_to_file_uri(&path_clone));
                            let title = path_clone
                                .file_name()
                                .map_or("untitled", |n| n.to_str().unwrap_or(""));
                            self.open_path_in_editor(&target_uri, title, &path_clone, false);
                            if let Some(l) = line_val {
                                let target_pos = rustcode_editor::Position::new(
                                    l.saturating_sub(1),
                                    col_val.map(|c| c.saturating_sub(1)).unwrap_or(0),
                                );
                                if let Some(active_editor) = self.editor_area.active_editor_mut() {
                                    active_editor.jump_to_position_and_unfold(target_pos);
                                }
                            }
                            self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                            self.last_action = Some(WorkbenchAction::OpenFile(path_clone));
                            return EventResult::Consumed;
                        }
                        PaletteAction::JumpToLine { line, column } => {
                            let line_val = *line;
                            let col_val = *column;
                            self.close_command_palette();
                            let target_pos = rustcode_editor::Position::new(
                                line_val.saturating_sub(1),
                                col_val.map(|c| c.saturating_sub(1)).unwrap_or(0),
                            );
                            if let Some(active_editor) = self.editor_area.active_editor_mut() {
                                active_editor.jump_to_position_and_unfold(target_pos);
                            }
                            self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                            return EventResult::Consumed;
                        }
                        PaletteAction::Close => {
                            self.close_command_palette();
                            self.restore_goto_line_preview();
                            return EventResult::Consumed;
                        }
                    }
                }

                if let InputEvent::MouseDown(mouse) = event {
                    if !regions.command_palette.contains(mouse.position) {
                        self.close_command_palette();
                        self.restore_goto_line_preview();
                        return EventResult::Consumed;
                    }
                }

                return res;
            }
        }

        // Context Menu overlay (captures clicks/keys before region dispatch)
        if self.context_menu.is_open {
            let res = self.context_menu.handle_event(event, bounds);
            if let Some(cmd) = self.context_menu.take_selected_command() {
                let ctx_path = self.context_menu.context_path.take();
                self.last_action = Some(WorkbenchAction::ContextMenuCommand {
                    command: cmd,
                    context_path: ctx_path,
                });
            } else if !self.context_menu.is_open {
                self.scm_view.clear_context_target();
            }
            if res == EventResult::Consumed {
                return EventResult::Consumed;
            }
        }

        // ActivityBar Manage / Accounts popup overlay intercept
        if self.activity_bar.is_popup_open() {
            let res = self
                .activity_bar
                .handle_event_with_overlay(event, regions.activity_bar, bounds);
            if let Some(ActivityBarMenuAction::ExecuteCommand(cmd)) =
                self.activity_bar.take_menu_action()
            {
                self.last_action = Some(WorkbenchAction::ExecuteCommand(cmd));
                return EventResult::Consumed;
            }
            if res == EventResult::Consumed {
                return EventResult::Consumed;
            }
        }

        // StatusBar interactive picker & hide/show context menu overlay intercept
        if self.status_bar.has_overlay_open() {
            let res = self
                .status_bar
                .handle_event_with_overlay(event, regions.status_bar, bounds);
            if res == EventResult::Consumed {
                return EventResult::Consumed;
            }
        }

        // Inline Peek Hierarchy & Git Gutter Diff Peek & Debug Hover overlays
        if self.peek_hierarchy.is_open {
            let peek_rect = Self::compute_inline_peek_rect(regions.editor_area);
            let res = self.peek_hierarchy.handle_event(event, peek_rect);
            if res == EventResult::Consumed {
                return EventResult::Consumed;
            }
        }
        if self.gutter_diff_peek.is_open {
            let peek_rect = Self::compute_inline_peek_rect(regions.editor_area);
            let res = self.gutter_diff_peek.handle_event(event, peek_rect);
            if res == EventResult::Consumed {
                return EventResult::Consumed;
            }
        }
        if self.testing_view.is_peek_open() {
            let peek_rect = Self::compute_inline_peek_rect(regions.editor_area);
            let res = self.testing_view.handle_peek_event(event, peek_rect);
            if res == EventResult::Consumed {
                return EventResult::Consumed;
            }
        }
        if self.debug_hover.is_visible {
            let res = self.debug_hover.handle_event(event, regions.editor_area);
            if res == EventResult::Consumed {
                return EventResult::Consumed;
            }
        }

        // Custom TitleBar & Menu dropdown intercept
        if self.layout.title_bar_visible {
            let pointer_in_title = match event {
                InputEvent::MouseDown(m) => regions.title_bar.contains(m.position),
                // An explorer drag keeps following the pointer over the title bar.
                InputEvent::MouseMove(mm) => {
                    self.explorer.drag_state.is_none() && regions.title_bar.contains(mm.position)
                }
                _ => false,
            };
            if self.title_bar.is_dropdown_open() || pointer_in_title {
                let k = self.layout.title_scale();
                let res = self.title_bar.dispatch_event_with_overlay(
                    &event.unscaled(k),
                    regions.title_bar.scaled_by(1.0 / k),
                    bounds.scaled_by(1.0 / k),
                );
                if let Some(act) = self.title_bar.take_action() {
                    match act {
                        TitleBarAction::TogglePrimarySidebar => self.toggle_sidebar(),
                        TitleBarAction::ToggleSecondarySidebar => {
                            self.layout.toggle_secondary_sidebar();
                            self.last_action = Some(WorkbenchAction::SecondarySidebarToggled(
                                self.layout.secondary_sidebar_visible,
                            ));
                        }
                        TitleBarAction::TogglePanel => self.toggle_panel(),
                        TitleBarAction::ExecuteCommand(cmd) => {
                            self.last_action = Some(WorkbenchAction::ExecuteCommand(cmd));
                        }
                        other => {
                            self.last_action = Some(WorkbenchAction::TitleBarAction(other));
                        }
                    }
                }
                if res == EventResult::Consumed {
                    if matches!(event, InputEvent::MouseMove(_)) {
                        let _ = self.clear_editor_tab_hover(regions.editor_area);
                    }
                    return EventResult::Consumed;
                }
            } else if matches!(event, InputEvent::MouseMove(_)) {
                self.title_bar.hovered_menu_index = None;
            }
        }

        match event {
            InputEvent::MouseDown(mouse) => {
                // Full-width Restricted Mode banner directly beneath the title bar
                if regions.trust_banner.is_finite_positive()
                    && regions.trust_banner.contains(mouse.position)
                {
                    if mouse.button == MouseButton::Left {
                        let base_font = self.last_editor_font.read().clone();
                        let eff_ui = self.effective_ui_font_metrics(&base_font);
                        let rects = (*self.trust_banner_rects.read())
                            .filter(|r| r.banner == regions.trust_banner)
                            .unwrap_or_else(|| {
                                self.compute_trust_banner_rects(regions.trust_banner, &eff_ui)
                            });
                        if rects.manage.contains(mouse.position) {
                            self.last_action = Some(WorkbenchAction::ExecuteCommand(
                                "workbench.trust.manage".to_string(),
                            ));
                        } else if rects.learn_more.contains(mouse.position) {
                            self.last_action = Some(WorkbenchAction::ExecuteCommand(
                                "workbench.trust.learnMore".to_string(),
                            ));
                        } else if rects.close.contains(mouse.position) {
                            self.trust_banner_dismissed = true;
                            *self.trust_banner_rects.write() = None;
                            self.last_action = Some(WorkbenchAction::DismissTrustBanner);
                        }
                    }
                    return EventResult::Consumed;
                }

                // Priority 0: Draggable Workbench sashes (±4px hit margin)
                if mouse.button == MouseButton::Left {
                    for (sash_kind, sash_rect) in self.compute_sashes_for_bounds(bounds) {
                        let hit = Rect::from_xywh(
                            sash_rect.min_x() - 4.0,
                            sash_rect.min_y() - 4.0,
                            sash_rect.width() + 8.0,
                            sash_rect.height() + 8.0,
                        );
                        if hit.contains(mouse.position) {
                            self.active_sash = Some(sash_kind);
                            return EventResult::Consumed;
                        }
                    }
                }

                // Priority 0b: Right-click context menu dispatch across ALL VS Code menu locations
                if mouse.button == MouseButton::Right {
                    if self.layout.sidebar_visible && regions.sidebar.contains(mouse.position) {
                        self.focused_region = FocusedRegion::Sidebar;
                        self.secondary_sidebar_focused = false;
                        let norm = ViewPlacementRegistry::normalize_view_id(
                            &self.layout.active_sidebar_view,
                        );
                        match norm {
                            "explorer" | "" => {
                                self.open_explorer_context_menu_at(regions.sidebar, mouse.position);
                            }
                            "timeline" => {
                                self.open_context_menu_at(
                                    MenuLocation::TimelineItemContext,
                                    mouse.position,
                                    None,
                                );
                            }
                            "scm" => {
                                self.open_scm_context_menu_at(mouse.position);
                            }
                            "debug" => {
                                self.open_context_menu_at(
                                    MenuLocation::DebugVariablesContext,
                                    mouse.position,
                                    None,
                                );
                            }
                            "testing" => {
                                self.open_context_menu_at(
                                    MenuLocation::TestingItemContext,
                                    mouse.position,
                                    None,
                                );
                            }
                            _ => {
                                self.open_context_menu_at(
                                    MenuLocation::ViewItemContext,
                                    mouse.position,
                                    None,
                                );
                            }
                        }
                        return EventResult::Consumed;
                    } else if self.layout.secondary_sidebar_visible
                        && regions.secondary_sidebar.contains(mouse.position)
                    {
                        self.focused_region = FocusedRegion::Sidebar;
                        self.secondary_sidebar_focused = true;
                        let norm = ViewPlacementRegistry::normalize_view_id(
                            &self.layout.active_secondary_sidebar_view,
                        );
                        match norm {
                            "explorer" | "" => {
                                self.open_explorer_context_menu_at(
                                    regions.secondary_sidebar,
                                    mouse.position,
                                );
                            }
                            "scm" => {
                                self.open_scm_context_menu_at(mouse.position);
                            }
                            other => {
                                let loc = match other {
                                    "timeline" => MenuLocation::TimelineItemContext,
                                    "debug" => MenuLocation::DebugVariablesContext,
                                    "testing" => MenuLocation::TestingItemContext,
                                    "terminal" => MenuLocation::TerminalContext,
                                    _ => MenuLocation::ViewItemContext,
                                };
                                self.open_context_menu_at(loc, mouse.position, None);
                            }
                        }
                        return EventResult::Consumed;
                    } else if self.layout.panel_visible && regions.panel.contains(mouse.position) {
                        self.focused_region = FocusedRegion::Panel;
                        self.secondary_sidebar_focused = false;
                        let tab_h = self.part_header_height();
                        let tab_bar_rect = Rect::from_xywh(
                            regions.panel.min_x(),
                            regions.panel.min_y(),
                            regions.panel.width(),
                            tab_h,
                        );
                        if tab_bar_rect.contains(mouse.position) {
                            self.open_context_menu_at(
                                MenuLocation::PanelTitle,
                                mouse.position,
                                None,
                            );
                        } else {
                            let norm = ViewPlacementRegistry::normalize_view_id(
                                &self.layout.active_panel_tab,
                            );
                            match norm {
                                "explorer" => {
                                    let content_rect = self.panel_content_rect(regions.panel);
                                    self.open_explorer_context_menu_at(
                                        content_rect,
                                        mouse.position,
                                    );
                                }
                                "scm" => {
                                    self.open_scm_context_menu_at(mouse.position);
                                }
                                other => {
                                    let loc = match other {
                                        "terminal" => MenuLocation::TerminalContext,
                                        "debug" => MenuLocation::DebugVariablesContext,
                                        "testing" => MenuLocation::TestingItemContext,
                                        _ => MenuLocation::ViewItemContext,
                                    };
                                    self.open_context_menu_at(loc, mouse.position, None);
                                }
                            }
                        }
                        return EventResult::Consumed;
                    } else if regions.editor_area.contains(mouse.position) {
                        let eff_editor_rect = regions.editor_area;
                        self.focused_region = FocusedRegion::Editor;
                        self.secondary_sidebar_focused = false;
                        if self.editor_area.tab_bar_contains(eff_editor_rect, mouse.position) {
                            self.open_tab_context_menu_at(eff_editor_rect, mouse.position);
                        } else {
                            let in_gutter = self
                                .editor_area
                                .group_id_at_point(eff_editor_rect, mouse.position)
                                .and_then(|gid| {
                                    self.editor_area
                                        .model
                                        .compute_group_rects(eff_editor_rect)
                                        .into_iter()
                                        .find(|(id, _)| *id == gid)
                                        .map(|(_, gr)| {
                                            let cr =
                                                self.editor_area.content_rect_for_group(gid, gr);
                                            mouse.position.x < cr.min_x() + 56.0
                                        })
                                })
                                .unwrap_or(false);
                            let _ = self.editor_area.handle_event(event, eff_editor_rect);
                            if let Some(ed) = self.editor_area.active_editor_mut() {
                                ed.context_menu.close();
                            }
                            self.open_context_menu_at(
                                if in_gutter {
                                    MenuLocation::EditorLineNumberContext
                                } else {
                                    MenuLocation::EditorContext
                                },
                                mouse.position,
                                None,
                            );
                        }
                        return EventResult::Consumed;
                    }
                }

                // Priority 1: Floating Debug Toolbar overlay
                if self.debug_toolbar.is_visible {
                    let tb_bounds = self.debug_toolbar.toolbar_bounds(regions.editor_area);
                    if tb_bounds.contains(mouse.position) {
                        let res = self.debug_toolbar.handle_event(event, tb_bounds);
                        if let Some(act) = self.debug_toolbar.last_action.take() {
                            self.last_action = Some(WorkbenchAction::DebugToolbar(act));
                        }
                        return res;
                    }
                }

                if !self.layout.sidebar_visible || !regions.sidebar.contains(mouse.position) {
                    self.scm_view.commit_input_focused = false;
                }

                if self.layout.activity_bar_visible && regions.activity_bar.contains(mouse.position) {
                    self.activity_bar.last_action = None;
                    let res = self.activity_bar.handle_event_with_overlay(
                        event,
                        regions.activity_bar,
                        bounds,
                    );
                    self.process_activity_bar_actions();
                    res
                } else if self.layout.sidebar_visible && regions.sidebar.contains(mouse.position) {
                    self.focused_region = FocusedRegion::Sidebar;
                    self.secondary_sidebar_focused = false;
                    self.sync_chrome_focus();
                    let view_id = self.layout.active_sidebar_view.clone();
                    self.handle_placed_view_event(&view_id, event, regions.sidebar, true)
                } else if self.layout.status_bar_visible && regions.status_bar.contains(mouse.position) {
                    self.status_bar.last_action = None;
                    let res = self.status_bar.handle_event_with_overlay(
                        event,
                        regions.status_bar,
                        bounds,
                    );
                    self.process_status_bar_actions();
                    res
                } else if self.layout.panel_visible && regions.panel.contains(mouse.position) {
                    self.focused_region = FocusedRegion::Panel;
                    self.secondary_sidebar_focused = false;
                    self.sync_chrome_focus();
                    let tab_h = self.part_header_height();
                    let tab_bar_rect = Rect::from_xywh(
                        regions.panel.min_x(),
                        regions.panel.min_y(),
                        regions.panel.width(),
                        tab_h,
                    );

                    if tab_bar_rect.contains(mouse.position) {
                        self.output_panel.dropdown_open = false;
                        let tabs = self.panel_tab_bounds.read().clone();
                        for (tab_id, rect) in tabs {
                            if rect.contains(mouse.position) {
                                if tab_id == "close" {
                                    self.layout.mutate(|l| {
                                        l.panel_visible = false;
                                        l.panel_maximized = false;
                                    });
                                    if self.focused_region == FocusedRegion::Panel {
                                        self.focused_region = FocusedRegion::Editor;
                                    }
                                    self.last_action = Some(WorkbenchAction::PanelToggled(false));
                                } else if tab_id == "maximize" {
                                    // Emit command only; `WorkbenchWindow` handles the single toggle
                                    // (avoiding a double-toggle back to the prior state).
                                    self.last_action = Some(WorkbenchAction::ExecuteCommand(
                                        crate::layout::CMD_TOGGLE_MAXIMIZED_PANEL.to_string(),
                                    ));
                                } else {
                                    self.layout.set_panel_tab(&tab_id);
                                    if tab_id == "terminal" {
                                        let default_cwd = self
                                            .workspace
                                            .folders()
                                            .first()
                                            .map(|f| f.path.clone());
                                        self.terminal_panel.ensure_default_terminal(default_cwd);
                                        self.terminal_panel.is_focused = true;
                                    }
                                }
                                return EventResult::Consumed;
                            }
                        }
                        // The rest of the title bar holds the terminal's toolbar.
                        let active_tab = self.layout.active_panel_tab.clone();
                        if ViewPlacementRegistry::normalize_view_id(&active_tab) == "terminal" {
                            let content_rect = self.panel_content_rect(regions.panel);
                            return self.handle_placed_view_event(
                                &active_tab,
                                event,
                                content_rect,
                                false,
                            );
                        }
                        EventResult::Consumed
                    } else {
                        let content_rect = self.panel_content_rect(regions.panel);
                        let active_tab = self.layout.active_panel_tab.clone();
                        self.handle_placed_view_event(&active_tab, event, content_rect, false)
                    }
                } else if self.layout.secondary_sidebar_visible
                    && regions.secondary_sidebar.contains(mouse.position)
                {
                    self.focused_region = FocusedRegion::Sidebar;
                    self.secondary_sidebar_focused = true;
                    self.sync_chrome_focus();
                    let sr = regions.secondary_sidebar;
                    let hdr_h = self.part_header_height().min(sr.height());
                    let header_rect = Rect::from_xywh(sr.min_x(), sr.min_y(), sr.width(), hdr_h);
                    let content_rect = Rect::from_xywh(
                        sr.min_x(),
                        sr.min_y() + hdr_h,
                        sr.width(),
                        (sr.height() - hdr_h).max(0.0),
                    );
                    if header_rect.contains(mouse.position) {
                        let tabs = self.secondary_tab_bounds.read().clone();
                        if !tabs.is_empty() {
                            for (tab_id, rect) in tabs {
                                if rect.contains(mouse.position) {
                                    if tab_id == "close" {
                                        self.layout.mutate(|l| l.secondary_sidebar_visible = false);
                                        self.secondary_sidebar_focused = false;
                                        self.last_action =
                                            Some(WorkbenchAction::SecondarySidebarToggled(false));
                                    } else {
                                        self.layout.mutate(|l| {
                                            l.active_secondary_sidebar_view = tab_id.clone();
                                            l.secondary_sidebar_visible = true;
                                        });
                                        if tab_id == "terminal" {
                                            let default_cwd = self
                                                .workspace
                                                .folders()
                                                .first()
                                                .map(|f| f.path.clone());
                                            self.terminal_panel
                                                .ensure_default_terminal(default_cwd);
                                            self.terminal_panel.is_focused = true;
                                        }
                                    }
                                    return EventResult::Consumed;
                                }
                            }
                        } else {
                            let (tab_outline, tab_hierarchy, close_rect, _) =
                                self.secondary_sidebar_rects(sr);
                            if close_rect.contains(mouse.position) {
                                self.layout.mutate(|l| l.secondary_sidebar_visible = false);
                                self.secondary_sidebar_focused = false;
                                self.last_action =
                                    Some(WorkbenchAction::SecondarySidebarToggled(false));
                                return EventResult::Consumed;
                            }
                            if tab_outline.contains(mouse.position) {
                                self.layout.mutate(|l| {
                                    l.active_secondary_sidebar_view = "outline".to_string();
                                    l.secondary_sidebar_visible = true;
                                });
                                return EventResult::Consumed;
                            }
                            if tab_hierarchy.contains(mouse.position) {
                                self.layout.mutate(|l| {
                                    l.active_secondary_sidebar_view = "hierarchy".to_string();
                                    l.secondary_sidebar_visible = true;
                                });
                                return EventResult::Consumed;
                            }
                        }
                        return EventResult::Consumed;
                    }
                    if content_rect.contains(mouse.position) {
                        let active_sec = self.layout.active_secondary_sidebar_view.clone();
                        return self.handle_placed_view_event(
                            &active_sec,
                            event,
                            content_rect,
                            false,
                        );
                    }
                    EventResult::Consumed
                } else if regions.editor_area.contains(mouse.position) {
                    let eff_editor_rect = regions.editor_area;
                    self.focused_region = FocusedRegion::Editor;
                    self.secondary_sidebar_focused = false;
                    self.sync_chrome_focus();
                    if let Some(res) = self.try_route_special_editor_tab(event, eff_editor_rect) {
                        return res;
                    }
                    // Detect click on a Git gutter diff indicator bar -> open GutterDiffPeekView.
                    if mouse.button == MouseButton::Left {
                        if let Some(gid) = self
                            .editor_area
                            .group_id_at_point(eff_editor_rect, mouse.position)
                        {
                            let group_rect = self
                                .editor_area
                                .model
                                .compute_group_rects(eff_editor_rect)
                                .into_iter()
                                .find(|(id, _)| *id == gid)
                                .map(|(_, r)| r)
                                .unwrap_or(eff_editor_rect);
                            let content_rect =
                                self.editor_area.content_rect_for_group(gid, group_rect);
                            if content_rect.contains(mouse.position) {
                                if let Some(tab_uri) = self
                                    .editor_area
                                    .model
                                    .group_by_id(gid)
                                    .and_then(|g| g.active_tab())
                                    .map(|t| t.uri.clone())
                                {
                                    if let Some(ed) =
                                        self.editor_area.editor_for_group(gid, &tab_uri)
                                    {
                                        if !ed.git_diff_lines.is_empty() {
                                            let base_font = self.last_editor_font.read().clone();
                                            let font = self.effective_font_metrics(&base_font);
                                            let gutter_w = ed.gutter_width(&font);
                                            let bar_x = content_rect.min_x() + gutter_w - 3.5;
                                            if mouse.position.x >= bar_x - 3.0
                                                && mouse.position.x <= bar_x + 4.5
                                            {
                                                let rel_y =
                                                    (mouse.position.y - content_rect.min_y())
                                                        .max(0.0);
                                                let vis_row =
                                                    (rel_y / font.line_height.max(1.0)).floor()
                                                        as usize;
                                                let line_idx =
                                                    (ed.scroll_top.max(0.0) as usize) + vis_row;
                                                if ed.git_diff_lines.contains_key(&line_idx) {
                                                    self.pending_git_gutter_peek_line =
                                                        Some(line_idx + 1);
                                                    return EventResult::Consumed;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let res = self.editor_area.handle_event(event, eff_editor_rect);
                    self.process_editor_area_action();
                    self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                    // Sync editor gutter breakpoint clicks to debug session
                    if let Some(tab) = self.editor_area.model.current_group_ref().active_tab() {
                        let uri = tab.uri.clone();
                        if let Some(editor) = self.editor_area.active_editor_mut() {
                            if let Some(rustcode_editor::EditorGutterAction::BreakpointToggled {
                                line,
                                added,
                            }) = editor.last_gutter_action.take()
                            {
                                if added {
                                    self.debug_sidebar.session.toggle_breakpoint(&uri, line as u32);
                                } else if let Some(bps) =
                                    self.debug_sidebar.session.breakpoints.get_mut(&uri)
                                {
                                    bps.retain(|b| b.line != line as u32);
                                }
                                self.last_action = Some(WorkbenchAction::DebugAction(
                                    DebugViewAction::ToggleBreakpoint {
                                        path: uri,
                                        line: line as u32,
                                    },
                                ));
                            }
                        }
                    }
                    res
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::KeyDown(key) => {
                // Global Debug shortcuts: F5, F10, F11, Shift+F11, Shift+F5, Ctrl+Shift+F5
                match key.key {
                    KeyCode::F5 | KeyCode::F10 | KeyCode::F11 => {
                        let res = self.debug_toolbar.handle_event(event, regions.editor_area);
                        if let Some(act) = self.debug_toolbar.last_action.take() {
                            self.last_action = Some(WorkbenchAction::DebugToolbar(act));
                            return EventResult::Consumed;
                        }
                        if res == EventResult::Consumed {
                            return res;
                        }
                    }
                    _ => {}
                }

                match self.focused_region {
                    FocusedRegion::Editor => {
                        let eff_editor_rect = regions.editor_area;
                        if let Some(res) = self.try_route_special_editor_tab(event, eff_editor_rect)
                        {
                            return res;
                        }
                        let res = self.editor_area.handle_event(event, eff_editor_rect);
                        self.process_editor_area_action();
                        self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                        res
                    }
                    FocusedRegion::Sidebar => {
                        if self.secondary_sidebar_focused && self.layout.secondary_sidebar_visible {
                            let (_, _, _, content_rect) =
                                self.secondary_sidebar_rects(regions.secondary_sidebar);
                            let view_id = self.layout.active_secondary_sidebar_view.clone();
                            self.handle_placed_view_event(&view_id, event, content_rect, false)
                        } else {
                            let view_id = self.layout.active_sidebar_view.clone();
                            self.handle_placed_view_event(&view_id, event, regions.sidebar, true)
                        }
                    }
                    FocusedRegion::Panel => {
                        if !self.layout.panel_visible {
                            return EventResult::Ignored;
                        }
                        let content_rect = self.panel_content_rect(regions.panel);
                        let active_tab = self.layout.active_panel_tab.clone();
                        self.handle_placed_view_event(&active_tab, event, content_rect, false)
                    }
                    FocusedRegion::StatusBar => {
                        if !self.layout.status_bar_visible {
                            return EventResult::Ignored;
                        }
                        self.status_bar.set_focused(true);
                        self.status_bar.last_action = None;
                        let res = self.status_bar.handle_event_with_overlay(
                            event,
                            regions.status_bar,
                            bounds,
                        );
                        self.process_status_bar_actions();
                        res
                    }
                    FocusedRegion::ActivityBar => {
                        if !self.layout.is_activity_bar_effectively_visible() {
                            return EventResult::Ignored;
                        }
                        self.activity_bar.set_focused(true);
                        self.activity_bar.last_action = None;
                        let res = self.activity_bar.handle_event_with_overlay(
                            event,
                            regions.activity_bar,
                            bounds,
                        );
                        self.process_activity_bar_actions();
                        res
                    }
                    _ => EventResult::Ignored,
                }
            }
            InputEvent::KeyUp(_) => EventResult::Ignored,
            InputEvent::ScrollWheel(scroll) => {
                if self.layout.sidebar_visible && regions.sidebar.contains(scroll.position) {
                    let view_id = self.layout.active_sidebar_view.clone();
                    self.handle_placed_view_event(&view_id, event, regions.sidebar, true)
                } else if self.layout.secondary_sidebar_visible
                    && regions.secondary_sidebar.contains(scroll.position)
                {
                    let (_, _, _, content_rect) =
                        self.secondary_sidebar_rects(regions.secondary_sidebar);
                    if !content_rect.contains(scroll.position) {
                        return EventResult::Ignored;
                    }
                    let view_id = self.layout.active_secondary_sidebar_view.clone();
                    self.handle_placed_view_event(&view_id, event, content_rect, false)
                } else if self.layout.panel_visible && regions.panel.contains(scroll.position) {
                    let content_rect = self.panel_content_rect(regions.panel);
                    if !content_rect.contains(scroll.position) {
                        return EventResult::Ignored;
                    }
                    let active_tab = self.layout.active_panel_tab.clone();
                    self.handle_placed_view_event(&active_tab, event, content_rect, false)
                } else {
                    let eff_editor_rect = regions.editor_area;
                    if eff_editor_rect.contains(scroll.position) {
                        if let Some(res) = self.try_route_special_editor_tab(event, eff_editor_rect)
                        {
                            return res;
                        }
                        self.editor_area.handle_event(event, eff_editor_rect)
                    } else {
                        EventResult::Ignored
                    }
                }
            }
            InputEvent::MouseMove(mouse) => {
                let eff_editor_rect = regions.editor_area;
                if let Some(sash) = self.active_sash {
                    let _ = self.clear_editor_tab_hover(eff_editor_rect);
                    self.update_sash_drag(sash, mouse.position, bounds);
                    return EventResult::Consumed;
                }
                if self.explorer.drag_state.is_some() {
                    let _ = self.clear_editor_tab_hover(eff_editor_rect);
                    let _ = self.explorer.handle_event(event, regions.sidebar);
                    return EventResult::Consumed;
                }
                if self.search_view.is_dragging() {
                    let hover_res = self.clear_editor_tab_hover(eff_editor_rect);
                    let res = self.search_view.handle_event(event, regions.sidebar);
                    return if res == EventResult::Consumed || hover_res == EventResult::Consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    };
                }
                if self.scm_view.is_dragging_input() {
                    let _ = self.clear_editor_tab_hover(eff_editor_rect);
                    let _ = self.scm_view.handle_event(event, regions.sidebar);
                    return EventResult::Consumed;
                }
                if self.extensions_view.is_search_dragging() {
                    let hover_res = self.clear_editor_tab_hover(eff_editor_rect);
                    let res = self.extensions_view.handle_event(event, regions.sidebar);
                    self.process_extensions_action();
                    return if res == EventResult::Consumed || hover_res == EventResult::Consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    };
                }
                if self.layout.sidebar_visible
                    && matches!(
                        self.layout.active_sidebar_view.as_str(),
                        "search" | "workbench.view.search"
                    )
                    && (regions.sidebar.contains(mouse.position) || self.search_view.has_hover())
                {
                    let res = self.search_view.handle_event(event, regions.sidebar);
                    if regions.sidebar.contains(mouse.position) {
                        let hover_res = self.clear_editor_tab_hover(eff_editor_rect);
                        return if res == EventResult::Consumed || hover_res == EventResult::Consumed
                        {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        };
                    }
                }
                let dragging = self.editor_area.is_minimap_or_sash_dragging();
                if !dragging && eff_editor_rect.contains(mouse.position) {
                    if let Some(res) = self.try_route_special_editor_tab(event, eff_editor_rect) {
                        let hover_res = self.clear_editor_tab_hover(eff_editor_rect);
                        return if res == EventResult::Consumed || hover_res == EventResult::Consumed
                        {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        };
                    }
                }
                if dragging || eff_editor_rect.contains(mouse.position) {
                    self.editor_area.handle_event(event, eff_editor_rect)
                } else {
                    self.clear_editor_tab_hover(eff_editor_rect)
                }
            }
            InputEvent::MouseUp(mouse) => {
                if self.active_sash.take().is_some() {
                    return EventResult::Consumed;
                }
                if self.search_view.is_dragging() {
                    return self.search_view.handle_event(event, regions.sidebar);
                }
                if self.scm_view.is_dragging_input() {
                    let _ = self.scm_view.handle_event(event, regions.sidebar);
                    return EventResult::Consumed;
                }
                if self.extensions_view.is_search_dragging() {
                    let res = self.extensions_view.handle_event(event, regions.sidebar);
                    self.process_extensions_action();
                    return res;
                }
                let eff_editor_rect = regions.editor_area;
                if self.explorer.drag_state.is_some() {
                    if eff_editor_rect.contains(mouse.position) {
                        if let Some(drag) = self.explorer.take_active_drag() {
                            if !drag.is_dir {
                                if let Some(gid) = self
                                    .editor_area
                                    .group_id_at_point(eff_editor_rect, mouse.position)
                                {
                                    self.editor_area.focus_group(gid);
                                }
                                let uri = self
                                    .editor_area
                                    .find_open_tab_uri_for_path(&drag.source_path)
                                    .unwrap_or_else(|| {
                                        rustcode_platform::path_to_file_uri(&drag.source_path)
                                    });
                                let title = drag
                                    .source_path
                                    .file_name()
                                    .map_or("untitled", |n| n.to_str().unwrap_or(""));
                                self.open_path_in_editor(&uri, title, &drag.source_path, false);
                                self.focused_region = FocusedRegion::Editor;
                                self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                                self.last_action = Some(WorkbenchAction::OpenFile(drag.source_path));
                            }
                            return EventResult::Consumed;
                        }
                    }
                    let res = self.explorer.handle_event(event, regions.sidebar);
                    self.process_explorer_action();
                    return res;
                }
                let any_dragging = self.editor_area.is_minimap_or_sash_dragging();
                let res = if any_dragging || self.focused_region == FocusedRegion::Editor {
                    self.editor_area.handle_event(event, eff_editor_rect)
                } else {
                    EventResult::Ignored
                };
                self.editor_area.clear_all_minimap_dragging();
                if any_dragging {
                    EventResult::Consumed
                } else {
                    res
                }
            }
            InputEvent::ImeEnabled | InputEvent::ImeDisabled | InputEvent::ImePreedit { .. } => {
                match self.focused_region {
                    FocusedRegion::Editor => {
                        self.editor_area.handle_event(event, regions.editor_area)
                    }
                    FocusedRegion::Sidebar
                        if self.layout.sidebar_visible
                            && matches!(
                                self.layout.active_sidebar_view.as_str(),
                                "scm" | "workbench.view.scm"
                            ) =>
                    {
                        self.scm_view.handle_event(event, regions.sidebar)
                    }
                    FocusedRegion::Panel
                        if self.layout.panel_visible && self.layout.active_panel_tab == "terminal" =>
                    {
                        let content_rect = self.panel_content_rect(regions.panel);
                        self.terminal_panel.handle_event(event, content_rect)
                    }
                    FocusedRegion::Sidebar
                        if self.layout.sidebar_visible
                            && matches!(
                                self.layout.active_sidebar_view.as_str(),
                                "search" | "workbench.view.search"
                            ) =>
                    {
                        self.search_view.handle_event(event, regions.sidebar)
                    }
                    _ => EventResult::Ignored,
                }
            }
            InputEvent::ImeCommit(text) => match self.focused_region {
                FocusedRegion::Sidebar
                    if self.layout.sidebar_visible
                        && matches!(
                            self.layout.active_sidebar_view.as_str(),
                            "extensions" | "workbench.view.extensions"
                        )
                        && self.extensions_view.search_focused =>
                {
                    let res = self.extensions_view.handle_event(event, regions.sidebar);
                    self.process_extensions_action();
                    res
                }
                FocusedRegion::Editor => {
                    let res = self.editor_area.handle_event(event, regions.editor_area);
                    if res == EventResult::Consumed && !text.is_empty() {
                        self.editor_area.sync_breadcrumbs(Some(&self.workspace));
                    }
                    res
                }
                FocusedRegion::Sidebar
                    if self.layout.sidebar_visible
                        && matches!(
                            self.layout.active_sidebar_view.as_str(),
                            "scm" | "workbench.view.scm"
                        ) =>
                {
                    self.scm_view.handle_event(event, regions.sidebar)
                }
                FocusedRegion::Panel
                    if self.layout.panel_visible && self.layout.active_panel_tab == "terminal" =>
                {
                    let content_rect = self.panel_content_rect(regions.panel);
                    self.terminal_panel.handle_event(event, content_rect)
                }
                FocusedRegion::Sidebar
                    if self.layout.sidebar_visible
                        && matches!(
                            self.layout.active_sidebar_view.as_str(),
                            "search" | "workbench.view.search"
                        ) =>
                {
                    self.search_view.handle_event(event, regions.sidebar)
                }
                _ => EventResult::Ignored,
            },
        }
    }
}

/// Smallest rectangle around both, ignoring empty ones.
fn union_rects(a: Rect, b: Rect) -> Rect {
    match (a.is_finite_positive(), b.is_finite_positive()) {
        (true, true) => {
            let x = a.min_x().min(b.min_x());
            let y = a.min_y().min(b.min_y());
            Rect::from_xywh(
                x,
                y,
                a.max_x().max(b.max_x()) - x,
                a.max_y().max(b.max_y()) - y,
            )
        }
        (true, false) => a,
        _ => b,
    }
}

/// Paint `color` over the four corners of `card` outside a rounded rectangle of `radius`, so
/// square content looks clipped to it. Each corner is a clipped piece of one ring whose inner
/// edge follows the rounded rectangle.
fn push_corner_mask(scene: &mut Scene, card: Rect, radius: f32, color: Rgba) {
    let ring_w = radius;
    let ring = Rect::from_xywh(
        card.min_x() - ring_w,
        card.min_y() - ring_w,
        card.width() + ring_w * 2.0,
        card.height() + ring_w * 2.0,
    );
    for (x, y) in [
        (card.min_x(), card.min_y()),
        (card.max_x() - radius, card.min_y()),
        (card.min_x(), card.max_y() - radius),
        (card.max_x() - radius, card.max_y() - radius),
    ] {
        scene.push_clip(Rect::from_xywh(x, y, radius, radius));
        scene.push_finite_quad(
            Quad::new(ring)
                .with_border(color, ring_w)
                .with_corner_radius(radius + ring_w),
        );
        scene.pop_clip();
    }
}

/// The strip behind the Modern UI's panel and side bar tabs, with the line the tabs sit on.
fn push_part_tab_strip(scene: &mut Scene, strip: Rect, surface: Rgba, theme: &WorkbenchThemeStyles) {
    let bg = if theme.modern.pill_tabs {
        surface
    } else {
        theme.modern.tab_strip_bg
    };
    let line = if theme.modern.pill_tabs { 0.0 } else { 1.0 };
    scene.push_finite_quad(
        Quad::new(strip)
            .with_background(bg)
            .with_border_edges(theme.modern.card_border, Edges::new(0.0, 0.0, line, 0.0)),
    );
}

/// One Modern UI tab: the active one opens onto `surface` below it, or is a pill.
pub(crate) fn push_part_tab(
    scene: &mut Scene,
    tab: Rect,
    active: bool,
    hovered: bool,
    surface: Rgba,
    theme: &WorkbenchThemeStyles,
) {
    let modern = theme.modern;
    let radius = rustcode_platform::render::ModernUi::ITEM_RADIUS;
    if active && !modern.pill_tabs {
        scene.push_finite_quad(
            Quad::new(tab)
                .with_background(surface)
                .with_border_edges(modern.card_border, Edges::new(0.0, 1.0, 0.0, 1.0)),
        );
        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(tab.min_x(), tab.min_y(), tab.width(), 1.0))
                .with_background(modern.card_border),
        );
    } else if active || hovered {
        let pill_h = 24.0f32.min(tab.height());
        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(
                tab.min_x() + 2.0,
                tab.min_y() + (tab.height() - pill_h) * 0.5,
                (tab.width() - 4.0).max(0.0),
                pill_h,
            ))
            .with_background(if active {
                modern.item_active_bg
            } else {
                modern.item_hover_bg
            })
            .with_corner_radius(radius),
        );
    }
}

/// Three dots in the middle of a gap between two cards.
fn push_sash_grip(scene: &mut Scene, sash: Rect, theme: &WorkbenchThemeStyles) {
    let vertical = sash.height() > sash.width();
    let cx = sash.min_x() + sash.width() * 0.5;
    let cy = sash.min_y() + sash.height() * 0.5;
    for step in [-5.0f32, 0.0, 5.0] {
        let (x, y) = if vertical { (cx, cy + step) } else { (cx + step, cy) };
        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(x - 1.0, y - 1.0, 2.0, 2.0))
                .with_background(theme.modern.sash_grip)
                .with_corner_radius(1.0),
        );
    }
}

fn scope_accessible_ids(node: &mut AccessibleNode, scope: &str) {
    node.id = format!("{scope}{}", node.id);
    for child in &mut node.children {
        scope_accessible_ids(child, scope);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::PanelPosition;
    use rustcode_platform::render::codicon;
    use crate::quickinput::{CommandPalette, PaletteItem};

    #[test]
    fn test_workbench_view_layout_and_regions() {
        let wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let regions = wb.compute_regions(bounds);

        assert_eq!(regions.activity_bar.width(), 48.0);
        assert_eq!(regions.sidebar.width(), 280.0);
        assert_eq!(regions.status_bar.height(), 22.0);
        assert_eq!(regions.editor_area.width(), 1024.0 - 48.0 - 280.0);

        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene);

        assert!(!scene.quads().is_empty());
        assert!(scene.contains_text("Explorer"));
    }

    #[test]
    fn running_a_palette_command_puts_it_first_in_recently_used() {
        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let enter = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            rustcode_platform::render::KeyCode::Enter,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        for query in [">minimap", ">sidebar", ">minimap"] {
            let mut palette = CommandPalette::new();
            palette.set_items(vec![
                PaletteItem::command("view.sidebar", "Toggle Sidebar", Some("View".into()), None),
                PaletteItem::command("view.minimap", "Toggle Minimap", Some("View".into()), None),
            ]);
            palette.set_recent_commands(wb.command_palette_history.clone());
            palette.open_mode(crate::quickinput::QuickInputMode::Command);
            palette.set_query(query);
            wb.open_command_palette(CommandPaletteView::new(palette));
            wb.handle_event(&enter, bounds);
        }
        assert_eq!(
            wb.command_palette_history,
            vec!["view.minimap", "view.sidebar"]
        );
    }

    #[test]
    fn test_workbench_modal_command_palette_routing() {
        let mut wb = WorkbenchView::new();
        let mut palette = CommandPalette::new();
        palette.set_items(vec![PaletteItem::command(
            "workbench.action.toggleSidebar",
            "Toggle Sidebar",
            Some("View".to_string()),
            Some("Ctrl+B".to_string()),
        )]);

        wb.open_command_palette(CommandPaletteView::new(palette));
        assert!(wb.is_command_palette_open);

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Toggle Sidebar"));

        // Press Enter to execute command
        let enter_ev = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            rustcode_platform::render::KeyCode::Enter,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        let res = wb.handle_event(&enter_ev, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert!(!wb.is_command_palette_open);
        assert_eq!(
            wb.last_action,
            Some(WorkbenchAction::ExecuteCommand("workbench.action.toggleSidebar".to_string()))
        );
    }

    #[test]
    fn test_workbench_problems_panel_tabs_and_jump_to_location() {
        use rustcode_editor::cursor::{Position, Range};
        use rustcode_editor::viewmodel::EditorDiagnostic;

        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        wb.update_problems(
            "src/main.rs",
            vec![EditorDiagnostic::error(
                Range::new(Position::new(12, 4), Position::new(12, 10)),
                "cannot find value `x` in this scope",
            )
            .with_source("rust-analyzer")
            .with_code("E0425")],
        );

        // Status bar item was updated with count badge
        let left_items = wb.status_bar.model.left_items();
        let prob_item = left_items.iter().find(|i| i.id == "workbench.status.problems").unwrap();
        assert_eq!(prob_item.text, "$(error) 1  $(warning) 0");

        // Toggle panel on and switch to problems
        wb.layout.panel_visible = true;
        wb.layout.set_panel_tab("problems");

        let mut scene = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene);
        assert!(scene.glyph_runs().iter().any(|r| r.text == "1"), "count badge on the tab");
        assert!(scene.contains_text("main.rs"));
        assert!(scene.contains_text("cannot find value `x` in this scope"));

        // Click diagnostic row in panel to jump to location
        let regions = wb.compute_regions(bounds);
        let diag_click_pt = Point::new(regions.panel.min_x() + 40.0, regions.panel.min_y() + 26.0 + 24.0 + 22.0 + 5.0);
        let click_ev = InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
            diag_click_pt,
            rustcode_platform::render::MouseButton::Left,
        ));
        let res = wb.handle_event(&click_ev, bounds);
        assert_eq!(res, EventResult::Consumed);

        assert_eq!(
            wb.last_action,
            Some(WorkbenchAction::JumpToDiagnostic {
                uri: "src/main.rs".to_string(),
                line: 12,
                column: 4,
            })
        );
        assert_eq!(wb.focused_region, FocusedRegion::Editor);
    }

    #[test]
    fn test_workbench_gutter_breakpoint_sync_and_debug_console() {
        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Open file in editor area
        let file_path = "src/lib.rs";
        wb.editor_area.open_file(file_path, "lib.rs", "fn foo() {\n    let a = 1;\n    let b = 2;\n}\n", false);

        let regions = wb.compute_regions(bounds);
        let content_rect = wb.editor_area.content_rect(regions.editor_area);
        let gutter_click_x = content_rect.min_x() + 10.0;
        let gutter_click_y = content_rect.min_y() + font.line_height * 2.5; // Line 3
        let click_gutter = InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
            Point::new(gutter_click_x, gutter_click_y),
            rustcode_platform::render::MouseButton::Left,
        ));

        let res = wb.handle_event(&click_gutter, bounds);
        assert_eq!(res, EventResult::Consumed);

        // Verify breakpoint was synced to Debug session state
        assert!(wb.debug_sidebar.session.breakpoints.contains_key(file_path));
        let bps = &wb.debug_sidebar.session.breakpoints[file_path];
        assert_eq!(bps.len(), 1);
        assert_eq!(bps[0].line, 3);
        assert!(matches!(
            wb.last_action,
            Some(WorkbenchAction::DebugAction(DebugViewAction::ToggleBreakpoint { line: 3, .. }))
        ));

        // 2. Switch panel to debug console and evaluate expression
        wb.layout.panel_visible = true;
        wb.layout.set_panel_tab("debug_console");
        wb.focused_region = FocusedRegion::Panel;
        wb.debug_console.input_focused = true;
        wb.debug_console.input_text = "10 * 20".to_string();

        let enter_key = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Enter,
            rustcode_platform::keybindings::Modifiers::default(),
        ));
        let res_eval = wb.handle_event(&enter_key, bounds);
        assert_eq!(res_eval, EventResult::Consumed);
        assert_eq!(
            wb.last_action,
            Some(WorkbenchAction::DebugAction(DebugViewAction::EvaluateExpression {
                expression: "10 * 20".to_string()
            }))
        );

        // 3. SCM Status Message rendering on failed commit
        wb.layout.set_sidebar_view("scm");
        wb.scm_view = ScmView::new(rustcode_protocols::git::ScmRepository::sample_repository());
        wb.scm_view.commit_message.clear();
        let _ = wb.scm_view.execute_commit();
        assert!(wb.scm_view.status_message.is_some());

        let mut scm_scene = Scene::new();
        wb.scm_view.render(regions.sidebar, &theme, &font, &mut scm_scene);
        assert!(scm_scene.contains_text("Cannot commit empty message"));
    }

    #[test]
    fn test_workbench_view_extensions_sidebar_routing() {
        use crate::extensions_view::ExtensionsClickTarget;
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyEvent, MouseButton, MouseEvent, ScrollEvent};

        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Click ActivityBar slot 4 (Extensions)
        let slot4_pt = Point::new(24.0, 4.0 * 48.0 + 24.0);
        let click_ext = InputEvent::MouseDown(MouseEvent::new(slot4_pt, MouseButton::Left));
        assert_eq!(wb.handle_event(&click_ext, bounds), EventResult::Consumed);
        assert_eq!(wb.layout.active_sidebar_view, "extensions");
        assert!(wb.layout.sidebar_visible);

        // 2. Render -> EXTENSIONS rendered, NOT EXPLORER
        let mut scene = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Extensions"));
        assert!(!scene.contains_text("Explorer"));

        // 3. Also test "workbench.view.extensions" alias
        wb.layout.active_sidebar_view = "workbench.view.extensions".to_string();
        let mut scene_alias = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene_alias);
        assert!(scene_alias.contains_text("Extensions"));
        assert!(!scene_alias.contains_text("Explorer"));

        // 4. Click search box in sidebar -> focuses extensions_view search
        let search_rect = wb
            .extensions_view
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                ExtensionsClickTarget::SearchInput => Some(*r),
                _ => None,
            })
            .unwrap();
        let click_search = InputEvent::MouseDown(MouseEvent::new(
            Point::new(search_rect.min_x() + 6.0, search_rect.min_y() + 6.0),
            MouseButton::Left,
        ));
        assert_eq!(wb.handle_event(&click_search, bounds), EventResult::Consumed);
        assert_eq!(wb.focused_region, FocusedRegion::Sidebar);
        assert!(wb.extensions_view.search_focused);

        // 5. Type "rust" -> updates extensions_view.search_query & emits ExtensionsAction
        for ch in "rust".chars() {
            let key_ev = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none()));
            assert_eq!(wb.handle_event(&key_ev, bounds), EventResult::Consumed);
        }
        assert_eq!(wb.extensions_view.search_query, "rust");
        assert_eq!(
            wb.last_action,
            Some(WorkbenchAction::ExtensionsAction(
                ExtensionsViewAction::Search("rust".to_string())
            ))
        );

        // 6. ScrollWheel inside sidebar -> clears filter first so list is scrollable, re-renders, scrolls extensions_view
        wb.extensions_view.apply_search_query("");
        wb.render(bounds, &theme, &font, &mut Scene::new());
        let regions = wb.compute_regions(bounds);
        // Use small bounds height to guarantee scrollable overflow
        let small_bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 260.0);
        wb.render(small_bounds, &theme, &font, &mut Scene::new());
        let small_regions = wb.compute_regions(small_bounds);
        let scroll_ev = InputEvent::ScrollWheel(ScrollEvent::new(
            Point::new(
                small_regions.sidebar.min_x() + 20.0,
                small_regions.sidebar.min_y() + 100.0,
            ),
            0.0,
            -80.0,
        ));
        assert_eq!(
            wb.handle_event(&scroll_ev, small_bounds),
            EventResult::Consumed
        );
        assert!(wb.extensions_view.scroll_top > 0.0);
        assert!(wb.explorer.last_action.is_none());
        let _ = regions;
    }

    #[test]
    fn test_workbench_minimap_drag_forwarding_and_release() {
        use rustcode_platform::render::{MouseButton, MouseEvent, MouseMoveEvent};

        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let content: String = (0..200).map(|i| format!("let row_{} = {};\n", i, i)).collect();
        wb.editor_area
            .open_file("file:///workspace/big.rs", "big.rs", &content, false);

        let regions = wb.compute_regions(bounds);
        let content_rect = wb.editor_area.content_rect(regions.editor_area);
        let mm_rect = wb
            .editor_area
            .active_editor()
            .unwrap()
            .minimap_rect(content_rect)
            .unwrap();

        let down = InputEvent::MouseDown(MouseEvent::new(
            Point::new(mm_rect.min_x() + 20.0, mm_rect.max_y() - 30.0),
            MouseButton::Left,
        ));
        assert_eq!(wb.handle_event(&down, bounds), EventResult::Consumed);
        assert!(wb.editor_area.active_editor().unwrap().minimap_dragging);

        // Drag outside editor_area (into sidebar x=100) still updates scroll_top
        let drag_out = InputEvent::MouseMove(MouseMoveEvent {
            position: Point::new(100.0, mm_rect.min_y() + 20.0),
        });
        assert_eq!(wb.handle_event(&drag_out, bounds), EventResult::Consumed);

        // MouseUp outside editor_area ends minimap drag cleanly
        let up_out = InputEvent::MouseUp(MouseEvent::new(
            Point::new(100.0, mm_rect.min_y() + 20.0),
            MouseButton::Left,
        ));
        assert_eq!(wb.handle_event(&up_out, bounds), EventResult::Consumed);
        assert!(!wb.editor_area.active_editor().unwrap().minimap_dragging);
    }

    #[test]
    fn test_workbench_accessibility_tree_regions_focus_extensions_and_overlay() {
        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();

        wb.workspace = Workspace::from_folder(PathBuf::from("/workspace"));
        wb.editor_area.open_file(
            "file:///workspace/src/main.rs",
            "main.rs",
            "pub fn main() {\n    let x = 1;\n}\n",
            false,
        );
        wb.editor_area.sync_breadcrumbs(Some(&wb.workspace));

        let tree = wb.accessibility_tree(bounds, &font);
        assert_eq!(tree.root.role, AccessibleRole::Window);
        assert!(!tree.find_by_role(AccessibleRole::Toolbar).is_empty());
        assert!(!tree.find_by_role(AccessibleRole::Sidebar).is_empty());
        assert!(!tree.find_by_role(AccessibleRole::TabList).is_empty());
        assert!(!tree.find_by_role(AccessibleRole::Tab).is_empty());
        assert!(!tree.find_by_role(AccessibleRole::Breadcrumb).is_empty());
        assert!(!tree.find_by_role(AccessibleRole::BreadcrumbItem).is_empty());
        assert!(!tree.find_by_role(AccessibleRole::TextEditor).is_empty());
        assert!(!tree.find_by_role(AccessibleRole::ScrollBar).is_empty());
        assert!(!tree.find_by_role(AccessibleRole::StatusBar).is_empty());

        let focused = tree.focused_node().unwrap();
        assert_eq!(focused.role, AccessibleRole::TextEditor);

        // Switching focus to Sidebar -> Extensions view shows Extensions Search & Lists
        wb.layout.set_sidebar_view("workbench.view.extensions");
        wb.focused_region = FocusedRegion::Sidebar;
        wb.extensions_view.search_focused = true;
        let ext_tree = wb.accessibility_tree(bounds, &font);
        assert!(ext_tree.find_by_id("workbench.sidebar.extensions.search").is_some());
        assert!(ext_tree.find_by_id("workbench.sidebar.extensions.marketplace").is_some());
        assert_eq!(
            ext_tree.focused_node().unwrap().id,
            "workbench.sidebar.extensions.search"
        );

        // Opening CommandPalette -> Dialog & TextInput receive focus and win hit_test
        let mut palette = CommandPalette::new();
        palette.set_items(vec![PaletteItem::command("test.cmd", "Test Cmd", None, None)]);
        wb.open_command_palette(CommandPaletteView::new(palette));
        let pal_tree = wb.accessibility_tree(bounds, &font);
        assert!(!pal_tree.find_by_role(AccessibleRole::Dialog).is_empty());
        assert_eq!(pal_tree.focused_node().unwrap().id, "commandPalette.input");

        let regions = wb.compute_regions(bounds);
        let hit = pal_tree
            .hit_test(Point::new(
                regions.command_palette.min_x() + 20.0,
                regions.command_palette.min_y() + 16.0,
            ))
            .unwrap();
        assert_eq!(hit.id, "commandPalette.input");
    }

    #[test]
    fn test_minimap_drag_cleared_when_command_palette_opens_mid_drag() {
        use rustcode_platform::render::{MouseButton, MouseEvent, MouseMoveEvent};

        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let content: String = (0..200).map(|i| format!("let row_{} = {};\n", i, i)).collect();
        wb.editor_area
            .open_file("file:///workspace/big.rs", "big.rs", &content, false);

        let regions = wb.compute_regions(bounds);
        let content_rect = wb.editor_area.content_rect(regions.editor_area);
        let mm_rect = wb
            .editor_area
            .active_editor()
            .unwrap()
            .minimap_rect(content_rect)
            .unwrap();

        let down = InputEvent::MouseDown(MouseEvent::new(
            Point::new(mm_rect.min_x() + 20.0, mm_rect.max_y() - 30.0),
            MouseButton::Left,
        ));
        assert_eq!(wb.handle_event(&down, bounds), EventResult::Consumed);
        assert!(wb.editor_area.active_editor().unwrap().minimap_dragging);

        // Open Command Palette mid-drag, send MouseUp, then close Command Palette
        let mut palette = CommandPalette::new();
        palette.set_items(vec![PaletteItem::command("test.cmd", "Test Cmd", None, None)]);
        wb.open_command_palette(CommandPaletteView::new(palette));
        assert!(!wb.editor_area.active_editor().unwrap().minimap_dragging);

        // Even if minimap_dragging was active when palette intercepted MouseUp, MouseUp clears it
        wb.editor_area.active_editor_mut().unwrap().minimap_dragging = true;
        let up = InputEvent::MouseUp(MouseEvent::new(
            Point::new(mm_rect.min_x() + 20.0, mm_rect.min_y() + 10.0),
            MouseButton::Left,
        ));
        let _ = wb.handle_event(&up, bounds);
        assert!(!wb.editor_area.active_editor().unwrap().minimap_dragging);

        wb.close_command_palette();
        let scroll_before = wb.editor_area.active_editor().unwrap().scroll_top;
        let move_after = InputEvent::MouseMove(MouseMoveEvent {
            position: Point::new(mm_rect.min_x() + 20.0, mm_rect.min_y() + 5.0),
        });
        let _ = wb.handle_event(&move_after, bounds);
        assert_eq!(wb.editor_area.active_editor().unwrap().scroll_top, scroll_before);
    }

    #[test]
    fn test_minimap_drag_cleared_on_mouseup_after_tab_switch() {
        use rustcode_platform::render::{MouseButton, MouseEvent, MouseMoveEvent};

        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let content: String = (0..200).map(|i| format!("let row_{} = {};\n", i, i)).collect();
        wb.editor_area
            .open_file("file:///workspace/big.rs", "big.rs", &content, false);
        wb.editor_area
            .open_file("file:///workspace/other.rs", "other.rs", "fn other() {}\n", false);
        // Switch back to big.rs as active tab
        wb.editor_area
            .open_file("file:///workspace/big.rs", "big.rs", &content, false);

        let regions = wb.compute_regions(bounds);
        let content_rect = wb.editor_area.content_rect(regions.editor_area);
        let mm_rect = wb
            .editor_area
            .active_editor()
            .unwrap()
            .minimap_rect(content_rect)
            .unwrap();

        let down = InputEvent::MouseDown(MouseEvent::new(
            Point::new(mm_rect.min_x() + 20.0, mm_rect.max_y() - 30.0),
            MouseButton::Left,
        ));
        assert_eq!(wb.handle_event(&down, bounds), EventResult::Consumed);
        assert!(wb.editor_area.editors["file:///workspace/big.rs"].minimap_dragging);

        // Switch active tab mid-drag (e.g., via keybinding opening settings or another tab)
        wb.open_settings(None);
        assert_eq!(
            wb.editor_area.model.current_group_ref().active_tab().unwrap().uri,
            "rustcode://settings"
        );
        assert!(wb.editor_area.editors["file:///workspace/big.rs"].minimap_dragging);

        // Release MouseUp while Settings tab is active
        let up = InputEvent::MouseUp(MouseEvent::new(
            Point::new(mm_rect.min_x() + 20.0, mm_rect.min_y() + 10.0),
            MouseButton::Left,
        ));
        assert_eq!(wb.handle_event(&up, bounds), EventResult::Consumed);
        assert!(!wb.editor_area.editors["file:///workspace/big.rs"].minimap_dragging);

        // Switching back to big.rs and moving mouse must NOT scroll
        wb.editor_area.model.current_group().active_tab_index = Some(0);
        let scroll_before = wb.editor_area.active_editor().unwrap().scroll_top;
        let move_after = InputEvent::MouseMove(MouseMoveEvent {
            position: Point::new(mm_rect.min_x() + 20.0, mm_rect.min_y() + 5.0),
        });
        let _ = wb.handle_event(&move_after, bounds);
        assert_eq!(wb.editor_area.active_editor().unwrap().scroll_top, scroll_before);
    }

    #[test]
    fn test_extensions_accessibility_tree_matches_shared_layout_with_many_items_and_collapse() {
        use crate::extensions_view::InstalledExtensionItem;

        let mut wb = WorkbenchView::new();
        wb.layout.set_sidebar_view("workbench.view.extensions");
        for i in 0..4 {
            wb.extensions_view.installed.push(InstalledExtensionItem {
                id: format!("pub.ext{}", i),
                publisher: "pub".to_string(),
                name: format!("ext{}", i),
                version: "1.0.0".to_string(),
                display_name: format!("Ext {}", i),
                description: "Test extension".to_string(),
                enabled: true,
                root_dir: PathBuf::from(format!("/tmp/ext{}", i)),
            });
        }

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let regions = wb.compute_regions(bounds);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        wb.render(bounds, &theme, &font, &mut Scene::new());
        // With extensions installed, the marketplace section is there for searches only.
        assert!(wb.extensions_view.compute_layout(regions.sidebar).marketplace_rows.is_empty());
        wb.extensions_view.search_query = "e".to_string();
        let layout = wb.extensions_view.compute_layout(regions.sidebar);
        let tree = wb.accessibility_tree(bounds, &font);

        // Installed items >2 shift marketplace list & items cleanly in both layout and accessibility tree
        let third_node = tree.find_by_id("extensions.installed.pub.ext3").unwrap();
        assert_eq!(
            third_node.bounds,
            layout.installed_rows[3].1.intersect(&layout.body_rect).unwrap()
        );
        let mkt_list = tree.find_by_id("workbench.sidebar.extensions.marketplace").unwrap();
        assert_eq!(mkt_list.bounds, layout.marketplace_list_rect);

        let first_mkt = &layout.marketplace_rows[0];
        let mkt_item_node = tree
            .find_by_id(&format!("extensions.marketplace.{}", first_mkt.0))
            .unwrap();
        assert_eq!(
            mkt_item_node.bounds,
            first_mkt.1.intersect(&layout.body_rect).unwrap()
        );

        // Collapsing installed section hides installed rows and shifts marketplace up identically
        wb.extensions_view.installed_collapsed = true;
        wb.render(bounds, &theme, &font, &mut Scene::new());
        let collapsed_layout = wb.extensions_view.compute_layout(regions.sidebar);
        let collapsed_tree = wb.accessibility_tree(bounds, &font);

        assert!(collapsed_tree.find_by_id("extensions.installed.pub.ext0").is_none());
        let collapsed_mkt_list = collapsed_tree
            .find_by_id("workbench.sidebar.extensions.marketplace")
            .unwrap();
        assert_eq!(collapsed_mkt_list.bounds, collapsed_layout.marketplace_list_rect);
        assert!(
            collapsed_mkt_list.bounds.min_y() < mkt_list.bounds.min_y(),
            "collapsing installed should shift marketplace list upward"
        );
    }

    #[test]
    fn test_workbench_and_window_non_finite_bounds_extensions_and_palette_no_panic_no_nan() {
        use crate::window::WorkbenchWindow;
        use rustcode_platform::render::{SceneNode, Size};

        let mut win = WorkbenchWindow::default();
        win.view.layout.sidebar_visible = true;
        win.view.layout.set_sidebar_view("extensions");
        win.open_command_palette();

        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for bad_bounds in [
            Rect::new(Point::new(f32::NAN, f32::NAN), Size::new(1024.0, 768.0)),
            Rect::new(Point::zero(), Size::new(f32::NAN, 768.0)),
            Rect::new(Point::zero(), Size::new(1024.0, f32::NAN)),
            Rect::from_xywh(0.0, 0.0, f32::INFINITY, 768.0),
            Rect::from_xywh(f32::NEG_INFINITY, 0.0, 1024.0, 768.0),
        ] {
            let mut scene = Scene::new();
            win.view.render(bad_bounds, &theme, &font, &mut scene);
            assert!(scene.nodes().is_empty());

            let tree = win.accessibility_tree(bad_bounds);
            for node in tree.to_flat_list() {
                assert!(
                    node.bounds.is_finite(),
                    "non-finite accessibility node bounds for {}: {:?}",
                    node.id,
                    node.bounds
                );
            }
        }

        // Verify valid render produces balanced clips and finite primitives when extensions + palette active
        let valid_bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let mut scene = Scene::new();
        win.view.render(valid_bounds, &theme, &font, &mut scene);
        let mut clip_depth = 0isize;
        for node in scene.nodes() {
            match node {
                SceneNode::PushClip(r) => {
                    clip_depth += 1;
                    assert!(r.is_finite());
                }
                SceneNode::PopClip => {
                    clip_depth -= 1;
                    assert!(clip_depth >= 0);
                }
                SceneNode::Quad(q) => assert!(q.bounds.is_finite()),
                SceneNode::Shadow(s) => assert!(s.bounds.is_finite()),
                SceneNode::RoundedShadow(rs) => assert!(rs.shadow.bounds.is_finite()),
                SceneNode::Image(img) => assert!(img.bounds.is_finite()),
                SceneNode::Path(p) => {
                    assert!(p.points.iter().all(|pt| pt.x.is_finite() && pt.y.is_finite()));
                }
                SceneNode::PushTransform(t) => assert!(t.m.iter().all(|v| v.is_finite())),
                SceneNode::PopTransform => {}
                SceneNode::GlyphRun(g) => {
                    assert!(g.origin.x.is_finite() && g.origin.y.is_finite());
                    assert!(g.bounds.is_finite());
                }
            }
        }
        assert_eq!(clip_depth, 0);
    }

    #[test]
    fn test_window_dispatch_webview_non_finite_scroll_and_f32_max_font_render_safe() {
        use crate::window::WorkbenchWindow;
        use rustcode_ext_host::webview::WebviewOptions;
        use rustcode_platform::render::{SceneNode, ScrollEvent};

        let assert_scene_finite = |scene: &Scene, label: &str| {
            let mut clip_depth = 0isize;
            for node in scene.nodes() {
                match node {
                    SceneNode::PushClip(r) => {
                        clip_depth += 1;
                        assert!(r.is_finite(), "{}: non-finite PushClip {:?}", label, r);
                    }
                    SceneNode::PopClip => {
                        clip_depth -= 1;
                        assert!(clip_depth >= 0, "{}: clip stack underflow", label);
                    }
                    SceneNode::Quad(q) => {
                        assert!(q.bounds.is_finite(), "{}: non-finite Quad {:?}", label, q.bounds);
                    }
                    SceneNode::Shadow(s) => {
                        assert!(s.bounds.is_finite(), "{}: non-finite Shadow {:?}", label, s.bounds);
                    }
                    SceneNode::RoundedShadow(rs) => {
                        assert!(
                            rs.shadow.bounds.is_finite(),
                            "{}: non-finite RoundedShadow {:?}",
                            label,
                            rs.shadow.bounds
                        );
                    }
                    SceneNode::Image(img) => {
                        assert!(img.bounds.is_finite(), "{}: non-finite Image {:?}", label, img.bounds);
                    }
                    SceneNode::Path(p) => {
                        assert!(p.points.iter().all(|pt| pt.x.is_finite() && pt.y.is_finite()));
                    }
                    SceneNode::PushTransform(t) => {
                        assert!(t.m.iter().all(|v| v.is_finite()));
                    }
                    SceneNode::PopTransform => {}
                    SceneNode::GlyphRun(g) => {
                        assert!(
                            g.origin.x.is_finite() && g.origin.y.is_finite(),
                            "{}: non-finite GlyphRun origin {:?}",
                            label,
                            g.origin
                        );
                        assert!(
                            g.bounds.is_finite(),
                            "{}: non-finite GlyphRun bounds {:?}",
                            label,
                            g.bounds
                        );
                    }
                }
            }
            assert_eq!(clip_depth, 0, "{}: unbalanced clip stack", label);
        };

        // 1. WorkbenchWindow::dispatch_event with active webview tab + Inf/NaN ScrollWheel
        let mut win = WorkbenchWindow::default();
        win.view.editor_area.open_webview(
            "wv_1",
            "Preview",
            "testPreview",
            "<h1>Hello</h1><p>World</p><button>Action</button>",
            WebviewOptions::default(),
            None,
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for bad_dy in [f32::INFINITY, f32::NAN, f32::NEG_INFINITY] {
            win.dispatch_event(
                &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(500.0, 300.0), 0.0, bad_dy)),
                bounds,
            );
            let wv = win.view.editor_area.webviews.get("wv_1").unwrap();
            assert!(wv.scroll_top.is_finite(), "scroll_top poisoned for dy={}", bad_dy);
        }

        let mut wv_scene = Scene::new();
        win.view.render(bounds, &theme, &font, &mut wv_scene);
        assert_scene_finite(&wv_scene, "webview_after_bad_scroll");
        assert!(wv_scene.contains_text("Hello"));

        // ProblemsPanel inside WorkbenchWindow with NEG_INFINITY ScrollWheel
        let mut panel_scene = Scene::new();
        win.view.layout.panel_visible = true;
        win.view.problems_panel.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(500.0, 650.0), 0.0, f32::NEG_INFINITY)),
            Rect::from_xywh(0.0, 550.0, 1024.0, 200.0),
        );
        assert!(win.view.problems_panel.scroll_top.is_finite());
        win.view.render(bounds, &theme, &font, &mut panel_scene);
        assert_scene_finite(&panel_scene, "problems_after_neg_inf_scroll");

        // 2. f32::MAX FontMetrics rejected cleanly by is_finite_font across Layer 3 views
        let max_font = FontMetrics {
            font_family: "monospace".to_string(),
            font_size: f32::MAX,
            line_height: f32::MAX,
            char_width: f32::MAX,
            ascent: f32::MAX,
            descent: 0.0,
            ..FontMetrics::default_monospace()
        };
        assert!(!max_font.is_finite());

        let mut ext_view = crate::extensions_view::ExtensionsSidebarView::new();
        let mut ext_scene = Scene::new();
        ext_view.search_query = "rust".to_string();
        ext_view.render(bounds, &theme, &max_font, &mut ext_scene);
        assert_scene_finite(&ext_scene, "extensions_max_font");

        let settings_view = crate::settings_ui::SettingsUiView::default();
        let mut settings_scene = Scene::new();
        settings_view.render(bounds, &theme, &max_font, &mut settings_scene);
        assert_scene_finite(&settings_scene, "settings_max_font");

        let mut palette = crate::quickinput::CommandPalette::new();
        palette.set_items(vec![crate::quickinput::PaletteItem::command(
            "workbench.action.openSettings",
            "Open Settings",
            None,
            None,
        )]);
        let palette_view = crate::quickinput::CommandPaletteView::new(palette);
        let mut palette_scene = Scene::new();
        palette_view.render(bounds, &theme, &max_font, &mut palette_scene);
        assert_scene_finite(&palette_scene, "palette_max_font");

        win.view.layout.sidebar_visible = true;
        win.view.layout.set_sidebar_view("extensions");
        win.open_command_palette();
        let mut wb_scene = Scene::new();
        win.view.render(bounds, &theme, &max_font, &mut wb_scene);
        assert_scene_finite(&wb_scene, "workbench_max_font");
    }

    /// Hand-test note P7: the terminal actions live in the panel title bar, right of the view
    /// tabs, so the terminal has no toolbar row of its own.
    #[test]
    fn terminal_actions_sit_in_the_panel_title_bar() {
        use crate::terminal_panel::TerminalClickTarget;
        use rustcode_platform::render::{MouseEvent, MouseMoveEvent};

        let mut view = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        view.layout.set_panel_tab("terminal");
        let regions = view.compute_regions(bounds);
        let title_row = Rect::from_xywh(
            regions.panel.min_x(),
            regions.panel.min_y(),
            regions.panel.width(),
            26.0,
        );
        let content = view.panel_content_rect(regions.panel);

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let tabs = view.panel_tab_bounds.read().clone();
        let tabs_end = tabs
            .iter()
            .filter(|(id, _)| id != "maximize" && id != "close")
            .map(|(_, r)| r.max_x())
            .fold(f32::MIN, f32::max);
        let maximize = tabs.iter().find(|(id, _)| id == "maximize").unwrap().1;
        let targets = view.terminal_panel.click_targets.read().clone();
        let find = |want: TerminalClickTarget| {
            targets
                .iter()
                .find(|(_, t)| *t == want)
                .map(|(r, _)| *r)
                .unwrap()
        };
        for btn in [
            TerminalClickTarget::NewButton,
            TerminalClickTarget::ProfileDropdownButton,
            TerminalClickTarget::SplitButton,
            TerminalClickTarget::KillButton,
            TerminalClickTarget::MoreActionsButton,
        ] {
            let r = find(btn.clone());
            assert!(
                title_row.contains(Point::new(r.min_x() + 1.0, r.min_y() + 1.0)),
                "{btn:?} at {r:?} is not in the panel title bar"
            );
            assert!(r.min_x() > tabs_end && r.max_x() <= maximize.min_x(), "{btn:?}");
        }
        // The terminal itself starts right under the title bar.
        let pane = targets
            .iter()
            .find_map(|(r, t)| matches!(t, TerminalClickTarget::FocusPane(_)).then_some(*r))
            .unwrap();
        assert_eq!(pane.min_y(), content.min_y());
        // One terminal: its name shows in the title bar.
        let title = view
            .terminal_panel
            .manager
            .active_terminal()
            .unwrap()
            .display_title()
            .to_string();
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.trim() == title && title_row.contains(r.origin)));

        // Hover shows the shared toolbar highlight and tooltip; a click runs the action.
        let new_rect = find(TerminalClickTarget::NewButton);
        let new_pt = Point::new(
            new_rect.min_x() + new_rect.width() / 2.0,
            new_rect.min_y() + new_rect.height() / 2.0,
        );
        view.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent { position: new_pt }),
            bounds,
        );
        assert_eq!(view.cursor_shape_at(new_pt, bounds), CursorShape::Pointer);
        view.poll_tooltip(std::time::Instant::now() + std::time::Duration::from_secs(1));
        assert_eq!(
            view.pointer_hover.tooltip.visible_text(),
            Some("New Terminal (Ctrl+Shift+`)")
        );
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(new_pt, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(view.terminal_panel.manager.tabs().len(), 2);
        assert_eq!(view.layout.active_panel_tab, "terminal");
    }

    #[test]
    fn test_workbench_panel_terminal_and_output_routing_and_accessibility() {
        use rustcode_platform::accessibility::AccessibleRole;
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyEvent, ScrollEvent};

        let mut view = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        view.layout.set_panel_tab("terminal");
        view.focused_region = FocusedRegion::Panel;

        for ch in "echo wb_term".chars() {
            assert_eq!(
                view.handle_event(
                    &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                    bounds,
                ),
                EventResult::Consumed
            );
        }
        assert_eq!(
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
                bounds,
            ),
            EventResult::Consumed
        );

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("wb_term"));

        let tree = view.accessibility_tree(bounds, &font);
        assert!(tree.find_by_id("workbench.panel.terminal").is_some());
        let focused = tree.focused_node().unwrap();
        assert!(focused.id.starts_with("terminal.pane."));
        assert_eq!(focused.role, AccessibleRole::TextInput);

        // Switch to Output tab and test ScrollWheel routing inside regions.panel
        view.layout.set_panel_tab("output");
        view.output_panel.ensure_channel("out_1", "Build");
        for i in 0..40 {
            view.output_panel
                .append_line("out_1", &format!("wb_out_{:02}", i));
        }
        let mut out_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut out_scene);
        assert!(out_scene.contains_text("wb_out_39"));

        let regions = view.compute_regions(bounds);
        let panel_scroll_pt = Point::new(
            regions.panel.min_x() + 100.0,
            regions.panel.min_y() + 60.0,
        );
        assert_eq!(
            view.handle_event(
                &InputEvent::ScrollWheel(ScrollEvent::new(panel_scroll_pt, 0.0, 2000.0)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(!view.output_panel.auto_scroll);

        let out_tree = view.accessibility_tree(bounds, &font);
        assert!(out_tree.find_by_id("workbench.panel.output").is_some());

        view.toggle_panel();
        assert!(!view.layout.panel_visible);
        assert_eq!(view.focused_region, FocusedRegion::Editor);
    }

    /// Hand-test bug C2: splitting shows the same file in two groups; the accessibility tree
    /// must still have one node per id, or AccessKit panics and the app closes.
    #[test]
    fn test_split_same_file_accessibility_ids_are_unique() {
        let mut view = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1400.0, 900.0);
        let font = FontMetrics::default_monospace();
        view.editor_area
            .open_file("file:///demo/main.rs", "main.rs", "fn main() {}\n", false);
        view.editor_area
            .split_active_group(crate::editor_area::SplitDirection::Horizontal);
        assert!(view.editor_area.model.groups.len() > 1);

        fn collect<'a>(node: &'a AccessibleNode, out: &mut Vec<&'a str>) {
            out.push(&node.id);
            for c in &node.children {
                collect(c, out);
            }
        }
        let tree = view.accessibility_tree(bounds, &font);
        let mut ids = Vec::new();
        collect(&tree.root, &mut ids);
        let mut seen = std::collections::HashSet::new();
        for id in &ids {
            assert!(seen.insert(*id), "duplicate accessibility id {id}");
        }
        let editors = ids
            .iter()
            .filter(|id| id.ends_with("workbench.editor.text.file:///demo/main.rs"))
            .count();
        assert_eq!(editors, 2);
    }

    #[test]
    fn test_workbench_split_editor_accessibility_tree_and_gutter_breakpoint() {
        use crate::editor_area::SplitDirection;
        use rustcode_platform::render::{MouseButton, MouseEvent};

        let mut view = WorkbenchView::new();
        view.layout.sidebar_visible = false;
        view.layout.panel_visible = false;
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);
        let font = FontMetrics::default_monospace();

        view.editor_area
            .open_file("file:///demo/main.rs", "main.rs", "fn main() {\n    let x = 1;\n}\n", false);
        let gid1 = view.editor_area.split_active_group(SplitDirection::Horizontal);
        view.editor_area
            .open_file("file:///demo/other.rs", "other.rs", "fn other() {}\n", false);

        // Diagnostic updates propagate to all split editors for the URI
        view.update_problems(
            "file:///demo/main.rs",
            vec![rustcode_editor::viewmodel::EditorDiagnostic::error(
                rustcode_editor::Range::new(
                    rustcode_editor::Position::new(0, 0),
                    rustcode_editor::Position::new(0, 2),
                ),
                "err",
            )],
        );
        assert_eq!(
            view.editor_area
                .editor_for_group(0, "file:///demo/main.rs")
                .unwrap()
                .diagnostics
                .len(),
            1
        );

        let tree = view.accessibility_tree(bounds, &font);
        assert!(tree.find_by_id("workbench.editorGroup.0").is_some());
        assert!(tree
            .find_by_id(&format!("workbench.editorGroup.{}", gid1))
            .is_some());
        let focused = tree.focused_node().unwrap();
        assert_eq!(focused.id, "workbench.editor.text.file:///demo/other.rs");

        // Gutter breakpoint click inside split group 1
        let regions = view.compute_regions(bounds);
        let rects = view.editor_area.model.compute_group_rects(regions.editor_area);
        let r1 = rects.iter().find(|(id, _)| *id == gid1).unwrap().1;
        let content_r1 = view.editor_area.content_rect_for_group(gid1, r1);
        let gutter_click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(content_r1.min_x() + 6.0, content_r1.min_y() + 6.0),
            MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&gutter_click, bounds), EventResult::Consumed);
        assert!(view
            .debug_sidebar
            .session
            .breakpoints
            .get("file:///demo/other.rs")
            .is_some_and(|bps| !bps.is_empty()));
    }

    #[test]
    fn test_workbench_palette_open_file_dedups_uri_and_clamps_utf16_column() {
        use crate::quickinput::{CommandPalette, PaletteItem, PaletteItemKind};

        let tmp = std::env::temp_dir().join(format!("rc_wb_open_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let file_path = tmp.join("utf16.txt");
        std::fs::write(&file_path, "line0\n🚀x\nline2\n").unwrap();
        let uri = rustcode_platform::path_to_file_uri(&file_path);

        let mut view = WorkbenchView::new();
        view.editor_area
            .open_file(&uri, "utf16.txt", "line0\n🚀x\nline2\n", false);

        // Open same path via PaletteAction::OpenFile with 1-based line=2, col=99999
        let mut palette = CommandPalette::new();
        palette.set_items(vec![PaletteItem {
            command_id: "open:u".to_string(),
            label: "utf16.txt".to_string(),
            category: None,
            keybinding: None,
            path: Some(file_path.clone()),
            line: Some(2),
            column: Some(99999),
            item_kind: PaletteItemKind::File,
        }]);
        palette.open_mode(QuickInputMode::File);
        view.open_command_palette(CommandPaletteView::new(palette));

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let enter_ev = InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
            KeyCode::Enter,
            rustcode_platform::keybindings::Modifiers::none(),
        ));
        assert_eq!(view.handle_event(&enter_ev, bounds), EventResult::Consumed);

        // Did NOT duplicate tab
        assert_eq!(view.editor_area.model.current_group_ref().tabs.len(), 1);
        // Clamped to line 1, UTF-16 col 3 ("🚀x")
        assert_eq!(
            view.editor_area.active_editor().unwrap().primary_position(),
            rustcode_editor::Position::new(1, 3)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_workbench_view_testing_sidebar_routing_and_overlays() {
        use rustcode_ext_host::testing::ExtHostTestManager;
        use rustcode_ext_host::window::{
            ExtNotificationState, ExtPromptKind, ExtPromptState, NotificationActionItem,
            NotificationSeverity,
        };
        use rustcode_platform::render::{MouseButton, MouseEvent};
        use serde_json::json;

        let tmp = std::env::temp_dir().join(format!("rc_wb_m3_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();
        let spec_path = tmp.join("spec.rs");
        std::fs::write(&spec_path, "#[test]\nfn demo_test() {}\n").unwrap();
        let spec_uri = rustcode_platform::path_to_file_uri(&spec_path);

        let mut view = WorkbenchView::new();
        let mgr = ExtHostTestManager::new();
        mgr.handle_rpc_call(
            "tests.createController",
            &json!({ "id": "c1", "label": "Suite" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateItems",
            &json!({
                "controllerId": "c1",
                "items": [{ "id": "demo_test", "label": "demo_test", "uri": spec_uri }]
            }),
        )
        .unwrap();
        view.testing_view.sync_from_manager(&mgr);

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Click ActivityBar slot 5 -> activates testing sidebar
        let slot5 = Point::new(24.0, 5.0 * 48.0 + 24.0);
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(slot5, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(view.layout.active_sidebar_view, "testing");

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Testing"));
        assert!(scene.contains_text("demo_test"));

        // Clicking test item opens file in editor_area and emits OpenFile
        let tree = view.accessibility_tree(bounds, &font);
        let item_bounds = tree
            .find_by_role(AccessibleRole::TreeItem)
            .into_iter()
            .find(|n| n.name == "demo_test")
            .unwrap()
            .bounds;
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(
                    Point::new(item_bounds.min_x() + 10.0, item_bounds.min_y() + 8.0),
                    MouseButton::Left
                )),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(view.editor_area.active_editor().is_some());
        assert_eq!(view.last_action, Some(WorkbenchAction::OpenFile(spec_path)));

        // Non-blocking toast renders alongside modal prompt & prompt intercepts Escape
        view.notifications.sync_notifications(&[ExtNotificationState {
            id: "n1".to_string(),
            severity: NotificationSeverity::Info,
            message: "ToastMsg".to_string(),
            detail: None,
            modal: false,
            items: vec![NotificationActionItem {
                title: "OK".to_string(),
                is_close_affordance: false,
                raw: json!("OK"),
            }],
            selected_action: None,
            dismissed: false,
            resolved: false,
        }]);
        view.prompt_overlay.sync_prompts(&[ExtPromptState {
            id: "p1".to_string(),
            client_id: None,
            kind: ExtPromptKind::InputBox {
                prompt: Some("Enter val".to_string()),
                place_holder: None,
                value: None,
                password: false,
                title: None,
                has_validate_input: false,
                options: json!({}),
            },
            response: None,
            resolved: false,
        }]);

        let mut overlay_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut overlay_scene);
        assert!(overlay_scene.contains_text("ToastMsg"));
        assert!(overlay_scene.contains_text("Enter val"));

        assert_eq!(
            view.handle_event(
                &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                    KeyCode::Escape,
                    rustcode_platform::keybindings::Modifiers::none()
                )),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(!view.is_prompt_open());
        assert_eq!(
            view.last_action,
            Some(WorkbenchAction::PromptAction(PromptUiAction::Cancel {
                id: "p1".to_string()
            }))
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_workbench_view_no_sample_defaults_and_idle_debug_toolbar() {
        let wb = WorkbenchView::new();
        assert!(!wb.debug_toolbar.is_visible);
        assert!(!wb.debug_toolbar.is_running());
        assert!(!wb.debug_sidebar.session.is_active);
        assert!(wb.debug_sidebar.session.threads.is_empty());
        assert!(wb.debug_sidebar.session.call_stack.is_empty());
        assert!(wb.debug_sidebar.session.scopes.is_empty());
        assert!(wb.debug_sidebar.session.variables.is_empty());
        assert!(wb.debug_sidebar.session.breakpoints.is_empty());

        assert!(wb.scm_view.git_backend.is_none());
        assert!(wb.scm_view.branch_name().is_none());
        assert!(wb.scm_view.repo.staged.is_empty());
        assert!(wb.scm_view.repo.changes.is_empty());
        assert!(wb.scm_view.repo.untracked.is_empty());
        assert!(wb.scm_view.repo.commits.is_empty());
        assert!(wb
            .status_bar
            .model
            .item(crate::statusbar::STATUS_GIT_BRANCH_ID)
            .is_none());
    }

    #[test]
    fn test_workbench_scm_git_cli_and_statusbar_branch_readout() {
        let tmp =
            std::env::temp_dir().join(format!("rc_wb_git_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp).unwrap();

        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&tmp)
                .args(args)
                .output()
                .expect("git should run");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run_git(&["init", "-b", "feature/ui-wire"]);
        run_git(&["config", "user.name", "RustCode Test"]);
        run_git(&["config", "user.email", "test@rustcode.local"]);

        let file_path = tmp.join("lib.rs");
        std::fs::write(&file_path, "pub fn one() -> i32 { 1 }\n").unwrap();
        run_git(&["add", "lib.rs"]);
        run_git(&["commit", "-m", "initial"]);

        std::fs::write(&file_path, "pub fn one() -> i32 { 2 }\n").unwrap();

        let mut wb = WorkbenchView::new();
        assert!(wb.open_workspace_git(&tmp).unwrap());
        let branch_item = wb
            .status_bar
            .model
            .item(crate::statusbar::STATUS_GIT_BRANCH_ID)
            .unwrap();
        assert_eq!(branch_item.text, "$(git-branch) feature/ui-wire*");

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene);
        let branch_icon = codicon("git-branch").unwrap().to_string();
        assert!(scene.contains_text(&branch_icon));
        assert!(scene.contains_text("feature/ui-wire*"));

        wb.scm_view.stage_all().unwrap();
        wb.scm_view.commit_with_message("update lib").unwrap();
        wb.sync_scm_status_bar();

        let clean_item = wb
            .status_bar
            .model
            .item(crate::statusbar::STATUS_GIT_BRANCH_ID)
            .unwrap();
        assert_eq!(clean_item.text, "$(git-branch) feature/ui-wire");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_workbench_ime_commit_forwards_to_active_editor() {
        let mut wb = WorkbenchView::new();
        wb.editor_area
            .open_file("file:///workspace/ime.txt", "ime.txt", "hello ", false);
        if let Some(ed) = wb.editor_area.active_editor_mut() {
            ed.set_primary_position(rustcode_editor::Position::new(0, 6));
        }

        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        let preedit = InputEvent::ImePreedit {
            text: "ni".to_string(),
            cursor: Some((0, 2)),
        };
        assert_eq!(wb.handle_event(&preedit, bounds), EventResult::Consumed);
        assert!(wb
            .editor_area
            .active_editor()
            .unwrap()
            .ime_composition
            .is_some());
        assert_eq!(wb.editor_area.active_editor().unwrap().text(), "hello ");

        let commit = InputEvent::ImeCommit("你好".to_string());
        assert_eq!(wb.handle_event(&commit, bounds), EventResult::Consumed);
        assert_eq!(
            wb.editor_area.active_editor().unwrap().text(),
            "hello 你好"
        );
        assert!(wb
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap()
            .is_dirty);
    }

    #[test]
    fn test_workbench_localization_routes_core_ui_with_german_bundle() {
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let bundle_path = manifest_dir
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("resources/language-packs/de/translations/vscode.de.json");

        let mut wb = WorkbenchView::new();
        let localizer = Localizer::new("de");
        localizer.load_bundle_file("de", &bundle_path).unwrap();
        wb.set_localizer(localizer);
        // The custom title/menu bar is hidden by default; show it to check menu labels.
        wb.layout.toggle_title_bar();
        assert!(wb.layout.title_bar_visible);

        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Datei"));
        assert!(scene.contains_text("DATEI-EXPLORER"));

        let tree = wb.accessibility_tree(bounds, &font);
        let search_btn = tree.find_by_id("activityBar.workbench.view.search").unwrap();
        assert_eq!(search_btn.name, "Suchen");
    }

    #[test]
    fn test_workbench_view_phase9_m3_layout_sashes_zoom_zen_context_and_dnd() {
        use rustcode_platform::render::{MouseButton, MouseEvent, MouseMoveEvent};
        use crate::explorer::FileTreeNode;

        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        // 1. Secondary Sidebar + TitleBar + PanelPosition::{Left, Right, Bottom} + Zoom + Zen Mode
        wb.layout.mutate(|l| {
            l.toggle_title_bar();
            l.toggle_secondary_sidebar();
            l.panel_visible = true;
            l.set_panel_position(PanelPosition::Right);
        });
        let reg = wb.compute_regions(bounds);
        assert_eq!(reg.title_bar.height(), TitleBarView::HEIGHT);
        assert!(reg.secondary_sidebar.width() > 0.0);
        assert!(reg.panel.min_x() >= reg.editor_area.max_x() - 0.1);
        assert!(reg.secondary_sidebar.min_x() >= reg.panel.max_x() - 0.1);

        // Sash drag on Sidebar resizes sidebar_width
        let orig_sb_w = wb.layout.sidebar_width;
        let sb_sash_x = reg.sidebar.max_x();
        assert_eq!(
            wb.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(Point::new(sb_sash_x, 200.0), MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            wb.handle_event(
                &InputEvent::MouseMove(MouseMoveEvent {
                    position: Point::new(sb_sash_x + 40.0, 200.0)
                }),
                bounds
            ),
            EventResult::Consumed
        );
        wb.handle_event(
            &InputEvent::MouseUp(MouseEvent::new(
                Point::new(sb_sash_x + 40.0, 200.0),
                MouseButton::Left
            )),
            bounds,
        );
        assert!((wb.layout.sidebar_width - (orig_sb_w + 40.0)).abs() < 1.0);

        // Zoom leaves fonts alone; zooming out keeps the title bar's on-screen size
        let base_font = FontMetrics::default_monospace();
        wb.layout.zoom_out();
        assert_eq!(wb.effective_font_metrics(&base_font), base_font);
        let title_h = wb.compute_regions(bounds).title_bar.height();
        assert!((title_h * wb.layout.zoom_factor() - TitleBarView::HEIGHT).abs() < 1e-3);
        wb.layout.zoom_in();

        // Zen Mode hides chrome, applies default centered layout, and restores on exit
        wb.layout.toggle_zen_mode();
        let zen_reg = wb.compute_regions(bounds);
        assert_eq!(zen_reg.title_bar.height(), 0.0);
        assert_eq!(zen_reg.activity_bar.width(), 0.0);
        assert_eq!(zen_reg.sidebar.width(), 0.0);
        assert_eq!(zen_reg.secondary_sidebar.width(), 0.0);
        assert_eq!(zen_reg.panel.height(), 0.0);
        assert_eq!(zen_reg.status_bar.height(), 0.0);
        assert_eq!(zen_reg.editor_area.height(), bounds.height());
        assert!(zen_reg.editor_area.width() < bounds.width());
        wb.layout.mutate(|l| l.centered_layout.enabled = false);
        let zen_full_reg = wb.compute_regions(bounds);
        assert_eq!(zen_full_reg.editor_area, bounds);
        wb.layout.toggle_zen_mode();
        let restored_reg = wb.compute_regions(bounds);
        assert!(restored_reg.title_bar.height() > 0.0);
        assert!(restored_reg.sidebar.width() > 0.0);
        assert!(restored_reg.secondary_sidebar.width() > 0.0);

        // 2. Right-click opens WorkbenchContextMenu in editor area and selects command
        let ed_pt = Point::new(restored_reg.editor_area.min_x() + 80.0, restored_reg.editor_area.min_y() + 80.0);
        assert_eq!(
            wb.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(ed_pt, MouseButton::Right)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(wb.context_menu.is_open);

        // Render full M3 chrome + overlays
        let mut scene = Scene::new();
        wb.render(bounds, &WorkbenchThemeStyles::dark_default(), &base_font, &mut scene);
        assert!(scene.contains_text("File"));
        assert!(scene.contains_text("OUTLINE"));
        assert!(scene.contains_text("Go to Definition"));

        // 3. Explorer -> Editor D&D opens dragged file in target editor group
        let tmp = std::env::temp_dir().join(format!("rustcode_wb_dnd_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let drag_file = tmp.join("dragged.rs");
        std::fs::write(&drag_file, "fn dragged_fn() {}\n").unwrap();
        wb.explorer.model.set_roots(vec![FileTreeNode::from_path(tmp.clone())]);
        wb.explorer.model.expanded_paths.insert(tmp.clone());
        let reg2 = wb.compute_regions(bounds);
        wb.render(bounds, &WorkbenchThemeStyles::dark_default(), &base_font, &mut scene);

        // Close context menu first
        wb.context_menu.close();
        let file_y = reg2.sidebar.min_y() + 28.0 + 22.0 + 8.0; // header(28) + root(22) + first child
        let start = Point::new(reg2.sidebar.min_x() + 20.0, file_y);
        let drop_pt = Point::new(reg2.editor_area.min_x() + 100.0, reg2.editor_area.min_y() + 120.0);
        wb.handle_event(&InputEvent::MouseDown(MouseEvent::new(start, MouseButton::Left)), bounds);
        wb.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: drop_pt }), bounds);
        wb.handle_event(&InputEvent::MouseUp(MouseEvent::new(drop_pt, MouseButton::Left)), bounds);
        assert!(wb.editor_area.find_open_tab_uri_for_path(&drag_file).is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_workbench_cursor_shape_selection() {
        let mut wb = WorkbenchView::new();
        wb.layout.mutate(|l| {
            l.sidebar_visible = true;
            l.panel_visible = true;
            l.panel_position = PanelPosition::Bottom;
        });
        wb.editor_area
            .open_file("file:///demo/main.rs", "main.rs", "fn main() {}\n", false);
        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);
        let reg = wb.compute_regions(bounds);

        // Activity bar icon -> Pointer
        assert_eq!(
            wb.cursor_shape_at(
                Point::new(reg.activity_bar.min_x() + 10.0, reg.activity_bar.min_y() + 16.0),
                bounds
            ),
            CursorShape::Pointer
        );

        // Sidebar sash -> ColResize
        assert_eq!(
            wb.cursor_shape_at(
                Point::new(reg.sidebar.max_x(), reg.sidebar.min_y() + 100.0),
                bounds
            ),
            CursorShape::ColResize
        );

        // Bottom panel sash -> RowResize
        assert_eq!(
            wb.cursor_shape_at(
                Point::new(reg.panel.min_x() + 100.0, reg.panel.min_y()),
                bounds
            ),
            CursorShape::RowResize
        );

        // Editor code content -> Text (I-beam)
        let content_rect = wb.editor_area.content_rect(reg.editor_area);
        assert_eq!(
            wb.cursor_shape_at(
                Point::new(content_rect.min_x() + 120.0, content_rect.min_y() + 40.0),
                bounds
            ),
            CursorShape::Text
        );

        // Active tab drag -> Grab
        wb.editor_area.active_tab_drag = Some(crate::editor_area::TabDragState {
            source_group_id: 0,
            source_tab_index: 0,
            uri: "file:///demo/main.rs".to_string(),
            start_pos: Point::zero(),
            current_pos: Point::new(400.0, 20.0),
            active: true,
        });
        assert_eq!(
            wb.cursor_shape_at(Point::new(400.0, 20.0), bounds),
            CursorShape::Grab
        );
    }

    #[test]
    fn test_workbench_titlebar_menu_hover_clears_when_pointer_leaves_bar() {
        use rustcode_platform::render::MouseMoveEvent;

        let mut wb = WorkbenchView::new();
        wb.layout.mutate(|l| l.title_bar_visible = true);
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::new("Segoe UI", 10.0);
        let mut scene = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene);

        // Hover over "File" menu in the title bar.
        let _ = wb.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(24.0, 16.0),
            }),
            bounds,
        );
        assert_eq!(wb.title_bar.hovered_menu_index, Some(0));

        // Move straight down below the title bar into the workbench body.
        let _ = wb.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(24.0, TitleBarView::HEIGHT + 40.0),
            }),
            bounds,
        );
        assert_eq!(wb.title_bar.hovered_menu_index, None);
    }

    #[test]
    fn test_workbench_git_gutter_click_matches_rendered_editor_font_and_gutter() {
        use rustcode_editor::view::GitGutterChangeKind;
        use rustcode_platform::render::{MouseButton, MouseEvent};
        use std::collections::BTreeMap;

        let mut wb = WorkbenchView::new();
        wb.editor_area.open_file(
            "file:///demo/main.rs",
            "main.rs",
            &(0..20).map(|i| format!("let x{i} = {i};\n")).collect::<String>(),
            false,
        );
        let mut diff_lines = BTreeMap::new();
        diff_lines.insert(2, GitGutterChangeKind::Modified);
        wb.editor_area
            .active_editor_mut()
            .unwrap()
            .set_git_diff_lines(diff_lines);

        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let editor_font = FontMetrics::new("Consolas", 20.0);
        wb.render(bounds, &theme, &editor_font, &mut Scene::new());

        let reg = wb.compute_regions(bounds);
        let content_rect = wb.editor_area.content_rect(reg.editor_area);
        let gutter_w = wb
            .editor_area
            .active_editor()
            .unwrap()
            .gutter_width(&editor_font);
        let bar_x = content_rect.min_x() + gutter_w - 3.5;
        let line_y = content_rect.min_y() + editor_font.line_height * 2.5;

        let res = wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(bar_x, line_y), MouseButton::Left)),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(wb.pending_git_gutter_peek_line, Some(3));
    }

    #[test]
    fn test_all_sidebar_views_share_consistent_header_font_size_position_and_no_bottom_border() {
        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let ui_font = FontMetrics::new("Segoe UI", 13.0);
        wb.ui_font_metrics = Some(ui_font.clone());
        wb.layout.mutate(|l| l.sidebar_visible = true);
        let regions = wb.compute_regions(bounds);
        let sb = regions.sidebar;

        let expected_x = sb.min_x() + 12.0;
        let expected_y = sb.min_y() + ((28.0 - ui_font.line_height) * 0.5).max(0.0);
        let expected_size = ui_font.font_size * 0.85;

        for (view_id, expected_title) in [
            ("explorer", "Explorer"),
            ("search", "Search"),
            ("scm", "Source Control"),
            ("debug", "Run and Debug"),
            ("extensions", "Extensions"),
            ("testing", "Testing"),
            ("remote", "Remote Explorer"),
        ] {
            wb.layout.set_sidebar_view(view_id);
            let mut scene = Scene::new();
            wb.render_placed_view(view_id, sb, &theme, &ui_font, &ui_font, &mut scene, true);

            let runs = scene.glyph_runs();
            let title_run = runs
                .iter()
                .find(|r| r.text == expected_title)
                .unwrap_or_else(|| panic!("sidebar '{view_id}' missing header '{expected_title}'"));
            assert_eq!(
                title_run.font_family, "Segoe UI",
                "sidebar '{view_id}' header must use UI font family"
            );
            assert!(
                (title_run.font_size - expected_size).abs() < 0.01,
                "sidebar '{view_id}' header size {} != expected {expected_size}",
                title_run.font_size
            );
            assert!(
                (title_run.origin.x - expected_x).abs() < 0.1,
                "sidebar '{view_id}' header x {} != expected {expected_x}",
                title_run.origin.x
            );
            assert!(
                (title_run.origin.y - expected_y).abs() < 0.1,
                "sidebar '{view_id}' header y {} != expected {expected_y}",
                title_run.origin.y
            );
            assert_eq!(
                title_run.color, theme.sidebar_header_fg,
                "sidebar '{view_id}' header color mismatch"
            );

            // No sidebar text run may accidentally fall back to default "monospace" when ui_font is Segoe UI.
            for run in &runs {
                assert_ne!(
                    run.font_family, "monospace",
                    "sidebar '{view_id}' leaked monospace fallback on glyph run {:?}",
                    run.text
                );
            }

            // No view-container header may draw a mismatched bottom border line.
            for q in scene.quads() {
                if (q.bounds.min_y() - sb.min_y()).abs() < 0.1
                    && (q.bounds.height() - 28.0).abs() < 0.1
                    || ((q.bounds.min_y() - sb.min_y()).abs() < 0.1
                        && (q.bounds.height() - 36.0).abs() < 0.1)
                {
                    assert!(
                        q.border_width.bottom == 0.0,
                        "sidebar '{view_id}' header should not draw a bottom separator border: {q:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_scm_right_click_targets_row_and_group_across_containers_without_polluting_keys() {
        use crate::scm::ScmClickTarget;
        use rustcode_platform::render::MouseEvent;
        use rustcode_protocols::git::{GitStatusEntry, GitStatusKind, ScmRepository};

        let root = std::env::temp_dir().join("rc_wb_scm_unit_repo");
        let mut repo = ScmRepository::empty(root.clone());
        repo.current_branch.name = "main".to_string();
        repo.staged.push(GitStatusEntry {
            path: PathBuf::from("staged.rs"),
            status: GitStatusKind::Modified,
            is_staged: true,
        });
        repo.changes.push(GitStatusEntry {
            path: PathBuf::from("dirty.rs"),
            status: GitStatusKind::Modified,
            is_staged: false,
        });
        repo.untracked.push(GitStatusEntry {
            path: PathBuf::from("fresh.rs"),
            status: GitStatusKind::Untracked,
            is_staged: false,
        });

        let mut wb = WorkbenchView::new();
        let global_ctx = ContextKeyService::new();
        wb.cached_context_keys = Some(global_ctx.clone());
        wb.scm_view = ScmView::new(repo);
        wb.layout.set_sidebar_view("scm");

        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        wb.render(bounds, &theme, &font, &mut Scene::new());

        let center = |r: Rect| Point::new(r.min_x() + r.width() * 0.5, r.min_y() + r.height() * 0.5);
        let menu_cmds = |wb: &WorkbenchView| -> Vec<String> {
            wb.context_menu
                .entries
                .iter()
                .filter_map(|e| match e {
                    MenuDisplayEntry::Item { command, .. } => Some(command.clone()),
                    _ => None,
                })
                .collect()
        };

        // 1. Staged row -> Unstage Changes, never Stage/Discard, global ctx untouched
        let staged_pt = center(
            wb.scm_view
                .target_rect(ScmClickTarget::RowStaged(0))
                .expect("staged row"),
        );
        wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(staged_pt, MouseButton::Right)),
            bounds,
        );
        assert!(wb.context_menu.is_open);
        assert_eq!(wb.context_menu.location, "scm/resourceState/context");
        assert_eq!(wb.context_menu.context_scm_group.as_deref(), Some("index"));
        assert_eq!(wb.context_menu.context_path, Some(root.join("staged.rs")));
        let staged_cmds = menu_cmds(&wb);
        assert!(staged_cmds.iter().any(|c| c == "git.unstage"));
        assert!(!staged_cmds.iter().any(|c| c == "git.stage"));
        assert!(!staged_cmds.iter().any(|c| c == "git.clean"));
        assert_eq!(global_ctx.get("scmResourceGroup"), None);
        wb.context_menu.close();

        // 2. Working tree row -> Stage & Discard, never Unstage
        let dirty_pt = center(
            wb.scm_view
                .target_rect(ScmClickTarget::RowChanges(0))
                .expect("changes row"),
        );
        wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(dirty_pt, MouseButton::Right)),
            bounds,
        );
        assert!(wb.context_menu.is_open);
        assert_eq!(
            wb.context_menu.context_scm_group.as_deref(),
            Some("workingTree")
        );
        assert_eq!(wb.context_menu.context_path, Some(root.join("dirty.rs")));
        let dirty_cmds = menu_cmds(&wb);
        assert!(dirty_cmds.iter().any(|c| c == "git.stage"));
        assert!(dirty_cmds.iter().any(|c| c == "git.clean"));
        assert!(!dirty_cmds.iter().any(|c| c == "git.unstage"));
        wb.context_menu.close();

        // 3. Staged section header -> scm/resourceGroup/context with Unstage All
        let staged_hdr_pt = center(
            wb.scm_view
                .target_rect(ScmClickTarget::ToggleStaged)
                .expect("staged header"),
        );
        wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(staged_hdr_pt, MouseButton::Right)),
            bounds,
        );
        assert!(wb.context_menu.is_open);
        assert_eq!(wb.context_menu.location, "scm/resourceGroup/context");
        assert_eq!(menu_cmds(&wb), vec!["git.unstageAll".to_string()]);
        wb.context_menu.close();

        // 4. Right-clicking commit input does not open a resource context menu
        let commit_pt = center(
            wb.scm_view
                .target_rect(ScmClickTarget::CommitInput)
                .expect("commit input"),
        );
        wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(commit_pt, MouseButton::Right)),
            bounds,
        );
        assert!(!wb.context_menu.is_open);

        // 5. SCM placed in secondary sidebar uses the same row targeting
        wb.layout.mutate(|l| {
            l.sidebar_visible = false;
            l.secondary_sidebar_visible = true;
            l.active_secondary_sidebar_view = "scm".to_string();
        });
        wb.render(bounds, &theme, &font, &mut Scene::new());
        let sec_staged_pt = center(
            wb.scm_view
                .target_rect(ScmClickTarget::RowStaged(0))
                .expect("secondary sidebar staged row"),
        );
        wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(sec_staged_pt, MouseButton::Right)),
            bounds,
        );
        assert!(wb.context_menu.is_open);
        assert_eq!(wb.context_menu.location, "scm/resourceState/context");
        assert_eq!(wb.context_menu.context_scm_group.as_deref(), Some("index"));
        assert!(menu_cmds(&wb).iter().any(|c| c == "git.unstage"));

        // 6. Dismissing the SCM context menu via Escape clears scm_view.context_target
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::KeyEvent;
        assert!(wb.scm_view.context_target().is_some());
        wb.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(!wb.context_menu.is_open);
        assert!(wb.scm_view.context_target().is_none());
    }

    #[test]
    fn test_tab_right_click_preserves_inactive_tab_target_and_dynamic_pin() {
        use rustcode_platform::render::MouseEvent;

        let mut wb = WorkbenchView::new();
        let global_ctx = ContextKeyService::new();
        global_ctx.set_bool("activeEditorIsPinned", false);
        wb.cached_context_keys = Some(global_ctx.clone());
        wb.ui_font_metrics = Some(FontMetrics::new("Segoe UI", 12.0));

        let gid = wb.editor_area.model.active_group_id();
        wb.editor_area
            .open_file("file:///proj/a.rs", "a.rs", "fn a() {}\n", false);
        wb.editor_area.pin_tab_in_group(gid, 0);
        wb.editor_area
            .open_file("file:///proj/b.rs", "b.rs", "fn b() {}\n", false);
        assert_eq!(wb.editor_area.model.current_group_ref().active_tab_index, Some(1));

        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let mono_font = FontMetrics::default_monospace();
        wb.render(bounds, &theme, &mono_font, &mut Scene::new());

        let regions = wb.compute_regions(bounds);
        let eff_editor_rect = regions.editor_area;
        let ui_font = wb.effective_ui_font_metrics(&mono_font);
        let tab_rects = wb
            .editor_area
            .tab_rects_for_group(gid, eff_editor_rect, &ui_font);
        let (_, tab0_rect, _) = tab_rects[0];
        let (_, tab1_rect, _) = tab_rects[1];

        let menu_cmds = |wb: &WorkbenchView| -> Vec<String> {
            wb.context_menu
                .entries
                .iter()
                .filter_map(|e| match e {
                    MenuDisplayEntry::Item { command, .. } => Some(command.clone()),
                    _ => None,
                })
                .collect()
        };

        // Right-click inactive pinned tab 0: keeps tab 1 active, captures tab 0, shows Unpin
        let pt0 = Point::new(tab0_rect.min_x() + 6.0, tab0_rect.min_y() + 10.0);
        wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(pt0, MouseButton::Right)),
            bounds,
        );
        assert!(wb.context_menu.is_open);
        assert_eq!(wb.context_menu.location, "editor/title/context");
        assert_eq!(
            wb.editor_area.model.current_group_ref().active_tab_index,
            Some(1),
            "right-clicking an inactive tab must not switch the active editor"
        );
        let target0 = wb
            .context_menu
            .context_tab
            .as_ref()
            .expect("captured tab target");
        assert_eq!(target0.group_id, gid);
        assert_eq!(target0.tab_index, 0);
        assert_eq!(target0.uri, "file:///proj/a.rs");
        assert!(target0.is_pinned);
        assert!(target0.path.is_some());
        let cmds0 = menu_cmds(&wb);
        assert!(cmds0.iter().any(|c| c == "workbench.action.unpinEditor"));
        assert!(!cmds0.iter().any(|c| c == "workbench.action.pinEditor"));
        assert_eq!(
            global_ctx.get("activeEditorIsPinned"),
            Some(serde_json::json!(false)),
            "scoped menu context must not mutate global activeEditorIsPinned"
        );
        wb.context_menu.close();

        // Right-click active unpinned tab 1: captures tab 1, shows Pin
        let pt1 = Point::new(tab1_rect.min_x() + 6.0, tab1_rect.min_y() + 10.0);
        wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(pt1, MouseButton::Right)),
            bounds,
        );
        assert!(wb.context_menu.is_open);
        let target1 = wb
            .context_menu
            .context_tab
            .as_ref()
            .expect("captured active tab target");
        assert_eq!(target1.tab_index, 1);
        assert!(!target1.is_pinned);
        let cmds1 = menu_cmds(&wb);
        assert!(cmds1.iter().any(|c| c == "workbench.action.pinEditor"));
        assert!(!cmds1.iter().any(|c| c == "workbench.action.unpinEditor"));
        wb.context_menu.close();

        // Overflow tabs + locked group: hit_test_tab_at & right-click exclude title actions,
        // lock badge, and horizontal scroll buttons (never hitting occluded tabs underneath).
        for i in 0..16 {
            wb.editor_area.open_file(
                &format!("file:///proj/long_overflow_tab_name_{i}.rs"),
                &format!("long_overflow_tab_name_{i}.rs"),
                "",
                false,
            );
        }
        wb.editor_area.lock_group(gid);
        wb.render(bounds, &theme, &mono_font, &mut Scene::new());

        let title_action_pt = Point::new(eff_editor_rect.max_x() - 14.0, eff_editor_rect.min_y() + 12.0);
        assert!(wb.hit_test_tab_at(eff_editor_rect, title_action_pt).is_none());
        wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(title_action_pt, MouseButton::Right)),
            bounds,
        );
        assert!(!wb.context_menu.is_open);

        let lock_rect = wb
            .editor_area
            .lock_badge_rect_for_group(gid, eff_editor_rect)
            .expect("lock badge rect");
        let lock_pt = Point::new(lock_rect.min_x() + 4.0, lock_rect.min_y() + 8.0);
        assert!(wb.hit_test_tab_at(eff_editor_rect, lock_pt).is_none());

        // Overflowing tabs get a thin scrollbar under the strip instead of arrow buttons.
        let (track, _) = wb
            .editor_area
            .tab_scrollbar_rects(gid, eff_editor_rect, &ui_font)
            .expect("overflow tab scrollbar");
        assert!(track.max_x() <= lock_rect.min_x());
    }

    #[test]
    fn test_focus_helpers_input_and_files_explorer_across_regions() {
        use crate::explorer::ExplorerInputMode;

        let mut wb = WorkbenchView::new();
        wb.workspace
            .add_folder(PathBuf::from("/workspace/root"), Some("root".to_string()));

        // Explorer tree focused -> filesExplorerFocus true, inputFocus false, foldersViewVisible true
        wb.focused_region = FocusedRegion::Sidebar;
        wb.secondary_sidebar_focused = false;
        wb.layout.mutate(|l| {
            l.sidebar_visible = true;
            l.active_sidebar_view = "explorer".to_string();
        });
        assert!(wb.is_files_explorer_focused());
        assert!(!wb.is_input_focused());
        assert!(wb.is_folders_view_visible());

        // Workspace root vs child selection
        wb.explorer.model.selected_path = Some(PathBuf::from("/workspace/root"));
        assert!(wb.is_explorer_resource_root());
        wb.explorer.model.selected_path = Some(PathBuf::from("/workspace/root/main.rs"));
        assert!(!wb.is_explorer_resource_root());

        // Hiding folders section flips foldersViewVisible
        wb.explorer.show_folders = false;
        assert!(!wb.is_folders_view_visible());
        wb.explorer.show_folders = true;

        // Inline Explorer input blocks filesExplorerFocus and raises inputFocus
        wb.explorer.input_mode = ExplorerInputMode::NewFile {
            target_dir: PathBuf::from("/workspace/root"),
            buffer: "new.rs".to_string(),
            error: None,
        };
        assert!(!wb.is_files_explorer_focused());
        assert!(wb.is_input_focused());
        wb.explorer.input_mode = ExplorerInputMode::None;

        // Explorer filter bar also counts as inputFocus
        wb.explorer.open_filter();
        assert!(!wb.is_files_explorer_focused());
        assert!(wb.is_input_focused());
        wb.explorer.close_filter();

        // Search sidebar inputs raise inputFocus and never filesExplorerFocus
        wb.layout.set_sidebar_view("search");
        for focus in [
            SearchInputFocus::Query,
            SearchInputFocus::Replace,
            SearchInputFocus::Include,
            SearchInputFocus::Exclude,
        ] {
            wb.search_view.focused_input = focus;
            assert!(!wb.is_files_explorer_focused());
            assert!(wb.is_input_focused());
        }
        wb.search_view.focused_input = SearchInputFocus::Results;
        assert!(!wb.is_input_focused());

        // SCM commit box
        wb.layout.set_sidebar_view("scm");
        wb.scm_view.commit_input_focused = true;
        assert!(!wb.is_files_explorer_focused());
        assert!(wb.is_input_focused());
        wb.scm_view.commit_input_focused = false;
        assert!(!wb.is_input_focused());

        // Extensions search box
        wb.layout.set_sidebar_view("extensions");
        wb.extensions_view.search_focused = true;
        assert!(wb.is_input_focused());
        wb.extensions_view.search_focused = false;

        // Debug inline editors (watch / variable / function breakpoint)
        wb.layout.set_sidebar_view("debug");
        assert!(!wb.is_input_focused());
        wb.debug_sidebar.watch.add_input_active = true;
        assert!(wb.is_input_focused());
        wb.debug_sidebar.watch.add_input_active = false;
        wb.debug_sidebar.editing_variable = Some((1, "count".to_string()));
        assert!(wb.is_input_focused());
        wb.debug_sidebar.editing_variable = None;
        wb.debug_sidebar.breakpoints_state.adding_function_bp = true;
        assert!(wb.is_input_focused());
        wb.debug_sidebar.breakpoints_state.adding_function_bp = false;

        // Secondary sidebar Explorer focus respects visibility
        wb.secondary_sidebar_focused = true;
        wb.layout.mutate(|l| {
            l.secondary_sidebar_visible = true;
            l.active_secondary_sidebar_view = "explorer".to_string();
        });
        assert!(wb.is_files_explorer_focused());
        wb.layout.mutate(|l| l.secondary_sidebar_visible = false);
        assert!(!wb.is_files_explorer_focused());
        wb.secondary_sidebar_focused = false;

        // Panel inputs (problems filter, output filter, debug console, terminal)
        wb.focused_region = FocusedRegion::Panel;
        wb.layout.mutate(|l| {
            l.panel_visible = true;
            l.active_panel_tab = "problems".to_string();
        });
        assert!(!wb.is_input_focused());
        wb.problems_panel.filter_focused = true;
        assert!(wb.is_input_focused());
        wb.problems_panel.filter_focused = false;

        wb.layout.mutate(|l| l.active_panel_tab = "output".to_string());
        wb.output_panel.filter.focused = true;
        assert!(wb.is_input_focused());
        wb.output_panel.filter.focused = false;

        wb.layout
            .mutate(|l| l.active_panel_tab = "debug_console".to_string());
        wb.debug_console.filter_focused = true;
        assert!(wb.is_input_focused());
        wb.debug_console.filter_focused = false;
        wb.debug_console.input_focused = true;
        assert!(wb.is_input_focused());
        wb.debug_console.input_focused = false;

        wb.layout
            .mutate(|l| l.active_panel_tab = "terminal".to_string());
        wb.terminal_panel.is_focused = false;
        wb.terminal_panel.find.open = true;
        assert!(wb.is_input_focused());
        wb.terminal_panel.find.open = false;
        wb.terminal_panel.tabs_sidebar.inline_rename_id = Some("term-1".to_string());
        assert!(wb.is_input_focused());
        wb.terminal_panel.tabs_sidebar.inline_rename_id = None;
        assert!(!wb.is_input_focused());

        // Command palette overrides filesExplorerFocus and raises inputFocus
        wb.focused_region = FocusedRegion::Sidebar;
        wb.layout.set_sidebar_view("explorer");
        assert!(wb.is_files_explorer_focused());
        wb.is_command_palette_open = true;
        assert!(wb.is_input_focused());
        assert!(!wb.is_files_explorer_focused());
        wb.is_command_palette_open = false;
    }

    #[test]
    fn test_restricted_mode_banner_full_width_links_icons_i18n_and_dismiss() {
        use rustcode_platform::render::MouseEvent;

        let mut wb = WorkbenchView::new();
        wb.layout.mutate(|l| {
            l.title_bar_visible = true;
            l.sidebar_visible = true;
            l.secondary_sidebar_visible = true;
        });
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Untrusted empty window -> "Trust this window" wording
        wb.is_restricted_mode = true;
        let reg = wb.compute_regions(bounds);
        assert_eq!(reg.trust_banner.min_x(), 0.0);
        assert_eq!(reg.trust_banner.width(), 1280.0);
        assert_eq!(reg.trust_banner.min_y(), reg.title_bar.max_y());
        assert!(reg.trust_banner.height() > 0.0);
        assert_eq!(reg.activity_bar.min_y(), reg.trust_banner.max_y());
        assert_eq!(reg.sidebar.min_y(), reg.trust_banner.max_y());
        assert_eq!(reg.editor_area.min_y(), reg.trust_banner.max_y());
        assert_eq!(reg.secondary_sidebar.min_y(), reg.trust_banner.max_y());

        let mut scene_win = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene_win);
        assert!(scene_win.contains_text(
            "Restricted Mode is intended for safe code browsing. Trust this window to enable all features."
        ));
        assert!(scene_win.contains_text("Manage"));
        assert!(scene_win.contains_text("Learn More"));
        assert!(
            !scene_win.glyph_runs().iter().any(|g| g.text == "Trust"),
            "Restricted Mode banner should not render a standalone Trust button"
        );
        assert!(
            scene_win.contains_text("\u{eb53}"),
            "expected shield codicon in Restricted Mode banner"
        );
        assert!(
            scene_win.contains_text("\u{ea76}"),
            "expected close codicon in Restricted Mode banner"
        );

        // Single-folder workspace -> "Trust this folder" wording
        wb.workspace = Workspace::from_folder(PathBuf::from("/sample-repo"));
        let mut scene_folder = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene_folder);
        assert!(scene_folder.contains_text(
            "Restricted Mode is intended for safe code browsing. Trust this folder to enable all features."
        ));

        // Multi-root workspace -> "Trust this workspace" wording
        wb.workspace = Workspace::from_folders(vec![
            PathBuf::from("/repo-a"),
            PathBuf::from("/repo-b"),
        ]);
        let mut scene_ws = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene_ws);
        assert!(scene_ws.contains_text(
            "Restricted Mode is intended for safe code browsing. Trust this workspace to enable all features."
        ));

        // Localized `trust.bannerMessage` flows from Localizer
        let loc = Localizer::new("de");
        loc.insert_translation(
            "de",
            "trust.bannerMessage",
            "Eingeschraenkter Modus fuer sicheres Durchsuchen.",
        );
        wb.set_localizer(loc);
        let mut scene_loc = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene_loc);
        assert!(scene_loc.contains_text("Eingeschraenkter Modus fuer sicheres Durchsuchen."));
        wb.set_localizer(Localizer::default());

        // Hit-testing & cursor shapes for Manage, Learn More, and Close
        let mut scene_hit = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene_hit);
        let banner_rects = (*wb.trust_banner_rects.read()).expect("banner rects cached");
        assert!(banner_rects.banner.contains(Point::new(
            banner_rects.manage.min_x() + 2.0,
            banner_rects.manage.min_y() + 4.0
        )));
        assert!(banner_rects.manage.max_x() < banner_rects.learn_more.min_x());
        assert!(banner_rects.learn_more.max_x() < banner_rects.close.min_x());

        let manage_pt = Point::new(
            banner_rects.manage.min_x() + banner_rects.manage.width() * 0.5,
            banner_rects.manage.min_y() + banner_rects.manage.height() * 0.5,
        );
        let learn_pt = Point::new(
            banner_rects.learn_more.min_x() + banner_rects.learn_more.width() * 0.5,
            banner_rects.learn_more.min_y() + banner_rects.learn_more.height() * 0.5,
        );
        let close_pt = Point::new(
            banner_rects.close.min_x() + banner_rects.close.width() * 0.5,
            banner_rects.close.min_y() + banner_rects.close.height() * 0.5,
        );
        let text_pt = Point::new(
            banner_rects.banner.min_x() + 40.0,
            banner_rects.banner.min_y() + banner_rects.banner.height() * 0.5,
        );

        assert_eq!(wb.cursor_shape_at(manage_pt, bounds), CursorShape::Pointer);
        assert_eq!(wb.cursor_shape_at(learn_pt, bounds), CursorShape::Pointer);
        assert_eq!(wb.cursor_shape_at(close_pt, bounds), CursorShape::Pointer);
        assert_eq!(wb.cursor_shape_at(text_pt, bounds), CursorShape::Default);

        // Clicking Manage emits `workbench.trust.manage`
        wb.last_action = None;
        assert_eq!(
            wb.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(manage_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            wb.last_action,
            Some(WorkbenchAction::ExecuteCommand(
                "workbench.trust.manage".to_string()
            ))
        );

        // Clicking Learn More emits `workbench.trust.learnMore`
        wb.last_action = None;
        assert_eq!(
            wb.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(learn_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            wb.last_action,
            Some(WorkbenchAction::ExecuteCommand(
                "workbench.trust.learnMore".to_string()
            ))
        );

        // Clicking shifted sidebar and editor below the banner routes cleanly
        let sidebar_pt = Point::new(reg.sidebar.min_x() + 20.0, reg.sidebar.min_y() + 10.0);
        let _ = wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(sidebar_pt, MouseButton::Left)),
            bounds,
        );
        assert_eq!(wb.focused_region, FocusedRegion::Sidebar);

        let editor_pt = Point::new(reg.editor_area.min_x() + 20.0, reg.editor_area.min_y() + 10.0);
        let _ = wb.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(editor_pt, MouseButton::Left)),
            bounds,
        );
        assert_eq!(wb.focused_region, FocusedRegion::Editor);

        // Clicking Close dismisses banner for the session and shifts all regions back up
        wb.last_action = None;
        assert_eq!(
            wb.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(close_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(wb.trust_banner_dismissed);
        assert_eq!(wb.last_action, Some(WorkbenchAction::DismissTrustBanner));
        assert!(!wb.is_trust_banner_visible());
        let reg_after = wb.compute_regions(bounds);
        assert_eq!(reg_after.trust_banner, Rect::zero());
        assert_eq!(reg_after.activity_bar.min_y(), reg_after.title_bar.max_y());
        assert_eq!(reg_after.sidebar.min_y(), reg_after.title_bar.max_y());
        assert_eq!(reg_after.editor_area.min_y(), reg_after.title_bar.max_y());
        assert_eq!(
            reg_after.secondary_sidebar.min_y(),
            reg_after.title_bar.max_y()
        );
    }

    #[test]
    fn test_restricted_mode_banner_honors_banner_mode_and_notifies_on_close() {
        use rustcode_platform::render::MouseEvent;

        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Default mode is UntilDismissed.
        assert_eq!(wb.trust_banner_mode, WorkspaceTrustBannerMode::UntilDismissed);

        // Trusted window hides banner in every mode.
        wb.is_restricted_mode = false;
        for mode in [
            WorkspaceTrustBannerMode::Always,
            WorkspaceTrustBannerMode::UntilDismissed,
            WorkspaceTrustBannerMode::Never,
        ] {
            wb.trust_banner_mode = mode;
            assert!(!wb.is_trust_banner_visible());
            assert_eq!(wb.compute_regions(bounds).trust_banner, Rect::zero());
        }

        // Untrusted + Never mode hides banner and reserves zero banner height.
        wb.is_restricted_mode = true;
        wb.trust_banner_dismissed = false;
        wb.trust_banner_mode = WorkspaceTrustBannerMode::Never;
        assert!(!wb.is_trust_banner_visible());
        assert_eq!(wb.compute_regions(bounds).trust_banner, Rect::zero());
        let mut scene_never = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene_never);
        assert!(!scene_never.contains_text("Restricted Mode is intended for safe code browsing."));

        // Untrusted + Always mode displays banner; clicking close hides it and emits DismissTrustBanner.
        wb.trust_banner_mode = WorkspaceTrustBannerMode::Always;
        assert!(wb.is_trust_banner_visible());
        let mut scene_always = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene_always);
        assert!(scene_always.contains_text("Restricted Mode is intended for safe code browsing."));
        let rects = (*wb.trust_banner_rects.read()).expect("banner rects cached in always mode");
        let close_pt = Point::new(
            rects.close.min_x() + rects.close.width() * 0.5,
            rects.close.min_y() + rects.close.height() * 0.5,
        );
        wb.last_action = None;
        assert_eq!(
            wb.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(close_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(wb.trust_banner_dismissed);
        assert!(!wb.is_trust_banner_visible());
        assert_eq!(wb.last_action, Some(WorkbenchAction::DismissTrustBanner));
        assert!(wb.trust_banner_rects.read().is_none());
    }
}
