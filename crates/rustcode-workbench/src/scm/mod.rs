//! Source Control Management (SCM) view for the primary sidebar (M6.3).
//!
//! Renders VS Code-compatible empty states when no folder is open or when the open folder
//! is not a Git repository (with a working "Initialize Repository" action), and the full
//! active Git workflow:
//! - Multi-repository discovery & switching (`ScmMultiRepoState`)
//! - Multi-line commit input box with history, subject character counter/ruler, and commit options
//!   (Commit / Amend / Signoff / GPG Sign / No-Verify / Undo Last Commit)
//! - Full Git action wiring to `rustcode_protocols::git` (push/pull/fetch/sync/publish/clone,
//!   remotes, merge/rebase/cherry-pick/revert/reset/bisect, stash, branch/tag, partial hunk & line
//!   staging/unstaging, confirmed tracked & untracked discard)
//! - Tree view vs List view mode toggle
//! - Incoming / Outgoing & colored Commit Graph with branch/tag/HEAD ref badges + commit inspection
//! - Submodules & Worktrees sections
//! - Inline Editor [`GutterDiffPeekView`] widget model

pub mod graph;
pub mod gutter_peek;
mod input;
pub mod multi_repo;

pub use graph::{
    compute_commit_graph_lanes, graph_rail_color, parse_ref_badges, GraphCommitRow, GraphRefBadge,
    GraphRefKind,
};
pub use gutter_peek::{GutterDiffPeekAction, GutterDiffPeekView, GutterPeekDiffLine};
pub use multi_repo::{ScmMultiRepoState, ScmRepoEntry};

use input::{wrap_text_lines, CommitInputKeyOutcome, CommitInputState};
use crate::hover::{
    is_hovered, push_list_hover, push_toolbar_hover, HoverTarget, TooltipPlacement,
};
use parking_lot::RwLock;
use rustcode_ext_host::scm::ExtSourceControlState;
use crate::editor_area::truncate_plain_text_to_width;
use rustcode_platform::os_ux::ClipboardBackend;
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, render_ime_preedit, CursorShape, Edges,
    EventResult, FileIcons, FontMetrics, GlyphRun, InputEvent, MouseButton, Point, Quad, Rect,
    Rgba, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use rustcode_protocols::git::{
    clone_repo_with_git_binary, resolve_upstream_remote, BlameLine, CommitInfo, GitAheadBehind,
    GitAskPassCredentials, GitBackend, GitBranchEntry, GitCliBackend, GitCloneOptions,
    GitCommitOptions, GitDiffHunk, GitError, GitFetchOptions, GitGraphCommit, GitGutterChange,
    GitMergeOptions, GitPullOptions, GitPushOptions, GitRebaseOptions, GitRemote, GitResetMode,
    GitStashEntry, GitStatusEntry, GitStatusKind, GitSubmoduleEntry, GitSubmoduleStatus,
    GitTagEntry, GitWorktreeEntry, ScmRepository,
};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const SCM_GIT_DOCS_URL: &str = "https://git-scm.com/doc";

/// Repository lifecycle state shown in the Source Control sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScmRepoState {
    /// No workspace folder is currently open.
    NoFolder,
    /// A workspace folder is open, and it is not inside a Git repository.
    NotAGitRepository(PathBuf),
    /// An active Git repository is open.
    Repository,
}

/// Display mode for Changes / Staged Changes / Untracked file lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScmViewMode {
    #[default]
    List,
    Tree,
}

/// Explicit confirmation payload required before discarding tracked or untracked changes from UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDiscardConfirm {
    pub path: PathBuf,
    pub is_untracked: bool,
}

/// Resolved SCM change row from a pointer hit-test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScmRowHit {
    /// Repository-relative (or entry) path of the changed file.
    pub path: PathBuf,
    /// Canonical VS Code `scmResourceGroup` id: `"index"`, `"workingTree"`, `"untracked"`, or `"merge"`.
    pub group: &'static str,
    /// `true` when the row belongs to the Staged Changes (`"index"`) section.
    pub is_staged: bool,
    /// `true` when the row belongs to the Untracked (`"untracked"`) section.
    pub is_untracked: bool,
}

/// Target hit by a right-click inside the Source Control view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScmContextHit {
    /// A file row inside Merge Changes, Staged Changes, Changes, or Untracked.
    Resource(ScmRowHit),
    /// A section header (`MERGE CHANGES`, `STAGED CHANGES`, `CHANGES`, or `UNTRACKED`).
    Group { group: &'static str },
    /// A directory row rendered in [`ScmViewMode::Tree`].
    Folder { dir: PathBuf, group: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScmAction {
    Commit { message: String },
    StageFile(PathBuf),
    UnstageFile(PathBuf),
    StageAll,
    UnstageAll,
    DiscardChanges(PathBuf),
    OpenMergeEditor(PathBuf),
    OpenDiff {
        path: PathBuf,
        title: String,
        original: String,
        modified: String,
    },
    InitializeRepository,
    Refresh,
    OpenFolder,
    OpenDocs(String),
    PublishToGitHub,
    OperationError { message: String },
    ExecuteExtCommand {
        command: String,
        arguments: Vec<serde_json::Value>,
    },
    AcceptExtInput {
        source_control_id: String,
        value: String,
    },
}

/// Extended M6.3 SCM actions stored separately to preserve exhaustive `ScmAction` matches in `window.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScmExtendedAction {
    SyncCompleted,
    PushCompleted(String),
    PullCompleted(String),
    FetchCompleted(String),
    UndoLastCommit,
    DiscardPendingConfirmation(PendingDiscardConfirm),
    DiscardCancelled(PathBuf),
    ViewModeChanged(ScmViewMode),
    RepositorySelected(PathBuf),
    InspectCommit { hash: String, files: Vec<PathBuf> },
    StageHunk { path: PathBuf, hunk_index: usize },
    UnstageHunk { path: PathBuf, hunk_index: usize },
}

/// Row inside a Tree-view rendering of a file section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScmTreeRow {
    Directory {
        key: String,
        name: String,
        depth: usize,
        collapsed: bool,
        file_count: usize,
    },
    File {
        entry_index: usize,
        depth: usize,
    },
}

/// Which resource group a Source Control file row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScmRowSection {
    Merge,
    Staged,
    Changes,
    Untracked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScmClickTarget {
    InitializeRepositoryButton,
    PublishToGitHubButton,
    OpenFolderButton,
    ReadDocsLink,
    RefreshButton,
    SyncButton,
    ToggleViewModeButton,
    CommitButton,
    /// The arrow beside Commit that opens the menu of other commit kinds.
    CommitMenuButton,
    ConfirmDiscardButton,
    CancelDiscardButton,
    StageAllButton,
    UnstageAllButton,
    CommitInput,
    ToggleReposSection,
    SelectRepo(usize),
    ToggleStaged,
    ToggleMergeChanges,
    ToggleChanges,
    ToggleUntracked,
    ToggleGraphSection,
    ToggleSubmodulesSection,
    ToggleWorktreesSection,
    ToggleTreeDir(String),
    StageItem(usize),
    UnstageItem(usize),
    StageUntrackedItem(usize),
    DiscardItem(usize),
    DiscardUntrackedItem(usize),
    RowMerge(usize),
    RowStaged(usize),
    RowChanges(usize),
    RowUntracked(usize),
    GraphCommitRow(usize),
    ExtActionButton(String),
    ExtResource(String, usize, usize),
}

/// VS Code's `git.untrackedChanges`: where files git does not track yet are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UntrackedChangesMode {
    /// In Changes, beside edited files (VS Code's default).
    #[default]
    Mixed,
    /// In their own Untracked Changes group.
    Separate,
    /// Not listed.
    Hidden,
}

impl UntrackedChangesMode {
    pub fn from_config_str(value: &str) -> Self {
        match value {
            "separate" => Self::Separate,
            "hidden" => Self::Hidden,
            _ => Self::Mixed,
        }
    }
}

pub struct ScmView {
    pub repo: ScmRepository,
    pub git_backend: Option<Arc<dyn GitBackend>>,
    pub ext_providers: Vec<ExtSourceControlState>,
    pub commit_message: String,
    pub commit_input_focused: bool,
    pub cursor_blink_visible: bool,
    pub commit_options: GitCommitOptions,
    /// Where to open the commit menu, set when its arrow is pressed.
    pub commit_menu_request: Option<Point>,
    /// Where untracked files are listed (`git.untrackedChanges`).
    pub untracked_mode: UntrackedChangesMode,
    pub view_mode: ScmViewMode,
    pub collapsed_tree_dirs: HashSet<String>,
    pub pending_discard_confirm: Option<PendingDiscardConfirm>,
    pub multi_repo: ScmMultiRepoState,
    pub ahead_behind: GitAheadBehind,
    pub remotes: Vec<GitRemote>,
    /// Whether the active branch's upstream remote is read-only (missing/empty push URL or
    /// exact `"no_push"`), matching VS Code's `Remote.isReadOnly`.
    pub upstream_remote_read_only: bool,
    pub incoming_commits: Vec<CommitInfo>,
    pub outgoing_commits: Vec<CommitInfo>,
    pub commit_graph: Vec<GitGraphCommit>,
    pub graph_rows: Vec<GraphCommitRow>,
    pub selected_commit_hash: Option<String>,
    pub selected_commit_files: Vec<PathBuf>,
    pub submodules: Vec<GitSubmoduleEntry>,
    pub worktrees: Vec<GitWorktreeEntry>,
    pub staged_collapsed: bool,
    pub merge_collapsed: bool,
    pub changes_collapsed: bool,
    pub untracked_collapsed: bool,
    pub graph_collapsed: bool,
    pub submodules_collapsed: bool,
    pub worktrees_collapsed: bool,
    pub scroll_top: f32,
    pub last_action: Option<ScmAction>,
    pub last_extended_action: Option<ScmExtendedAction>,
    pub status_message: Option<String>,
    pub localizer: Localizer,
    repo_state: ScmRepoState,
    workspace_root: Option<PathBuf>,
    git_binary: String,
    upstream_remote_name: Option<String>,
    input_state: RwLock<CommitInputState>,
    click_targets: RwLock<Vec<(Rect, ScmClickTarget)>>,
    /// The file row last clicked (section and path): it stays selected and keeps its actions.
    pub selected_row: Option<(ScmRowSection, PathBuf)>,
    /// Rect of the selected row in the last frame, so its inline actions stay visible.
    selected_row_rect: RwLock<Option<Rect>>,
    /// The file row, group header, or folder last right-clicked for SCM context-menu commands.
    context_target: Option<ScmContextHit>,
    last_tree_rect: RwLock<Rect>,
    last_tree_content_height: RwLock<f32>,
    /// Pointer position while it rests over the view: lights the row and shows its actions.
    pub hover_pos: Option<Point>,
    /// File icons shown before each changed file (the active `workbench.iconTheme`).
    pub file_icons: FileIcons,
}

impl Default for ScmView {
    fn default() -> Self {
        Self::empty()
    }
}

impl ScmView {
    pub fn empty() -> Self {
        let mut view = Self::new(ScmRepository::empty(PathBuf::from(".")));
        view.repo_state = ScmRepoState::NoFolder;
        view.workspace_root = None;
        view
    }

    pub fn new(repo: ScmRepository) -> Self {
        let has_repo_data = !repo.current_branch.name.trim().is_empty()
            || !repo.staged.is_empty()
            || !repo.changes.is_empty()
            || !repo.untracked.is_empty()
            || !repo.commits.is_empty();
        let repo_state = if has_repo_data {
            ScmRepoState::Repository
        } else {
            ScmRepoState::NoFolder
        };
        Self {
            repo,
            git_backend: None,
            ext_providers: Vec::new(),
            commit_message: String::new(),
            commit_input_focused: false,
            cursor_blink_visible: true,
            commit_options: GitCommitOptions::default(),
            commit_menu_request: None,
            untracked_mode: UntrackedChangesMode::default(),
            view_mode: ScmViewMode::List,
            collapsed_tree_dirs: HashSet::new(),
            pending_discard_confirm: None,
            multi_repo: ScmMultiRepoState::new(),
            ahead_behind: GitAheadBehind::default(),
            remotes: Vec::new(),
            upstream_remote_read_only: false,
            incoming_commits: Vec::new(),
            outgoing_commits: Vec::new(),
            commit_graph: Vec::new(),
            graph_rows: Vec::new(),
            selected_commit_hash: None,
            selected_commit_files: Vec::new(),
            submodules: Vec::new(),
            worktrees: Vec::new(),
            staged_collapsed: false,
            merge_collapsed: false,
            changes_collapsed: false,
            untracked_collapsed: false,
            graph_collapsed: false,
            submodules_collapsed: false,
            worktrees_collapsed: false,
            scroll_top: 0.0,
            last_action: None,
            last_extended_action: None,
            status_message: None,
            localizer: Localizer::default(),
            repo_state,
            workspace_root: None,
            git_binary: "git".to_string(),
            upstream_remote_name: None,
            input_state: RwLock::new(CommitInputState::default()),
            click_targets: RwLock::new(Vec::new()),
            selected_row: None,
            selected_row_rect: RwLock::new(None),
            context_target: None,
            last_tree_rect: RwLock::new(Rect::zero()),
            last_tree_content_height: RwLock::new(0.0),
            hover_pos: None,
            file_icons: FileIcons::default(),
        }
    }

    pub fn repo_state(&self) -> &ScmRepoState {
        &self.repo_state
    }

    pub fn is_repo_active(&self) -> bool {
        matches!(self.repo_state, ScmRepoState::Repository)
    }

    pub fn toggle_view_mode(&mut self) {
        self.view_mode = match self.view_mode {
            ScmViewMode::List => ScmViewMode::Tree,
            ScmViewMode::Tree => ScmViewMode::List,
        };
        self.last_extended_action = Some(ScmExtendedAction::ViewModeChanged(self.view_mode));
    }

    /// Subject-line character counter string (e.g. `"28/72"` or `"40/72  (3 lines)"`).
    pub fn commit_counter_label(&self) -> String {
        self.input_state.read().counter_label(&self.commit_message)
    }

    /// Recorded commit message history (oldest to newest).
    pub fn commit_history(&self) -> Vec<String> {
        self.input_state.read().history.clone()
    }

    /// The `git` program this view runs.
    pub fn git_binary(&self) -> &str {
        &self.git_binary
    }

    /// Take repositories that [`ScmMultiRepoState::discover`] found on another thread and
    /// select the first, the same end state as [`Self::discover_workspace_repos`].
    pub fn adopt_discovered_repos(&mut self, discovered: ScmMultiRepoState) -> usize {
        let collapsed = self.multi_repo.collapsed;
        self.multi_repo = discovered;
        self.multi_repo.collapsed = collapsed;
        let count = self.multi_repo.repos.len();
        if count > 0 {
            self.select_repository(0);
        }
        count
    }

    /// Discover all Git repositories under one or more workspace folders and select the first.
    pub fn discover_workspace_repos(&mut self, workspace_roots: &[&Path]) -> usize {
        let count = self.multi_repo.discover(workspace_roots, 3, &self.git_binary);
        if count > 0 {
            self.select_repository(0);
        }
        count
    }

    /// Switch the active repository in a multi-repository workspace.
    pub fn select_repository(&mut self, index: usize) -> bool {
        if !self.multi_repo.select(index) {
            return false;
        }
        if let Some(entry) = self.multi_repo.active() {
            let root = entry.root.clone();
            let backend = Arc::clone(&entry.backend);
            self.workspace_root = Some(root.clone());
            self.git_backend = Some(Arc::clone(&backend));
            self.repo = entry.repo.clone();
            self.ahead_behind = entry.ahead_behind.clone();
            self.remotes = entry.remotes.clone();
            self.submodules = entry.submodules.clone();
            self.worktrees = entry.worktrees.clone();
            self.incoming_commits = entry.incoming_commits.clone();
            self.outgoing_commits = entry.outgoing_commits.clone();
            self.commit_graph = entry.commit_graph.clone();
            self.graph_rows = compute_commit_graph_lanes(&self.commit_graph);
            self.repo_state = ScmRepoState::Repository;
            self.upstream_remote_name = self.query_upstream_remote_name(backend.as_ref());
            self.recompute_upstream_remote_read_only();
            self.pending_discard_confirm = None;
            self.last_extended_action = Some(ScmExtendedAction::RepositorySelected(root));
            self.apply_untracked_mode();
            return true;
        }
        false
    }

    /// Sync extension Source Control providers from `ExtHostScmManager`.
    pub fn sync_ext_providers(&mut self, providers: Vec<ExtSourceControlState>) {
        self.ext_providers = providers.into_iter().filter(|p| !p.is_disposed).collect();
    }

    /// Total change count contributed by extension SCM providers (explicit `count` or total resources).
    pub fn ext_total_changes(&self) -> usize {
        self.ext_providers
            .iter()
            .map(|p| {
                p.count.map(|c| c as usize).unwrap_or_else(|| {
                    p.groups.iter().map(|g| g.resource_states.len()).sum()
                })
            })
            .sum()
    }

    /// Trigger an extension SCM provider's `acceptInputCommand` with `value`.
    pub fn trigger_ext_accept_input(&mut self, source_control_id: &str, value: String) -> bool {
        let Some(provider) = self
            .ext_providers
            .iter_mut()
            .find(|p| p.id == source_control_id)
        else {
            return false;
        };
        provider.input_box.value = value.clone();
        self.last_action = Some(ScmAction::AcceptExtInput {
            source_control_id: source_control_id.to_string(),
            value,
        });
        true
    }

    pub fn workspace_root(&self) -> Option<&Path> {
        self.workspace_root.as_deref()
    }

    /// Total number of SCM entries for the Activity Bar badge (0 when no repo is active).
    pub fn change_count(&self) -> usize {
        if !self.is_repo_active() {
            return 0;
        }
        self.repo.staged.len() + self.repo.changes.len() + self.repo.untracked.len()
    }

    /// Configures a custom `git` executable path (primarily for deterministic testing).
    pub fn set_git_binary(&mut self, git_binary: impl Into<String>) {
        self.git_binary = git_binary.into();
    }

    /// Wires a clipboard backend into the commit message text input.
    pub fn set_clipboard_backend(&mut self, clipboard: Arc<dyn ClipboardBackend>) {
        self.input_state.write().clipboard = Some(clipboard);
    }

    pub fn is_dragging_input(&self) -> bool {
        self.input_state.read().dragging
    }

    pub fn set_git_backend(&mut self, backend: Arc<dyn GitBackend>) {
        let root = backend.root().to_path_buf();
        self.workspace_root = Some(root);
        self.git_backend = Some(backend);
        self.repo_state = ScmRepoState::Repository;
        self.upstream_remote_name = None;
        self.upstream_remote_read_only = false;
        self.status_message = None;
        self.pending_discard_confirm = None;
        self.context_target = None;
        self.scroll_top = 0.0;
        if let Err(err) = self.refresh_from_git() {
            self.status_message = Some(err.to_string());
        }
    }

    pub fn clear_git_backend(&mut self) {
        self.git_backend = None;
        self.repo = ScmRepository::empty(PathBuf::from("."));
        self.repo_state = ScmRepoState::NoFolder;
        self.workspace_root = None;
        self.commit_input_focused = false;
        self.pending_discard_confirm = None;
        self.context_target = None;
        self.ahead_behind = GitAheadBehind::default();
        self.remotes.clear();
        self.upstream_remote_name = None;
        self.upstream_remote_read_only = false;
        self.incoming_commits.clear();
        self.outgoing_commits.clear();
        self.commit_graph.clear();
        self.graph_rows.clear();
        self.submodules.clear();
        self.worktrees.clear();
        self.scroll_top = 0.0;
        self.status_message = None;
    }

    /// Transition back to the uninitialized state for the current workspace (e.g. if `.git` was removed).
    pub fn mark_not_a_git_repo(&mut self, workspace_root: Option<PathBuf>) {
        self.git_backend = None;
        self.commit_input_focused = false;
        self.pending_discard_confirm = None;
        self.context_target = None;
        self.ahead_behind = GitAheadBehind::default();
        self.remotes.clear();
        self.upstream_remote_name = None;
        self.upstream_remote_read_only = false;
        self.scroll_top = 0.0;
        if let Some(root) = workspace_root.or_else(|| self.workspace_root.clone()) {
            self.workspace_root = Some(root.clone());
            self.repo = ScmRepository::empty(&root);
            self.repo_state = ScmRepoState::NotAGitRepository(root);
        } else {
            self.repo = ScmRepository::empty(PathBuf::from("."));
            self.repo_state = ScmRepoState::NoFolder;
        }
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return CursorShape::Default;
        }
        for (rect, target) in self.click_targets.read().iter().rev() {
            if rect.contains(pos) {
                return match target {
                    ScmClickTarget::CommitInput => CursorShape::Text,
                    _ => CursorShape::Pointer,
                };
            }
        }
        CursorShape::Default
    }

    fn compute_commit_input_height(&self, font: &FontMetrics) -> f32 {
        let line_count = self.commit_message.split('\n').count().clamp(1, 4);
        let line_h = (font.line_height * 0.95).max(16.0);
        (line_count as f32 * line_h + 12.0).max(32.0)
    }

    /// Returns the IME caret rectangle in window coordinates when the commit message box is focused.
    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !self.is_repo_active()
            || !self.commit_input_focused
            || !bounds.is_finite_positive()
            || !font.is_finite()
        {
            return None;
        }
        let header_h = 28.0;
        let input_padding = 10.0;
        let input_w = (bounds.width() - input_padding * 2.0).max(0.0);
        let input_h = self.compute_commit_input_height(font);
        let input_rect = Rect::from_xywh(
            bounds.min_x() + input_padding,
            bounds.min_y() + header_h + 8.0,
            input_w,
            input_h,
        );
        let text_size = font.font_size * 0.9;
        let inner_w = (input_w - 16.0).max(1.0);
        let input = self.input_state.read();
        let cursor = input.effective_cursor(&self.commit_message);
        let (line_idx, line_start, col_bytes) =
            CommitInputState::line_col_for_offset(&self.commit_message, cursor);
        let line_h = (font.line_height * 0.95).max(16.0);
        let scroll_x = input.compute_scroll_x(&self.commit_message, font, text_size, inner_w);
        let line_prefix = &self.commit_message[line_start..line_start + col_bytes];
        let cursor_w = font.text_width_sized(line_prefix, text_size);
        let caret_x = (input_rect.min_x() + 8.0 + cursor_w - scroll_x).clamp(
            input_rect.min_x() + 4.0,
            (input_rect.max_x() - 4.0).max(input_rect.min_x() + 4.0),
        );
        let caret_y = (input_rect.min_y() + 6.0 + line_idx as f32 * line_h - input.scroll_y)
            .clamp(input_rect.min_y() + 4.0, (input_rect.max_y() - line_h).max(input_rect.min_y() + 4.0));
        Some(Rect::from_xywh(
            caret_x,
            caret_y,
            2.0,
            font.line_height.min(input_h - 8.0).max(12.0),
        ))
    }

    pub fn open_workspace_git(&mut self, workspace_root: &Path) -> Result<bool, GitError> {
        let root_buf = workspace_root.to_path_buf();
        self.workspace_root = Some(root_buf.clone());
        self.scroll_top = 0.0;
        self.pending_discard_confirm = None;
        match GitCliBackend::discover_with_git_binary(workspace_root, &self.git_binary) {
            Ok(Some(backend)) => {
                self.git_backend = Some(Arc::new(backend));
                self.repo_state = ScmRepoState::Repository;
                self.upstream_remote_name = None;
                self.upstream_remote_read_only = false;
                self.status_message = None;
                self.refresh_from_git()?;
                Ok(true)
            }
            Ok(None) => {
                self.git_backend = None;
                self.repo = ScmRepository::empty(workspace_root);
                self.repo_state = ScmRepoState::NotAGitRepository(root_buf);
                self.ahead_behind = GitAheadBehind::default();
                self.remotes.clear();
                self.upstream_remote_name = None;
                self.upstream_remote_read_only = false;
                self.commit_input_focused = false;
                self.status_message = None;
                Ok(false)
            }
            Err(err) => {
                self.git_backend = None;
                self.repo = ScmRepository::empty(workspace_root);
                self.repo_state = ScmRepoState::NotAGitRepository(root_buf);
                self.ahead_behind = GitAheadBehind::default();
                self.remotes.clear();
                self.upstream_remote_name = None;
                self.upstream_remote_read_only = false;
                self.commit_input_focused = false;
                self.status_message = Some(err.to_string());
                Err(err)
            }
        }
    }

    /// Runs `git init` in the currently open non-git workspace folder, transitions to the
    /// active Git view, and immediately refreshes repository status.
    pub fn initialize_repository(&mut self) -> Result<PathBuf, GitError> {
        let root = match &self.repo_state {
            ScmRepoState::NotAGitRepository(p) => p.clone(),
            _ => match &self.workspace_root {
                Some(p) => p.clone(),
                None => {
                    let err = GitError::NotAGitRepository(PathBuf::from("."));
                    let msg = "Open a folder before initializing a Git repository.".to_string();
                    self.status_message = Some(msg.clone());
                    self.last_action = Some(ScmAction::OperationError { message: msg });
                    return Err(err);
                }
            },
        };

        match GitCliBackend::init_repo_with_git_binary(&root, &self.git_binary) {
            Ok(backend) => {
                self.git_backend = Some(Arc::new(backend));
                self.repo_state = ScmRepoState::Repository;
                self.status_message = None;
                self.scroll_top = 0.0;
                if let Err(err) = self.refresh_from_git() {
                    let msg = format!("Repository initialized, but status refresh failed: {err}");
                    self.status_message = Some(msg.clone());
                    self.last_action = Some(ScmAction::OperationError { message: msg });
                    return Err(err);
                }
                self.last_action = Some(ScmAction::InitializeRepository);
                Ok(root)
            }
            Err(err) => {
                self.git_backend = None;
                self.repo = ScmRepository::empty(&root);
                self.repo_state = ScmRepoState::NotAGitRepository(root);
                let msg = format!("Failed to initialize Git repository: {err}");
                self.status_message = Some(msg.clone());
                self.last_action = Some(ScmAction::OperationError { message: msg });
                Err(err)
            }
        }
    }

    pub fn refresh_from_git(&mut self) -> Result<(), GitError> {
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            let mut refreshed = ScmRepository::empty(backend.root());
            match refreshed.refresh_from_backend(backend.as_ref()) {
                Ok(()) => {
                    let branch_changed =
                        self.repo.current_branch.name != refreshed.current_branch.name;
                    self.repo = refreshed;
                    self.apply_untracked_mode();
                    self.repo_state = ScmRepoState::Repository;
                    if branch_changed {
                        self.upstream_remote_name = None;
                        self.ahead_behind.upstream = self.repo.current_branch.upstream.clone();
                    }
                    self.refresh_extended_metadata(backend.as_ref());
                    Ok(())
                }
                Err(GitError::NotAGitRepository(_)) => {
                    self.mark_not_a_git_repo(None);
                    Ok(())
                }
                Err(err) => Err(err),
            }
        } else if let ScmRepoState::NotAGitRepository(root) = self.repo_state.clone() {
            match GitCliBackend::discover_with_git_binary(&root, &self.git_binary) {
                Ok(Some(backend)) => {
                    let arc_backend: Arc<dyn GitBackend> = Arc::new(backend);
                    self.git_backend = Some(Arc::clone(&arc_backend));
                    self.repo_state = ScmRepoState::Repository;
                    self.status_message = None;
                    let mut refreshed = ScmRepository::empty(arc_backend.root());
                    refreshed.refresh_from_backend(arc_backend.as_ref())?;
                    self.repo = refreshed;
                    self.apply_untracked_mode();
                    self.upstream_remote_name = None;
                    self.ahead_behind.upstream = self.repo.current_branch.upstream.clone();
                    self.refresh_extended_metadata(arc_backend.as_ref());
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(GitError::GitNotFound) => Ok(()),
                Err(err) => Err(err),
            }
        } else {
            Ok(())
        }
    }

    fn query_upstream_remote_name(&self, backend: &dyn GitBackend) -> Option<String> {
        let branch = self.branch_name()?;
        backend.branch_remote(branch).ok().flatten()
    }

    /// Computes whether the active branch's upstream remote is read-only from the
    /// configured branch remote, upstream tracking ref, and known [`Self::remotes`].
    pub fn compute_upstream_remote_read_only(&self) -> bool {
        let upstream = self
            .ahead_behind
            .upstream
            .as_deref()
            .or(self.repo.current_branch.upstream.as_deref());
        resolve_upstream_remote(
            self.upstream_remote_name.as_deref(),
            upstream,
            &self.remotes,
        )
        .is_some_and(GitRemote::is_read_only)
    }

    /// Recomputes and caches [`Self::upstream_remote_read_only`].
    pub fn recompute_upstream_remote_read_only(&mut self) {
        self.upstream_remote_read_only = self.compute_upstream_remote_read_only();
    }

    /// Returns `true` when the active branch's upstream remote is read-only.
    pub fn is_upstream_remote_read_only(&self) -> bool {
        if self.remotes.is_empty() {
            self.upstream_remote_read_only
        } else {
            self.compute_upstream_remote_read_only()
        }
    }

    fn refresh_extended_metadata(&mut self, backend: &dyn GitBackend) {
        if backend.is_slow() {
            self.recompute_upstream_remote_read_only();
            return;
        }
        self.ahead_behind = backend.ahead_behind(None, None).unwrap_or_default();
        self.remotes = backend.list_remotes().unwrap_or_default();
        self.upstream_remote_name = self.query_upstream_remote_name(backend);
        self.recompute_upstream_remote_read_only();
        self.incoming_commits = backend.incoming_commits(20).unwrap_or_default();
        self.outgoing_commits = backend.outgoing_commits(20).unwrap_or_default();
        self.commit_graph = backend.commit_graph(40, true).unwrap_or_default();
        self.graph_rows = compute_commit_graph_lanes(&self.commit_graph);
        self.submodules = backend.list_submodules().unwrap_or_default();
        self.worktrees = backend.list_worktrees().unwrap_or_default();
    }

    /// Explicitly refresh commit graph, incoming/outgoing, remotes, submodules & worktrees.
    pub fn refresh_graph_and_sync_status(&mut self) {
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            self.ahead_behind = backend.ahead_behind(None, None).unwrap_or_default();
            self.remotes = backend.list_remotes().unwrap_or_default();
            self.upstream_remote_name = self.query_upstream_remote_name(backend.as_ref());
            self.recompute_upstream_remote_read_only();
            self.incoming_commits = backend.incoming_commits(20).unwrap_or_default();
            self.outgoing_commits = backend.outgoing_commits(20).unwrap_or_default();
            self.commit_graph = backend.commit_graph(40, true).unwrap_or_default();
            self.graph_rows = compute_commit_graph_lanes(&self.commit_graph);
            self.submodules = backend.list_submodules().unwrap_or_default();
            self.worktrees = backend.list_worktrees().unwrap_or_default();
        }
    }

    /// Inspect a commit from the Commit Graph (selecting it and computing changed file paths).
    pub fn inspect_commit(&mut self, hash: &str) -> Vec<PathBuf> {
        self.selected_commit_hash = Some(hash.to_string());
        let mut files = Vec::new();
        if !hash.is_empty() && !hash.starts_with('-') {
            if let Some(backend) = &self.git_backend {
                let root = backend.root();
                let mut diff_tree = std::process::Command::new(&self.git_binary);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    diff_tree.creation_flags(CREATE_NO_WINDOW);
                }
                if let Ok(output) = diff_tree
                    .arg("-C")
                    .arg(root)
                    .args([
                        "diff-tree",
                        "--root",
                        "-m",
                        "--no-commit-id",
                        "--name-only",
                        "-r",
                        hash,
                    ])
                    .output()
                {
                    if output.status.success() {
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        for line in stdout.lines() {
                            let trimmed = line.trim();
                            if !trimmed.is_empty() {
                                let pb = PathBuf::from(trimmed);
                                if !files.contains(&pb) {
                                    files.push(pb);
                                }
                            }
                        }
                    }
                }
            }
        }
        self.selected_commit_files = files.clone();
        self.last_extended_action = Some(ScmExtendedAction::InspectCommit {
            hash: hash.to_string(),
            files: files.clone(),
        });
        files
    }

    pub fn branch_name(&self) -> Option<&str> {
        if !self.is_repo_active() {
            return None;
        }
        let name = self.repo.current_branch.name.trim();
        if name.is_empty() {
            None
        } else {
            Some(name)
        }
    }

    fn require_backend(&self) -> Result<Arc<dyn GitBackend>, GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        self.git_backend
            .as_ref()
            .cloned()
            .ok_or_else(|| GitError::NotAGitRepository(self.repo.root.clone()))
    }

    fn record_op_error(&mut self, err: &GitError) {
        let msg = err.to_string();
        self.status_message = Some(msg.clone());
        self.last_action = Some(ScmAction::OperationError { message: msg });
    }

    // ── Staging / Unstaging / Confirmed Discard ──────────────────────────────

    pub fn stage_file(&mut self, path: &Path) -> Result<(), GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        let target = self
            .find_entry(path, Some("workingTree"))
            .or_else(|| self.find_entry(path, Some("untracked")))
            .or_else(|| self.find_entry(path, Some("merge")))
            .map(|e| e.path)
            .unwrap_or_else(|| self.normalize_repo_path(path));
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            backend.stage(&target)?;
            self.refresh_from_git()?;
        } else {
            self.repo.stage_file(&target);
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::StageFile(target));
        Ok(())
    }

    pub fn unstage_file(&mut self, path: &Path) -> Result<(), GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        let target = self
            .find_entry(path, Some("index"))
            .map(|e| e.path)
            .unwrap_or_else(|| self.normalize_repo_path(path));
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            backend.unstage(&target)?;
            self.refresh_from_git()?;
        } else {
            self.repo.unstage_file(&target);
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::UnstageFile(target));
        Ok(())
    }

    pub fn stage_all(&mut self) -> Result<(), GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            backend.stage_all()?;
            self.refresh_from_git()?;
        } else {
            self.repo.stage_all();
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::StageAll);
        Ok(())
    }

    pub fn unstage_all(&mut self) -> Result<(), GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            backend.unstage_all()?;
            self.refresh_from_git()?;
        } else {
            self.repo.unstage_all();
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::UnstageAll);
        Ok(())
    }

    /// Stage a single unified diff hunk (`hunk_index`) of `path`.
    pub fn stage_hunk(&mut self, path: &Path, hunk_index: usize) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.stage_hunk(path, hunk_index)?;
        self.refresh_from_git()?;
        self.status_message = None;
        self.last_extended_action = Some(ScmExtendedAction::StageHunk {
            path: path.to_path_buf(),
            hunk_index,
        });
        Ok(())
    }

    /// Unstage a single unified diff hunk (`hunk_index`) of `path`.
    pub fn unstage_hunk(&mut self, path: &Path, hunk_index: usize) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.unstage_hunk(path, hunk_index)?;
        self.refresh_from_git()?;
        self.status_message = None;
        self.last_extended_action = Some(ScmExtendedAction::UnstageHunk {
            path: path.to_path_buf(),
            hunk_index,
        });
        Ok(())
    }

    /// Stage selected 1-based line numbers in `path`.
    pub fn stage_lines(&mut self, path: &Path, selected_lines: &[usize]) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.stage_lines(path, selected_lines)?;
        self.refresh_from_git()?;
        self.status_message = None;
        Ok(())
    }

    /// Stage changes from an in-memory editor buffer (`buffer_text`) intersecting
    /// `selected_ranges` (1-based inclusive `(start_line, end_line)`) directly into the Git index.
    /// Returns `Ok(true)` when staged, or `Ok(false)` when no changes intersected the selection.
    pub fn stage_buffer_ranges(
        &mut self,
        path: &Path,
        buffer_text: &str,
        selected_ranges: &[(usize, usize)],
    ) -> Result<bool, GitError> {
        let backend = self.require_backend()?;
        let staged = backend.stage_buffer_ranges(path, buffer_text, selected_ranges)?;
        if staged {
            self.refresh_from_git()?;
            self.status_message = None;
        }
        Ok(staged)
    }

    /// Unstage selected 1-based line numbers in `path`.
    pub fn unstage_lines(&mut self, path: &Path, selected_lines: &[usize]) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.unstage_lines(path, selected_lines)?;
        self.refresh_from_git()?;
        self.status_message = None;
        Ok(())
    }

    pub fn diff_hunks(&self, path: &Path, staged: bool) -> Result<Vec<GitDiffHunk>, GitError> {
        let backend = self.require_backend()?;
        backend.diff_hunks(path, staged)
    }

    pub fn gutter_diff(&self, path: &Path) -> Result<Vec<GitGutterChange>, GitError> {
        let backend = self.require_backend()?;
        backend.gutter_diff(path)
    }

    /// Open a [`GutterDiffPeekView`] for `path` at `cursor_line_1based`.
    pub fn open_gutter_diff_peek(
        &self,
        path: &Path,
        cursor_line_1based: usize,
    ) -> Result<GutterDiffPeekView, GitError> {
        let backend = self.require_backend()?;
        let mut peek = GutterDiffPeekView::new();
        peek.open_from_backend(backend.as_ref(), path, cursor_line_1based)?;
        Ok(peek)
    }

    /// List untracked files where `untracked_mode` puts them. Call after the repository
    /// state is replaced by a new read of `git status`.
    pub fn apply_untracked_mode(&mut self) {
        match self.untracked_mode {
            UntrackedChangesMode::Separate => {}
            UntrackedChangesMode::Hidden => self.repo.untracked.clear(),
            UntrackedChangesMode::Mixed => {
                if self.repo.untracked.is_empty() {
                    return;
                }
                let untracked = std::mem::take(&mut self.repo.untracked);
                self.repo.changes.extend(untracked);
                self.repo.changes.sort_by(|a, b| a.path.cmp(&b.path));
            }
        }
    }

    /// Change `git.untrackedChanges` and list the files again to match.
    pub fn set_untracked_mode(&mut self, mode: UntrackedChangesMode) {
        if self.untracked_mode == mode {
            return;
        }
        self.untracked_mode = mode;
        if self.git_backend.is_some() {
            if let Err(err) = self.refresh_from_git() {
                self.record_op_error(&err);
            }
        } else {
            self.apply_untracked_mode();
        }
    }

    /// Whether `path` is listed in Changes as a file git does not track yet.
    fn is_untracked_change(&self, path: &Path) -> bool {
        self.repo
            .changes
            .iter()
            .any(|e| e.path == path && e.status == GitStatusKind::Untracked)
    }

    /// Request discard confirmation without modifying disk (UI clicks ALWAYS go through this).
    pub fn request_discard(&mut self, path: PathBuf, is_untracked: bool) {
        let is_untracked = is_untracked || self.is_untracked_change(&path);
        let confirm = PendingDiscardConfirm { path, is_untracked };
        self.pending_discard_confirm = Some(confirm.clone());
        self.last_extended_action = Some(ScmExtendedAction::DiscardPendingConfirmation(confirm));
    }

    /// Cancel pending discard confirmation without touching files.
    pub fn cancel_pending_discard(&mut self) {
        if let Some(pending) = self.pending_discard_confirm.take() {
            self.last_extended_action = Some(ScmExtendedAction::DiscardCancelled(pending.path));
        }
    }

    /// Execute the pending confirmed discard for tracked or untracked files.
    pub fn confirm_pending_discard(&mut self) -> Result<Option<PathBuf>, GitError> {
        let Some(pending) = self.pending_discard_confirm.take() else {
            return Ok(None);
        };
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            if pending.is_untracked {
                backend.discard_untracked(&pending.path)?;
            } else {
                backend.discard_tracked(&pending.path)?;
            }
            self.refresh_from_git()?;
        } else if pending.is_untracked {
            self.repo.untracked.retain(|e| e.path != pending.path);
            self.repo.changes.retain(|e| e.path != pending.path);
        } else {
            self.repo.discard_file(&pending.path);
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::DiscardChanges(pending.path.clone()));
        Ok(Some(pending.path))
    }

    /// Direct programmatic discard (called by `window.rs` after `ScmAction::DiscardChanges`).
    pub fn discard_file(&mut self, path: &Path) -> Result<(), GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        let tracked_entry = self.find_entry(path, Some("workingTree"));
        let untracked_entry = self.find_entry(path, Some("untracked"));
        let (target, is_untracked) = if let Some(entry) = tracked_entry {
            let untracked = entry.status == GitStatusKind::Untracked;
            (entry.path, untracked)
        } else if let Some(entry) = untracked_entry {
            (entry.path, true)
        } else {
            (self.normalize_repo_path(path), false)
        };
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            if is_untracked {
                backend.discard_untracked(&target)?;
            } else {
                backend.discard_tracked(&target)?;
            }
            self.refresh_from_git()?;
        } else if is_untracked {
            self.repo.untracked.retain(|e| e.path != target);
            self.repo.changes.retain(|e| e.path != target);
        } else {
            self.repo.discard_file(&target);
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::DiscardChanges(target));
        Ok(())
    }

    /// Discard all unstaged tracked and untracked changes in the working tree.
    /// Returns the list of repository-relative paths discarded.
    pub fn discard_all(&mut self) -> Result<Vec<PathBuf>, GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        let tracked: Vec<PathBuf> = self.repo.changes.iter().map(|e| e.path.clone()).collect();
        let untracked: Vec<PathBuf> = self.repo.untracked.iter().map(|e| e.path.clone()).collect();
        self.discard_path_sets(&tracked, &untracked)
    }

    /// Discard all changes belonging to a single VS Code `scmResourceGroup`
    /// (`"workingTree"`, `"untracked"`, or `"merge"`). Staged (`"index"`) changes are left intact.
    pub fn discard_all_in_group(&mut self, group: &str) -> Result<Vec<PathBuf>, GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        match group {
            "index" => Ok(Vec::new()),
            "untracked" => {
                let untracked: Vec<PathBuf> =
                    self.repo.untracked.iter().map(|e| e.path.clone()).collect();
                self.discard_path_sets(&[], &untracked)
            }
            "merge" => {
                let tracked: Vec<PathBuf> = self
                    .repo
                    .changes
                    .iter()
                    .filter(|e| e.status == GitStatusKind::Conflicted)
                    .map(|e| e.path.clone())
                    .collect();
                self.discard_path_sets(&tracked, &[])
            }
            "workingTree" => {
                let tracked: Vec<PathBuf> = self
                    .repo
                    .changes
                    .iter()
                    .filter(|e| e.status != GitStatusKind::Conflicted)
                    .map(|e| e.path.clone())
                    .collect();
                self.discard_path_sets(&tracked, &[])
            }
            _ => self.discard_all(),
        }
    }

    fn discard_path_sets(
        &mut self,
        tracked: &[PathBuf],
        untracked: &[PathBuf],
    ) -> Result<Vec<PathBuf>, GitError> {
        if tracked.is_empty() && untracked.is_empty() {
            return Ok(Vec::new());
        }
        // Untracked files listed in Changes are deleted, not checked out.
        let (moved, tracked): (Vec<PathBuf>, Vec<PathBuf>) = tracked
            .iter()
            .cloned()
            .partition(|p| self.is_untracked_change(p));
        let untracked: Vec<PathBuf> = untracked.iter().cloned().chain(moved).collect();
        let (tracked, untracked) = (tracked.as_slice(), untracked.as_slice());
        let mut discarded = Vec::with_capacity(tracked.len() + untracked.len());
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            for p in tracked {
                if let Err(err) = backend.discard_tracked(p) {
                    if !discarded.is_empty() {
                        let _ = self.refresh_from_git();
                    }
                    return Err(err);
                }
                discarded.push(p.clone());
            }
            for p in untracked {
                if let Err(err) = backend.discard_untracked(p) {
                    if !discarded.is_empty() {
                        let _ = self.refresh_from_git();
                    }
                    return Err(err);
                }
                discarded.push(p.clone());
            }
            self.refresh_from_git()?;
        } else {
            for p in tracked {
                if self.repo.discard_file(p) {
                    discarded.push(p.clone());
                }
            }
            for p in untracked {
                let before = self.repo.untracked.len() + self.repo.changes.len();
                self.repo.untracked.retain(|e| &e.path != p);
                self.repo.changes.retain(|e| &e.path != p);
                if self.repo.untracked.len() + self.repo.changes.len() < before {
                    discarded.push(p.clone());
                }
            }
        }
        self.pending_discard_confirm = None;
        self.status_message = None;
        if discarded.len() == 1 {
            self.last_action = Some(ScmAction::DiscardChanges(discarded[0].clone()));
        } else if !discarded.is_empty() {
            self.last_action = Some(ScmAction::Refresh);
        }
        Ok(discarded)
    }

    /// Stage every file in a specific VS Code `scmResourceGroup`
    /// (`"workingTree"`, `"untracked"`, or `"merge"`). Returns the number of staged entries.
    pub fn stage_group(&mut self, group: &str) -> Result<usize, GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        let paths: Vec<PathBuf> = match group {
            "index" => return Ok(0),
            "untracked" => self.repo.untracked.iter().map(|e| e.path.clone()).collect(),
            "merge" => self
                .repo
                .changes
                .iter()
                .filter(|e| e.status == GitStatusKind::Conflicted)
                .map(|e| e.path.clone())
                .collect(),
            "workingTree" => self
                .repo
                .changes
                .iter()
                .filter(|e| e.status != GitStatusKind::Conflicted)
                .map(|e| e.path.clone())
                .collect(),
            _ => {
                let count = self.repo.changes.len() + self.repo.untracked.len();
                self.stage_all()?;
                return Ok(count);
            }
        };
        if paths.is_empty() {
            return Ok(0);
        }
        let count = self.stage_path_list(&paths)?;
        self.status_message = None;
        self.last_action = Some(ScmAction::StageAll);
        Ok(count)
    }

    /// Stage all unstaged and untracked files nested under `dir`.
    pub fn stage_folder(&mut self, dir: &Path) -> Result<usize, GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        let rel_dir = self.normalize_repo_path(dir);
        let paths: Vec<PathBuf> = self
            .repo
            .changes
            .iter()
            .chain(self.repo.untracked.iter())
            .filter(|e| path_in_folder(&e.path, &rel_dir))
            .map(|e| e.path.clone())
            .collect();
        if paths.is_empty() {
            return Ok(0);
        }
        let count = self.stage_path_list(&paths)?;
        self.status_message = None;
        self.last_action = Some(ScmAction::StageAll);
        Ok(count)
    }

    /// Stage files nested under `dir` filtered to a single VS Code `scmResourceGroup`
    /// (`"workingTree"`, `"untracked"`, or `"merge"`). Staged (`"index"`) returns `Ok(0)`.
    pub fn stage_folder_in_group(&mut self, dir: &Path, group: &str) -> Result<usize, GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        let rel_dir = self.normalize_repo_path(dir);
        let paths: Vec<PathBuf> = match group {
            "index" => return Ok(0),
            "untracked" => self
                .repo
                .untracked
                .iter()
                .filter(|e| path_in_folder(&e.path, &rel_dir))
                .map(|e| e.path.clone())
                .collect(),
            "merge" => self
                .repo
                .changes
                .iter()
                .filter(|e| {
                    e.status == GitStatusKind::Conflicted && path_in_folder(&e.path, &rel_dir)
                })
                .map(|e| e.path.clone())
                .collect(),
            "workingTree" => self
                .repo
                .changes
                .iter()
                .filter(|e| {
                    e.status != GitStatusKind::Conflicted && path_in_folder(&e.path, &rel_dir)
                })
                .map(|e| e.path.clone())
                .collect(),
            _ => return self.stage_folder(dir),
        };
        if paths.is_empty() {
            return Ok(0);
        }
        let count = self.stage_path_list(&paths)?;
        self.status_message = None;
        self.last_action = Some(ScmAction::StageAll);
        Ok(count)
    }

    /// Unstage all staged files nested under `dir`.
    pub fn unstage_folder(&mut self, dir: &Path) -> Result<usize, GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        let rel_dir = self.normalize_repo_path(dir);
        let paths: Vec<PathBuf> = self
            .repo
            .staged
            .iter()
            .filter(|e| path_in_folder(&e.path, &rel_dir))
            .map(|e| e.path.clone())
            .collect();
        if paths.is_empty() {
            return Ok(0);
        }
        let mut count = 0;
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            for p in &paths {
                if let Err(err) = backend.unstage(p) {
                    if count > 0 {
                        let _ = self.refresh_from_git();
                    }
                    return Err(err);
                }
                count += 1;
            }
            self.refresh_from_git()?;
        } else {
            for p in &paths {
                if self.repo.unstage_file(p) {
                    count += 1;
                }
            }
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::UnstageAll);
        Ok(count)
    }

    fn stage_path_list(&mut self, paths: &[PathBuf]) -> Result<usize, GitError> {
        let mut count = 0;
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            for p in paths {
                if let Err(err) = backend.stage(p) {
                    if count > 0 {
                        let _ = self.refresh_from_git();
                    }
                    return Err(err);
                }
                count += 1;
            }
            self.refresh_from_git()?;
        } else {
            for p in paths {
                if self.repo.stage_file(p) {
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    // ── Full M6.3 Git Operations wired to `rustcode_protocols::git` ──────────

    pub fn push(&mut self, opts: &GitPushOptions) -> Result<String, GitError> {
        let backend = self.require_backend()?;
        match backend.push(opts) {
            Ok(out) => {
                let _ = self.refresh_from_git();
                self.status_message = Some("Pushed successfully".to_string());
                self.last_extended_action = Some(ScmExtendedAction::PushCompleted(out.clone()));
                Ok(out)
            }
            Err(e) => {
                self.record_op_error(&e);
                Err(e)
            }
        }
    }

    pub fn push_force_with_lease(
        &mut self,
        remote: Option<String>,
        branch: Option<String>,
        askpass: Option<GitAskPassCredentials>,
    ) -> Result<String, GitError> {
        self.push(&GitPushOptions {
            remote,
            branch,
            force_with_lease: true,
            askpass,
            ..Default::default()
        })
    }

    pub fn pull(&mut self, opts: &GitPullOptions) -> Result<String, GitError> {
        let backend = self.require_backend()?;
        match backend.pull(opts) {
            Ok(out) => {
                let _ = self.refresh_from_git();
                self.status_message = Some("Pulled successfully".to_string());
                self.last_extended_action = Some(ScmExtendedAction::PullCompleted(out.clone()));
                Ok(out)
            }
            Err(e) => {
                self.record_op_error(&e);
                Err(e)
            }
        }
    }

    pub fn pull_rebase(
        &mut self,
        remote: Option<String>,
        branch: Option<String>,
        askpass: Option<GitAskPassCredentials>,
    ) -> Result<String, GitError> {
        self.pull(&GitPullOptions {
            remote,
            branch,
            rebase: true,
            askpass,
            ..Default::default()
        })
    }

    pub fn fetch(&mut self, opts: &GitFetchOptions) -> Result<String, GitError> {
        let backend = self.require_backend()?;
        match backend.fetch(opts) {
            Ok(out) => {
                let _ = self.refresh_from_git();
                self.status_message = Some("Fetched successfully".to_string());
                self.last_extended_action = Some(ScmExtendedAction::FetchCompleted(out.clone()));
                Ok(out)
            }
            Err(e) => {
                self.record_op_error(&e);
                Err(e)
            }
        }
    }

    pub fn sync(
        &mut self,
        rebase: bool,
        askpass: Option<&GitAskPassCredentials>,
    ) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        match backend.sync(rebase, askpass) {
            Ok(()) => {
                let _ = self.refresh_from_git();
                self.status_message = Some("Synchronized with remote".to_string());
                self.last_extended_action = Some(ScmExtendedAction::SyncCompleted);
                Ok(())
            }
            Err(e) => {
                self.record_op_error(&e);
                Err(e)
            }
        }
    }

    pub fn publish_branch(
        &mut self,
        remote: Option<&str>,
        branch: Option<&str>,
        askpass: Option<&GitAskPassCredentials>,
    ) -> Result<String, GitError> {
        let backend = self.require_backend()?;
        match backend.publish(remote, branch, askpass) {
            Ok(out) => {
                let _ = self.refresh_from_git();
                self.status_message = Some("Published branch".to_string());
                self.last_extended_action = Some(ScmExtendedAction::PushCompleted(out.clone()));
                Ok(out)
            }
            Err(e) => {
                self.record_op_error(&e);
                Err(e)
            }
        }
    }

    pub fn clone_repository(&mut self, opts: &GitCloneOptions) -> Result<PathBuf, GitError> {
        match clone_repo_with_git_binary(&self.git_binary, opts, None) {
            Ok(backend) => {
                let dest = backend.root().to_path_buf();
                self.set_git_backend(Arc::new(backend));
                self.status_message = Some(format!("Cloned into {}", dest.display()));
                Ok(dest)
            }
            Err(e) => {
                self.record_op_error(&e);
                Err(e)
            }
        }
    }

    pub fn list_remotes(&self) -> Result<Vec<GitRemote>, GitError> {
        self.require_backend()?.list_remotes()
    }

    pub fn add_remote(&mut self, name: &str, url: &str) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.add_remote(name, url)?;
        self.refresh_graph_and_sync_status();
        Ok(())
    }

    pub fn remove_remote(&mut self, name: &str) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.remove_remote(name)?;
        self.refresh_graph_and_sync_status();
        Ok(())
    }

    pub fn set_remote_url(&mut self, name: &str, url: &str, push: bool) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.set_remote_url(name, url, push)?;
        self.refresh_graph_and_sync_status();
        Ok(())
    }

    pub fn undo_last_commit(&mut self) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        match backend.undo_last_commit() {
            Ok(()) => {
                let _ = self.refresh_from_git();
                self.status_message = Some("Undid last commit (changes staged)".to_string());
                self.last_extended_action = Some(ScmExtendedAction::UndoLastCommit);
                Ok(())
            }
            Err(e) => {
                self.record_op_error(&e);
                Err(e)
            }
        }
    }

    pub fn merge(&mut self, branch: &str, opts: &GitMergeOptions) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        let res = backend.merge(branch, opts);
        let _ = self.refresh_from_git();
        if let Err(ref e) = res {
            self.record_op_error(e);
        }
        res
    }

    pub fn merge_abort(&mut self) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.merge_abort()?;
        self.refresh_from_git()
    }

    pub fn merge_continue(&mut self) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.merge_continue()?;
        self.refresh_from_git()
    }

    pub fn rebase(&mut self, upstream: &str, opts: &GitRebaseOptions) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        let res = backend.rebase(upstream, opts);
        let _ = self.refresh_from_git();
        if let Err(ref e) = res {
            self.record_op_error(e);
        }
        res
    }

    pub fn rebase_abort(&mut self) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.rebase_abort()?;
        self.refresh_from_git()
    }

    pub fn rebase_continue(&mut self) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.rebase_continue()?;
        self.refresh_from_git()
    }

    pub fn rebase_skip(&mut self) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.rebase_skip()?;
        self.refresh_from_git()
    }

    pub fn cherry_pick(&mut self, commit: &str) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        let res = backend.cherry_pick(commit);
        let _ = self.refresh_from_git();
        if let Err(ref e) = res {
            self.record_op_error(e);
        }
        res
    }

    pub fn cherry_pick_abort(&mut self) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.cherry_pick_abort()?;
        self.refresh_from_git()
    }

    pub fn cherry_pick_continue(&mut self) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.cherry_pick_continue()?;
        self.refresh_from_git()
    }

    pub fn revert(&mut self, commit: &str, no_commit: bool) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.revert(commit, no_commit)?;
        self.refresh_from_git()
    }

    pub fn reset(&mut self, target: &str, mode: GitResetMode) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.reset(target, mode)?;
        self.refresh_from_git()
    }

    pub fn bisect_start(&mut self, bad: Option<&str>, good: &[&str]) -> Result<String, GitError> {
        let backend = self.require_backend()?;
        let out = backend.bisect_start(bad, good)?;
        let _ = self.refresh_from_git();
        Ok(out)
    }

    pub fn bisect_good(&mut self, rev: Option<&str>) -> Result<String, GitError> {
        let backend = self.require_backend()?;
        let out = backend.bisect_good(rev)?;
        let _ = self.refresh_from_git();
        Ok(out)
    }

    pub fn bisect_bad(&mut self, rev: Option<&str>) -> Result<String, GitError> {
        let backend = self.require_backend()?;
        let out = backend.bisect_bad(rev)?;
        let _ = self.refresh_from_git();
        Ok(out)
    }

    pub fn bisect_reset(&mut self) -> Result<String, GitError> {
        let backend = self.require_backend()?;
        let out = backend.bisect_reset()?;
        let _ = self.refresh_from_git();
        Ok(out)
    }

    pub fn bisect_log(&self) -> Result<String, GitError> {
        self.require_backend()?.bisect_log()
    }

    pub fn list_stashes(&self) -> Result<Vec<GitStashEntry>, GitError> {
        self.require_backend()?.stash_list()
    }

    pub fn stash_push(
        &mut self,
        message: Option<&str>,
        include_untracked: bool,
    ) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.stash_push(message, include_untracked)?;
        self.refresh_from_git()
    }

    pub fn stash_apply(&mut self, index: usize) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.stash_apply(index)?;
        self.refresh_from_git()
    }

    pub fn stash_pop(&mut self, index: usize) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.stash_pop(index)?;
        self.refresh_from_git()
    }

    pub fn stash_drop(&mut self, index: usize) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.stash_drop(index)?;
        self.refresh_from_git()
    }

    pub fn list_branches(&self) -> Result<Vec<GitBranchEntry>, GitError> {
        self.require_backend()?.list_branches()
    }

    pub fn checkout(&mut self, target: &str) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.checkout(target)?;
        self.refresh_from_git()
    }

    pub fn create_branch(&mut self, name: &str, checkout: bool) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.create_branch(name, checkout)?;
        self.refresh_from_git()
    }

    pub fn delete_branch(&mut self, name: &str, force: bool) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.delete_branch(name, force)?;
        self.refresh_from_git()
    }

    pub fn list_tags(&self) -> Result<Vec<GitTagEntry>, GitError> {
        self.require_backend()?.list_tags()
    }

    pub fn create_tag(&mut self, name: &str, message: Option<&str>) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.create_tag(name, message)?;
        self.refresh_graph_and_sync_status();
        Ok(())
    }

    pub fn delete_tag(&mut self, name: &str) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.delete_tag(name)?;
        self.refresh_graph_and_sync_status();
        Ok(())
    }

    pub fn blame(&self, path: &Path) -> Result<Vec<BlameLine>, GitError> {
        self.require_backend()?.blame(path)
    }

    pub fn submodule_update(&mut self, init: bool, recursive: bool) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.submodule_update(init, recursive)?;
        self.refresh_graph_and_sync_status();
        Ok(())
    }

    pub fn add_worktree(
        &mut self,
        path: &Path,
        branch_or_ref: &str,
        create_branch: bool,
    ) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.add_worktree(path, branch_or_ref, create_branch)?;
        self.refresh_graph_and_sync_status();
        Ok(())
    }

    pub fn remove_worktree(&mut self, path: &Path, force: bool) -> Result<(), GitError> {
        let backend = self.require_backend()?;
        backend.remove_worktree(path, force)?;
        self.refresh_graph_and_sync_status();
        Ok(())
    }

    pub fn diff_for_file(&self, path: &Path, staged: bool) -> Result<String, GitError> {
        if let Some(backend) = &self.git_backend {
            backend.diff(path, staged)
        } else if let Some((orig, modif)) = self.repo.get_file_diff(path) {
            Ok(format!(
                "--- a/{}\n+++ b/{}\n- {}\n+ {}\n",
                path.display(),
                path.display(),
                orig,
                modif
            ))
        } else {
            Ok(String::new())
        }
    }

    pub fn set_commit_message(&mut self, msg: &str) {
        self.commit_message = msg.to_string();
        let mut input = self.input_state.write();
        input.cursor = self.commit_message.len();
        input.clear_selection();
        input.record_synced(&self.commit_message);
    }

    pub fn commit_selection_range(&self) -> Option<(usize, usize)> {
        self.input_state.read().selection_range(&self.commit_message)
    }

    pub fn commit_with_message(&mut self, message: &str) -> Result<String, String> {
        let opts = self.commit_options.clone();
        self.commit_with_options(message, &opts)
    }

    /// Execute commit with explicit [`GitCommitOptions`] (`amend`, `signoff`, `gpg_sign`, `no_verify`).
    pub fn commit_with_options(
        &mut self,
        message: &str,
        options: &GitCommitOptions,
    ) -> Result<String, String> {
        if !self.is_repo_active() {
            let err = "No Git repository open".to_string();
            self.status_message = Some(err.clone());
            self.last_action = Some(ScmAction::OperationError {
                message: err.clone(),
            });
            return Err(err);
        }
        let msg = message.trim().to_string();
        if msg.is_empty() && !options.amend {
            let err = "Cannot commit empty message".to_string();
            self.status_message = Some(err.clone());
            self.commit_input_focused = true;
            self.last_action = Some(ScmAction::OperationError {
                message: err.clone(),
            });
            return Err(err);
        }
        let use_extended = options.amend
            || options.signoff
            || options.gpg_sign
            || options.no_verify
            || options.allow_empty;
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            let res = if use_extended {
                backend.commit_with_options(&msg, options)
            } else {
                backend.commit(&msg)
            };
            match res {
                Ok(commit) => {
                    self.input_state.write().record_commit_history(&msg);
                    self.commit_message.clear();
                    self.input_state.write().reset_after_commit();
                    // Reset one-shot amend flag after successful amend commit
                    if options.amend {
                        self.commit_options.amend = false;
                    }
                    if let Err(err) = self.refresh_from_git() {
                        self.status_message = Some(err.to_string());
                    } else {
                        let short_hash = &commit.hash[..commit.hash.len().min(7)];
                        self.status_message = Some(format!("Committed: {}", short_hash));
                    }
                    self.last_action = Some(ScmAction::Commit { message: msg });
                    Ok(commit.hash)
                }
                Err(e) => {
                    let err = e.to_string();
                    self.status_message = Some(err.clone());
                    self.last_action = Some(ScmAction::OperationError {
                        message: err.clone(),
                    });
                    Err(err)
                }
            }
        } else {
            match self.repo.commit(&msg) {
                Ok(commit) => {
                    self.input_state.write().record_commit_history(&msg);
                    self.commit_message.clear();
                    self.input_state.write().reset_after_commit();
                    self.status_message = Some(format!("Committed: {}", commit.hash));
                    self.last_action = Some(ScmAction::Commit { message: msg });
                    Ok(commit.hash)
                }
                Err(e) => {
                    self.status_message = Some(e.clone());
                    self.last_action = Some(ScmAction::OperationError {
                        message: e.clone(),
                    });
                    Err(e)
                }
            }
        }
    }

    pub fn execute_commit(&mut self) -> Result<String, String> {
        let msg = self.commit_message.clone();
        let opts = self.commit_options.clone();
        self.commit_with_options(&msg, &opts)
    }

    /// Commit staged changes using `message`, or the current SCM commit input box when `None`.
    pub fn commit(&mut self, message: Option<&str>) -> Result<String, String> {
        match message {
            Some(msg) => self.commit_with_message(msg),
            None => self.execute_commit(),
        }
    }

    /// Build Tree-view rows grouped by parent directory for a section's entries.
    pub fn build_tree_rows(
        &self,
        section_prefix: &str,
        entries: &[(usize, &GitStatusEntry)],
    ) -> Vec<ScmTreeRow> {
        let mut by_dir: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for &(orig_idx, entry) in entries {
            let dir = entry
                .path
                .parent()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .filter(|s| !s.is_empty())
                .unwrap_or_default();
            by_dir.entry(dir).or_default().push(orig_idx);
        }

        let mut rows = Vec::new();
        for (dir, indices) in by_dir {
            if dir.is_empty() {
                for idx in indices {
                    rows.push(ScmTreeRow::File {
                        entry_index: idx,
                        depth: 0,
                    });
                }
            } else {
                let key = format!("{section_prefix}:{dir}");
                let collapsed = self.collapsed_tree_dirs.contains(&key);
                rows.push(ScmTreeRow::Directory {
                    key,
                    name: dir,
                    depth: 0,
                    collapsed,
                    file_count: indices.len(),
                });
                if !collapsed {
                    for idx in indices {
                        rows.push(ScmTreeRow::File {
                            entry_index: idx,
                            depth: 1,
                        });
                    }
                }
            }
        }
        rows
    }

    #[cfg(test)]
    pub(crate) fn target_rect(&self, target: ScmClickTarget) -> Option<Rect> {
        self.click_targets
            .read()
            .iter()
            .rev()
            .find(|(_, t)| *t == target)
            .map(|(r, _)| *r)
    }

    fn render_ext_providers(
        &self,
        bounds: Rect,
        mut y: f32,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
        targets: &mut Vec<(Rect, ScmClickTarget)>,
    ) -> f32 {
        let section_h = 22.0;
        let row_h = 22.0;
        for provider in &self.ext_providers {
            if y >= bounds.max_y() {
                break;
            }
            let badge_count = provider.count.map(|c| c as usize).unwrap_or_else(|| {
                provider.groups.iter().map(|g| g.resource_states.len()).sum()
            });
            let prov_hdr = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
            render_section_header(
                scene,
                prov_hdr,
                false,
                &provider.label,
                Some(badge_count),
                theme,
                font,
            );
            y += section_h + 2.0;

            if provider.input_box.visible && y + 24.0 <= bounds.max_y() {
                let ib_rect = Rect::from_xywh(
                    bounds.min_x() + 10.0,
                    y,
                    (bounds.width() - 20.0).max(0.0),
                    24.0,
                );
                scene.push_quad(
                    Quad::new(ib_rect)
                        .with_background(theme.widgets.input_bg)
                        .with_border(theme.panel_border, 1.0)
                        .with_corner_radius(2.0),
                );
                let text = if !provider.input_box.value.is_empty() {
                    provider.input_box.value.as_str()
                } else {
                    provider.input_box.placeholder.as_str()
                };
                if !text.is_empty() && ib_rect.width() > 12.0 {
                    let fg = if !provider.input_box.value.is_empty() {
                        theme.editor_foreground
                    } else {
                        theme.chrome.description_fg
                    };
                    scene.push_text(
                        GlyphRun::new(
                            text.to_string(),
                            Point::new(ib_rect.min_x() + 6.0, ib_rect.min_y() + 4.0),
                            Rect::from_xywh(
                                ib_rect.min_x() + 6.0,
                                ib_rect.min_y() + 4.0,
                                (ib_rect.width() - 12.0).max(0.0),
                                font.line_height.min(18.0),
                            ),
                            fg,
                            font.font_size * 0.85,
                        )
                        .with_font_metrics(font),
                    );
                }
                y += 28.0;
            }

            if let Some(btn) = &provider.action_button {
                if y + 24.0 <= bounds.max_y() {
                    let title = btn
                        .get("command")
                        .and_then(|c| c.get("title"))
                        .and_then(|v| v.as_str())
                        .or_else(|| btn.get("title").and_then(|v| v.as_str()))
                        .unwrap_or("Action");
                    let enabled = btn.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                    let btn_rect = Rect::from_xywh(
                        bounds.min_x() + 10.0,
                        y,
                        (bounds.width() - 20.0).max(0.0),
                        24.0,
                    );
                    scene.push_quad(
                        Quad::new(btn_rect)
                            .with_background(theme.command_palette_selected_bg)
                            .with_corner_radius(3.0),
                    );
                    if btn_rect.width() > 12.0 {
                        scene.push_text(
                            GlyphRun::new(
                                title.to_string(),
                                Point::new(btn_rect.min_x() + 8.0, btn_rect.min_y() + 4.0),
                                Rect::from_xywh(
                                    btn_rect.min_x() + 8.0,
                                    btn_rect.min_y() + 4.0,
                                    (btn_rect.width() - 16.0).max(0.0),
                                    font.line_height.min(18.0),
                                ),
                                theme.activity_bar_fg,
                                font.font_size * 0.85,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    if enabled {
                        targets.push((
                            btn_rect,
                            ScmClickTarget::ExtActionButton(provider.id.clone()),
                        ));
                    }
                    y += 28.0;
                }
            }

            for (g_idx, group) in provider.groups.iter().enumerate() {
                if group.hide_when_empty && group.resource_states.is_empty() {
                    continue;
                }
                if y >= bounds.max_y() {
                    break;
                }
                let g_hdr = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
                render_group_row(
                    scene,
                    g_hdr,
                    false,
                    &group.label,
                    group.resource_states.len(),
                    theme,
                    font,
                );
                y += section_h;
                for (r_idx, res) in group.resource_states.iter().enumerate() {
                    if y >= bounds.max_y() {
                        break;
                    }
                    let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                    targets.push((
                        row_rect,
                        ScmClickTarget::ExtResource(provider.id.clone(), g_idx, r_idx),
                    ));
                    let file_label = res
                        .resource_uri
                        .rsplit('/')
                        .next()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&res.resource_uri);
                    let badge = res
                        .decorations
                        .as_ref()
                        .and_then(|d| d.get("tooltip").and_then(|v| v.as_str()))
                        .filter(|s| !s.is_empty())
                        .map(|t| format!("  [{t}]"))
                        .unwrap_or_default();
                    let text = format!("{file_label}{badge}");
                    let tx = bounds.min_x() + 16.0;
                    let ty = y + ((row_h - font.line_height) * 0.5).max(0.0);
                    let tw = (bounds.width() - 24.0).max(0.0);
                    if tw > 0.0 {
                        scene.push_text(
                            GlyphRun::new(
                                text,
                                Point::new(tx, ty),
                                Rect::from_xywh(tx, ty, tw, font.line_height.min(row_h)),
                                theme.sidebar_fg,
                                font.font_size * 0.85,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    y += row_h;
                }
            }
            y += 6.0;
        }
        y
    }
}

impl View for ScmView {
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
        let mut targets = Vec::new();
        *self.selected_row_rect.write() = None;

        // 1. Sidebar Background & Border
        scene.push_quad(
            Quad::new(bounds)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.sidebar_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );

        // 2. Header (height 28.0, matching Explorer / Search / Extensions)
        let header_h = 28.0;

        let is_active = self.is_repo_active();
        // The branch is in the status bar and the graph; the title stays plain, as in VS Code.
        let title_text = self.localizer.t("scm.title", "Source Control");

        let title_right_reserve = if is_active { 120.0 } else { 16.0 };
        let title_w = (bounds.width() - 12.0 - title_right_reserve).max(0.0);
        let title_y = bounds.min_y() + ((header_h - font.line_height) * 0.5).max(0.0);
        if title_w > 0.0 {
            scene.push_text(
                GlyphRun::new(
                    title_text,
                    Point::new(bounds.min_x() + 12.0, title_y),
                    Rect::from_xywh(
                        bounds.min_x() + 12.0,
                        title_y,
                        title_w,
                        font.line_height.min(header_h),
                    ),
                    theme.sidebar_header_fg,
                    theme.modern.title_size(font.font_size),
                )
                .with_font_metrics(font)
                .with_style(theme.modern.enabled, false, false),
            );
        }

        if !is_active {
            *self.last_tree_rect.write() = Rect::zero();
            *self.last_tree_content_height.write() = 0.0;
            if !self.ext_providers.is_empty() {
                let body = Rect::from_xywh(
                    bounds.min_x(),
                    bounds.min_y() + header_h,
                    bounds.width(),
                    (bounds.height() - header_h).max(0.0),
                );
                scene.push_clip(body);
                self.render_ext_providers(
                    body,
                    body.min_y() + 6.0,
                    theme,
                    font,
                    scene,
                    &mut targets,
                );
                scene.pop_clip();
            } else {
                self.render_empty_state(bounds, header_h, theme, font, scene, &mut targets);
            }
            *self.click_targets.write() = targets;
            return;
        }

        // Header Actions (active repo only): Tree/List, Sync, Refresh, Stage All [+], Unstage All [-]
        let btn_y = bounds.min_y() + ((header_h - 20.0) * 0.5).max(0.0);
        let icon_size = (font.font_size * 0.92).max(11.0);

        let btn_view_mode = Rect::from_xywh(bounds.max_x() - 112.0, btn_y, 20.0, 20.0);
        targets.push((btn_view_mode, ScmClickTarget::ToggleViewModeButton));
        self.push_header_icon(
            scene,
            match self.view_mode {
                ScmViewMode::List => "$(list-tree)",
                ScmViewMode::Tree => "$(list-flat)",
            },
            btn_view_mode,
            theme,
            font,
            icon_size,
        );

        let btn_sync = Rect::from_xywh(bounds.max_x() - 90.0, btn_y, 20.0, 20.0);
        targets.push((btn_sync, ScmClickTarget::SyncButton));
        self.push_header_icon(scene, "$(sync)", btn_sync, theme, font, icon_size);

        let btn_refresh = Rect::from_xywh(bounds.max_x() - 68.0, btn_y, 20.0, 20.0);
        targets.push((btn_refresh, ScmClickTarget::RefreshButton));
        self.push_header_icon(scene, "$(refresh)", btn_refresh, theme, font, icon_size);

        let btn_stage_all = Rect::from_xywh(bounds.max_x() - 46.0, btn_y, 20.0, 20.0);
        targets.push((btn_stage_all, ScmClickTarget::StageAllButton));
        self.push_header_icon(scene, "$(add)", btn_stage_all, theme, font, icon_size);

        let btn_unstage_all = Rect::from_xywh(bounds.max_x() - 24.0, btn_y, 20.0, 20.0);
        targets.push((btn_unstage_all, ScmClickTarget::UnstageAllButton));
        self.push_header_icon(scene, "$(remove)", btn_unstage_all, theme, font, icon_size);

        let mut cur_y = bounds.min_y() + header_h + 8.0;

        // 3. Multi-line Commit Input Box + Subject Character Counter
        let input_padding = 10.0;
        let input_w = (bounds.width() - input_padding * 2.0).max(0.0);
        let input_h = self.compute_commit_input_height(font);
        let input_rect = Rect::from_xywh(bounds.min_x() + input_padding, cur_y, input_w, input_h);
        targets.push((input_rect, ScmClickTarget::CommitInput));
        self.input_state.write().set_layout(input_rect, font);

        let input_border_color = if self.commit_input_focused {
            theme.focus_border
        } else {
            theme.widgets.input_border
        };
        scene.push_quad(
            Quad::new(input_rect)
                .with_background(theme.widgets.input_bg)
                .with_border_edges(input_border_color, Edges::all(1.0))
                .with_corner_radius(3.0),
        );

        let inner_rect = Rect::from_xywh(
            input_rect.min_x() + 8.0,
            input_rect.min_y() + 4.0,
            (input_w - 16.0).max(0.0),
            (input_h - 8.0).max(0.0),
        );
        if inner_rect.is_finite_positive() {
            scene.push_clip(inner_rect);
            let text_size = font.font_size * 0.9;
            let line_h = (font.line_height * 0.95).max(16.0);
            let input_guard = self.input_state.read();
            let has_ime = input_guard
                .ime_composition
                .as_ref()
                .is_some_and(|c| !c.text.is_empty());

            if self.commit_message.is_empty() && !has_ime {
                let text_y = input_rect.min_y() + ((input_h - font.line_height) * 0.5).max(0.0);
                scene.push_text(
                    GlyphRun::new(
                        "Message (Ctrl+Enter to commit)".to_string(),
                        Point::new(inner_rect.min_x(), text_y),
                        inner_rect,
                        theme.chrome.placeholder_fg,
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
                if self.commit_input_focused && self.cursor_blink_visible {
                    scene.push_quad(
                        Quad::new(Rect::from_xywh(
                            inner_rect.min_x(),
                            input_rect.min_y() + 6.0,
                            1.5,
                            font.line_height.min(input_h - 10.0),
                        ))
                        .with_background(theme.editor_cursor),
                    );
                }
            } else {
                let scroll_x = input_guard.compute_scroll_x(
                    &self.commit_message,
                    font,
                    text_size,
                    inner_rect.width(),
                );
                let text_origin_x = inner_rect.min_x() - scroll_x;
                let cursor = input_guard.effective_cursor(&self.commit_message);
                let (cur_line, _, cur_col_bytes) =
                    CommitInputState::line_col_for_offset(&self.commit_message, cursor);
                let sel_range = if self.commit_input_focused {
                    input_guard.selection_range(&self.commit_message)
                } else {
                    None
                };

                let mut line_byte_start = 0usize;
                for (l_idx, line_str) in self.commit_message.split('\n').enumerate() {
                    let line_byte_end = line_byte_start + line_str.len();
                    let ly = inner_rect.min_y() + l_idx as f32 * line_h - input_guard.scroll_y;

                    if let Some((sel_s, sel_e)) = sel_range {
                        if sel_e > line_byte_start && sel_s < line_byte_end {
                            let ls = sel_s.saturating_sub(line_byte_start).min(line_str.len());
                            let le = sel_e.saturating_sub(line_byte_start).min(line_str.len());
                            let x0 = text_origin_x + font.text_width_sized(&line_str[..ls], text_size);
                            let x1 = text_origin_x + font.text_width_sized(&line_str[..le], text_size);
                            if x1 > x0 {
                                scene.push_quad(
                                    Quad::new(Rect::from_xywh(x0, ly, x1 - x0, line_h))
                                        .with_background(theme.editor_selection),
                                );
                            }
                        }
                    }

                    if l_idx == cur_line {
                        if let Some(comp) = input_guard
                            .ime_composition
                            .as_ref()
                            .filter(|c| !c.text.is_empty())
                        {
                            let split_at = cur_col_bytes.min(line_str.len());
                            let before = &line_str[..split_at];
                            let after = &line_str[split_at..];
                            let mut x = text_origin_x;
                            if !before.is_empty() {
                                let bw = font.text_width_sized(before, text_size);
                                scene.push_text(
                                    GlyphRun::new(
                                        before.to_string(),
                                        Point::new(x, ly),
                                        inner_rect,
                                        theme.widgets.input_fg,
                                        text_size,
                                    )
                                    .with_font_metrics(font),
                                );
                                x += bw;
                            }
                            let preedit_w = render_ime_preedit(
                                scene,
                                comp,
                                x,
                                ly,
                                inner_rect,
                                font,
                                theme.widgets.input_fg,
                                theme.focus_border,
                                theme.editor_cursor,
                            );
                            x += preedit_w;
                            if !after.is_empty() {
                                scene.push_text(
                                    GlyphRun::new(
                                        after.to_string(),
                                        Point::new(x, ly),
                                        inner_rect,
                                        theme.widgets.input_fg,
                                        text_size,
                                    )
                                    .with_font_metrics(font),
                                );
                            }
                        } else {
                            scene.push_text(
                                GlyphRun::new(
                                    line_str.to_string(),
                                    Point::new(text_origin_x, ly),
                                    inner_rect,
                                    theme.widgets.input_fg,
                                    text_size,
                                )
                                .with_font_metrics(font),
                            );
                            if self.commit_input_focused && self.cursor_blink_visible {
                                let split_at = cur_col_bytes.min(line_str.len());
                                let cursor_x = text_origin_x
                                    + font.text_width_sized(&line_str[..split_at], text_size);
                                scene.push_quad(
                                    Quad::new(Rect::from_xywh(
                                        cursor_x,
                                        ly + 1.0,
                                        1.5,
                                        (line_h - 2.0).max(10.0),
                                    ))
                                    .with_background(theme.editor_cursor),
                                );
                            }
                        }
                    } else {
                        scene.push_text(
                            GlyphRun::new(
                                line_str.to_string(),
                                Point::new(text_origin_x, ly),
                                inner_rect,
                                theme.widgets.input_fg,
                                text_size,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    line_byte_start = line_byte_end + 1;
                }
            }
            scene.pop_clip();
        }
        cur_y += input_h + 6.0;

        // The subject counter shows up only when the subject gets too long.
        let subject_is_long = {
            let input_guard = self.input_state.read();
            CommitInputState::subject_char_count(&self.commit_message)
                > input_guard.subject_warn_limit
        };
        if subject_is_long {
            let input_guard = self.input_state.read();
            let counter_str = input_guard.counter_label(&self.commit_message);
            let remaining = input_guard.subject_chars_remaining(&self.commit_message);
            let counter_color = if remaining < 0 {
                theme.editor_error_foreground
            } else if CommitInputState::subject_char_count(&self.commit_message)
                > input_guard.subject_warn_limit
            {
                theme.editor_warning_foreground
            } else {
                theme.chrome.description_fg
            };
            let csize = font.font_size * 0.72;
            let cw = font.text_width_sized(&counter_str, csize);
            scene.push_text(
                GlyphRun::new(
                    counter_str,
                    Point::new((bounds.max_x() - input_padding - cw).max(bounds.min_x() + 10.0), cur_y),
                    Rect::from_xywh(bounds.min_x() + input_padding, cur_y, input_w, 14.0),
                    counter_color,
                    csize,
                )
                .with_font_metrics(font),
            );
        }
        if subject_is_long {
            cur_y += 15.0;
        }

        // 4. Commit button, with an arrow for the other kinds of commit, as in VS Code.
        let commit_btn_h = 28.0;
        let arrow_w = 26.0_f32.min(input_w * 0.3);
        let commit_btn_rect = Rect::from_xywh(
            bounds.min_x() + input_padding,
            cur_y,
            (input_w - arrow_w - 1.0).max(0.0),
            commit_btn_h,
        );
        let arrow_rect = Rect::from_xywh(commit_btn_rect.max_x() + 1.0, cur_y, arrow_w, commit_btn_h);
        targets.push((commit_btn_rect, ScmClickTarget::CommitButton));
        targets.push((arrow_rect, ScmClickTarget::CommitMenuButton));
        let commit_label = if self.commit_options.amend {
            "$(check) Commit (Amend)"
        } else {
            "$(check) Commit"
        };
        push_action_button(
            scene,
            commit_btn_rect,
            commit_label,
            theme.widgets.button_bg,
            theme.chrome.button_border,
            theme.chrome.button_fg,
            font,
        );
        push_action_button(
            scene,
            arrow_rect,
            "$(chevron-down)",
            theme.widgets.button_bg,
            theme.chrome.button_border,
            theme.chrome.button_fg,
            font,
        );
        cur_y += commit_btn_h + 6.0;

        // 4c. Pending Discard Confirmation Banner (never silently discards!)
        if let Some(ref confirm) = self.pending_discard_confirm {
            let banner_h = 46.0;
            let banner_rect = Rect::from_xywh(bounds.min_x() + input_padding, cur_y, input_w, banner_h);
            scene.push_quad(
                Quad::new(banner_rect)
                    .with_background(Rgba::new(0.48, 0.16, 0.16, 0.35))
                    .with_border_edges(theme.editor_error_foreground, Edges::all(1.0))
                    .with_corner_radius(3.0),
            );
            let fname = confirm
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            let prompt = if confirm.is_untracked {
                format!("Delete untracked '{}'?", fname)
            } else {
                format!("Discard changes to '{}'?", fname)
            };
            scene.push_text(
                GlyphRun::new(
                    prompt,
                    Point::new(banner_rect.min_x() + 6.0, banner_rect.min_y() + 4.0),
                    banner_rect,
                    theme.editor_foreground,
                    font.font_size * 0.78,
                )
                .with_font_metrics(font),
            );
            let btn_w = ((input_w - 18.0) * 0.5).max(56.0);
            let confirm_r = Rect::from_xywh(
                banner_rect.min_x() + 6.0,
                banner_rect.min_y() + 22.0,
                btn_w,
                18.0,
            );
            let cancel_r = Rect::from_xywh(
                confirm_r.max_x() + 6.0,
                banner_rect.min_y() + 22.0,
                btn_w,
                18.0,
            );
            targets.push((confirm_r, ScmClickTarget::ConfirmDiscardButton));
            targets.push((cancel_r, ScmClickTarget::CancelDiscardButton));
            scene.push_quad(
                Quad::new(confirm_r)
                    .with_background(Rgba::new(0.75, 0.18, 0.18, 0.9))
                    .with_corner_radius(2.0),
            );
            scene.push_text(
                GlyphRun::new(
                    if confirm.is_untracked {
                        "Confirm Delete"
                    } else {
                        "Confirm Discard"
                    }
                    .to_string(),
                    Point::new(confirm_r.min_x() + 6.0, confirm_r.min_y() + 2.0),
                    confirm_r,
                    theme.editor_foreground,
                    font.font_size * 0.75,
                )
                .with_font_metrics(font),
            );
            scene.push_quad(
                Quad::new(cancel_r)
                    .with_background(theme.panel_bg)
                    .with_border_edges(theme.panel_border, Edges::all(1.0))
                    .with_corner_radius(2.0),
            );
            scene.push_text(
                GlyphRun::new(
                    "Cancel".to_string(),
                    Point::new(cancel_r.min_x() + 14.0, cancel_r.min_y() + 2.0),
                    cancel_r,
                    theme.editor_foreground,
                    font.font_size * 0.75,
                )
                .with_font_metrics(font),
            );
            cur_y += banner_h + 6.0;
        }

        // Status message (commit error or success hash)
        if let Some(status) = &self.status_message {
            let status_color = if status.starts_with("Committed:")
                || status.starts_with("Pushed")
                || status.starts_with("Pulled")
                || status.starts_with("Fetched")
                || status.starts_with("Synchronized")
                || status.starts_with("Published")
                || status.starts_with("Undid")
            {
                theme.editor_info_foreground
            } else {
                theme.editor_error_foreground
            };
            let status_size = font.font_size * 0.8;
            let status_line_h = (font.line_height * 0.9).max(14.0);
            let wrapped = wrap_text_lines(status, input_w.max(20.0), font, status_size);
            for line in wrapped.into_iter().take(4) {
                if cur_y + status_line_h > bounds.max_y() {
                    break;
                }
                scene.push_text(
                    GlyphRun::new(
                        line,
                        Point::new(bounds.min_x() + input_padding, cur_y),
                        Rect::from_xywh(
                            bounds.min_x() + input_padding,
                            cur_y,
                            input_w,
                            status_line_h,
                        ),
                        status_color,
                        status_size,
                    )
                    .with_font_metrics(font),
                );
                cur_y += status_line_h;
            }
            cur_y += 6.0;
        }

        cur_y += 2.0;

        // 5. Scrollable Changes, Multi-Repo, Graph, Submodules & Worktrees Tree Region
        let tree_top = cur_y;
        let tree_h = (bounds.max_y() - tree_top).max(0.0);
        let tree_rect = Rect::from_xywh(bounds.min_x(), tree_top, bounds.width(), tree_h);
        *self.last_tree_rect.write() = tree_rect;

        let merge_indices: Vec<usize> = self
            .repo
            .changes
            .iter()
            .enumerate()
            .filter(|(_, e)| e.status == GitStatusKind::Conflicted)
            .map(|(i, _)| i)
            .collect();
        let regular_indices: Vec<usize> = self
            .repo
            .changes
            .iter()
            .enumerate()
            .filter(|(_, e)| e.status != GitStatusKind::Conflicted)
            .map(|(i, _)| i)
            .collect();

        let section_h = 24.0;
        let row_h = 22.0;
        let total_content_h = self.compute_tree_content_height(
            merge_indices.len(),
            regular_indices.len(),
            section_h,
            row_h,
            font,
        );
        *self.last_tree_content_height.write() = total_content_h;

        let max_scroll = (total_content_h - tree_h).max(0.0);
        let effective_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll)
        } else {
            0.0
        };

        if tree_rect.is_finite_positive() {
            scene.push_clip(tree_rect);
            let mut y = tree_top - effective_scroll;

            let push_tree_target = |targets: &mut Vec<(Rect, ScmClickTarget)>,
                                    rect: Rect,
                                    kind: ScmClickTarget| {
                let clipped = rect.clamp_to_bounds(tree_rect);
                if clipped.is_finite_positive() {
                    targets.push((clipped, kind));
                }
            };

            // 5.0 REPOSITORIES (shown when multi-repo workspace has >1 repository)
            if self.multi_repo.repos.len() > 1 {
                let hdr = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
                push_tree_target(&mut targets, hdr, ScmClickTarget::ToggleReposSection);
                render_section_header(
                scene,
                hdr,
                self.multi_repo.collapsed,
                "Repositories",
                Some(self.multi_repo.repos.len()),
                theme,
                font,
            );
                y += section_h;
                if !self.multi_repo.collapsed {
                    for (idx, rentry) in self.multi_repo.repos.iter().enumerate() {
                        let rrect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                        if rrect.max_y() >= tree_rect.min_y() && rrect.min_y() <= tree_rect.max_y() {
                            if idx == self.multi_repo.active_index {
                                scene.push_quad(
                                    Quad::new(rrect).with_background(theme.editor_selection),
                                );
                            }
                            push_tree_target(&mut targets, rrect, ScmClickTarget::SelectRepo(idx));
                            let label = format!(
                                "{} [{}] ({})",
                                rentry.name,
                                rentry.repo.current_branch.name,
                                rentry.change_count()
                            );
                            scene.push_text(
                                GlyphRun::new(
                                    label,
                                    Point::new(bounds.min_x() + 14.0, y + 3.0),
                                    rrect,
                                    theme.editor_foreground,
                                    font.font_size * 0.82,
                                )
                                .with_font_metrics(font),
                            );
                        }
                        y += row_h;
                    }
                }
                y += 6.0;
            }

            // 5a. MERGE CHANGES
            if !merge_indices.is_empty() {
                let hdr_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
                push_tree_target(&mut targets, hdr_rect, ScmClickTarget::ToggleMergeChanges);
                render_group_row(
                scene,
                hdr_rect,
                self.merge_collapsed,
                "Merge Changes",
                merge_indices.len(),
                theme,
                font,
            );
                y += section_h;

                if !self.merge_collapsed {
                    for &idx in &merge_indices {
                        let entry = &self.repo.changes[idx];
                        let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                        if row_rect.max_y() >= tree_rect.min_y()
                            && row_rect.min_y() <= tree_rect.max_y()
                        {
                            push_tree_target(&mut targets, row_rect, ScmClickTarget::RowMerge(idx));
                            self.push_row_hover(scene, row_rect, &ScmClickTarget::RowMerge(idx), theme);
                            let btn_stage =
                                Rect::from_xywh(bounds.max_x() - 24.0, y + 2.0, 18.0, 18.0);
                            push_tree_target(&mut targets, btn_stage, ScmClickTarget::StageItem(idx));
                            self.push_row_action(scene, "$(add)", btn_stage, row_rect, theme, font);
                            self.render_file_row(row_rect, entry, 1, 0, theme, font, scene);
                        }
                        y += row_h;
                    }
                }
                y += 6.0;
            }

            // 5b. STAGED CHANGES
            // VS Code leaves the group out while nothing is staged.
            let show_staged = !self.repo.staged.is_empty();
            if show_staged {
            let staged_hdr_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
            push_tree_target(&mut targets, staged_hdr_rect, ScmClickTarget::ToggleStaged);
            render_group_row(
                scene,
                staged_hdr_rect,
                self.staged_collapsed,
                "Staged Changes",
                self.repo.staged.len(),
                theme,
                font,
            );
            y += section_h;
            }

            if show_staged && !self.staged_collapsed {
                match self.view_mode {
                    ScmViewMode::List => {
                        for (idx, entry) in self.repo.staged.iter().enumerate() {
                            let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                            if row_rect.max_y() >= tree_rect.min_y()
                                && row_rect.min_y() <= tree_rect.max_y()
                            {
                                push_tree_target(&mut targets, row_rect, ScmClickTarget::RowStaged(idx));
                                self.push_row_hover(scene, row_rect, &ScmClickTarget::RowStaged(idx), theme);
                                let btn_unstage =
                                    Rect::from_xywh(bounds.max_x() - 24.0, y + 2.0, 18.0, 18.0);
                                push_tree_target(
                                    &mut targets,
                                    btn_unstage,
                                    ScmClickTarget::UnstageItem(idx),
                                );
                                self.push_row_action(
                                    scene,
                                    "$(remove)",
                                    btn_unstage,
                                    row_rect,
                                    theme,
                                    font,
                                );
                                self.render_file_row(row_rect, entry, 1, 0, theme, font, scene);
                            }
                            y += row_h;
                        }
                    }
                    ScmViewMode::Tree => {
                        let pairs: Vec<(usize, &GitStatusEntry)> =
                            self.repo.staged.iter().enumerate().collect();
                        for trow in self.build_tree_rows("staged", &pairs) {
                            let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                            if row_rect.max_y() >= tree_rect.min_y()
                                && row_rect.min_y() <= tree_rect.max_y()
                            {
                                match trow {
                                    ScmTreeRow::Directory {
                                        key,
                                        name,
                                        collapsed,
                                        file_count,
                                        ..
                                    } => {
                                        push_tree_target(
                                            &mut targets,
                                            row_rect,
                                            ScmClickTarget::ToggleTreeDir(key),
                                        );
                                        render_tree_dir_row(
                                            row_rect, &name, collapsed, file_count, theme, font,
                                            scene,
                                        );
                                    }
                                    ScmTreeRow::File { entry_index, depth } => {
                                        let entry = &self.repo.staged[entry_index];
                                        push_tree_target(
                                            &mut targets,
                                            row_rect,
                                            ScmClickTarget::RowStaged(entry_index),
                                        );
                                        self.push_row_hover(scene, row_rect, &ScmClickTarget::RowStaged(entry_index), theme);
                                        let btn_unstage = Rect::from_xywh(
                                            bounds.max_x() - 24.0,
                                            y + 2.0,
                                            18.0,
                                            18.0,
                                        );
                                        push_tree_target(
                                            &mut targets,
                                            btn_unstage,
                                            ScmClickTarget::UnstageItem(entry_index),
                                        );
                                        self.push_row_action(
                                            scene,
                                            "$(remove)",
                                            btn_unstage,
                                            row_rect,
                                            theme,
                                            font,
                                        );
                                        self.render_file_row(
                                            row_rect, entry, 1, depth, theme, font, scene,
                                        );
                                    }
                                }
                            }
                            y += row_h;
                        }
                    }
                }
            }
            if show_staged {
                y += 6.0;
            }

            // 6. CHANGES
            let changes_hdr_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
            push_tree_target(&mut targets, changes_hdr_rect, ScmClickTarget::ToggleChanges);
            render_group_row(
                scene,
                changes_hdr_rect,
                self.changes_collapsed,
                "Changes",
                regular_indices.len(),
                theme,
                font,
            );
            y += section_h;

            if !self.changes_collapsed {
                match self.view_mode {
                    ScmViewMode::List => {
                        for &idx in &regular_indices {
                            let entry = &self.repo.changes[idx];
                            let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                            if row_rect.max_y() >= tree_rect.min_y()
                                && row_rect.min_y() <= tree_rect.max_y()
                            {
                                push_tree_target(
                                    &mut targets,
                                    row_rect,
                                    ScmClickTarget::RowChanges(idx),
                                );
                                self.push_row_hover(scene, row_rect, &ScmClickTarget::RowChanges(idx), theme);
                                let btn_stage =
                                    Rect::from_xywh(bounds.max_x() - 44.0, y + 2.0, 18.0, 18.0);
                                push_tree_target(
                                    &mut targets,
                                    btn_stage,
                                    ScmClickTarget::StageItem(idx),
                                );
                                self.push_row_action(
                                    scene,
                                    "$(add)",
                                    btn_stage,
                                    row_rect,
                                    theme,
                                    font,
                                );

                                let btn_discard =
                                    Rect::from_xywh(bounds.max_x() - 24.0, y + 2.0, 18.0, 18.0);
                                push_tree_target(
                                    &mut targets,
                                    btn_discard,
                                    ScmClickTarget::DiscardItem(idx),
                                );
                                self.push_row_action(
                                    scene,
                                    "$(discard)",
                                    btn_discard,
                                    row_rect,
                                    theme,
                                    font,
                                );
                                self.render_file_row(row_rect, entry, 2, 0, theme, font, scene);
                            }
                            y += row_h;
                        }
                    }
                    ScmViewMode::Tree => {
                        let pairs: Vec<(usize, &GitStatusEntry)> = regular_indices
                            .iter()
                            .map(|&idx| (idx, &self.repo.changes[idx]))
                            .collect();
                        for trow in self.build_tree_rows("changes", &pairs) {
                            let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                            if row_rect.max_y() >= tree_rect.min_y()
                                && row_rect.min_y() <= tree_rect.max_y()
                            {
                                match trow {
                                    ScmTreeRow::Directory {
                                        key,
                                        name,
                                        collapsed,
                                        file_count,
                                        ..
                                    } => {
                                        push_tree_target(
                                            &mut targets,
                                            row_rect,
                                            ScmClickTarget::ToggleTreeDir(key),
                                        );
                                        render_tree_dir_row(
                                            row_rect, &name, collapsed, file_count, theme, font,
                                            scene,
                                        );
                                    }
                                    ScmTreeRow::File { entry_index, depth } => {
                                        let entry = &self.repo.changes[entry_index];
                                        push_tree_target(
                                            &mut targets,
                                            row_rect,
                                            ScmClickTarget::RowChanges(entry_index),
                                        );
                                        self.push_row_hover(scene, row_rect, &ScmClickTarget::RowChanges(entry_index), theme);
                                        let btn_stage = Rect::from_xywh(
                                            bounds.max_x() - 44.0,
                                            y + 2.0,
                                            18.0,
                                            18.0,
                                        );
                                        push_tree_target(
                                            &mut targets,
                                            btn_stage,
                                            ScmClickTarget::StageItem(entry_index),
                                        );
                                        self.push_row_action(
                                            scene,
                                            "$(add)",
                                            btn_stage,
                                            row_rect,
                                            theme,
                                            font,
                                        );
                                        let btn_discard = Rect::from_xywh(
                                            bounds.max_x() - 24.0,
                                            y + 2.0,
                                            18.0,
                                            18.0,
                                        );
                                        push_tree_target(
                                            &mut targets,
                                            btn_discard,
                                            ScmClickTarget::DiscardItem(entry_index),
                                        );
                                        self.push_row_action(
                                            scene,
                                            "$(discard)",
                                            btn_discard,
                                            row_rect,
                                            theme,
                                            font,
                                        );
                                        self.render_file_row(
                                            row_rect, entry, 2, depth, theme, font, scene,
                                        );
                                    }
                                }
                            }
                            y += row_h;
                        }
                    }
                }
            }
            y += 6.0;

            // 7. UNTRACKED (only when `git.untrackedChanges` is "separate")
            if self.untracked_mode == UntrackedChangesMode::Separate {
                let untracked_hdr_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
                push_tree_target(&mut targets, untracked_hdr_rect, ScmClickTarget::ToggleUntracked);
                render_group_row(
                scene,
                untracked_hdr_rect,
                self.untracked_collapsed,
                "Untracked Changes",
                self.repo.untracked.len(),
                theme,
                font,
            );
                y += section_h;

                if !self.untracked_collapsed {
                    for (idx, entry) in self.repo.untracked.iter().enumerate() {
                        let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                        if row_rect.max_y() >= tree_rect.min_y() && row_rect.min_y() <= tree_rect.max_y()
                        {
                            push_tree_target(&mut targets, row_rect, ScmClickTarget::RowUntracked(idx));
                            self.push_row_hover(scene, row_rect, &ScmClickTarget::RowUntracked(idx), theme);
                            let btn_stage = Rect::from_xywh(bounds.max_x() - 44.0, y + 2.0, 18.0, 18.0);
                            push_tree_target(
                                &mut targets,
                                btn_stage,
                                ScmClickTarget::StageUntrackedItem(idx),
                            );
                            self.push_row_action(scene, "$(add)", btn_stage, row_rect, theme, font);
                            let btn_del = Rect::from_xywh(bounds.max_x() - 24.0, y + 2.0, 18.0, 18.0);
                            push_tree_target(
                                &mut targets,
                                btn_del,
                                ScmClickTarget::DiscardUntrackedItem(idx),
                            );
                            self.push_row_action(
                                scene,
                                "$(discard)",
                                btn_del,
                                row_rect,
                                theme,
                                font,
                            );
                            self.render_file_row(row_rect, entry, 2, 0, theme, font, scene);
                        }
                        y += row_h;
                    }
                }
            }

            // 8. INCOMING / OUTGOING & COMMIT GRAPH
            if !self.graph_rows.is_empty()
                || self.ahead_behind.ahead > 0
                || self.ahead_behind.behind > 0
            {
                y += 6.0;
                let graph_hdr = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
                push_tree_target(&mut targets, graph_hdr, ScmClickTarget::ToggleGraphSection);
                let (ahead, behind) = (self.ahead_behind.ahead, self.ahead_behind.behind);
                let title = if ahead + behind > 0 {
                    format!("Graph  ↓{behind} ↑{ahead}")
                } else {
                    "Graph".to_string()
                };
                render_section_header(
                    scene,
                    graph_hdr,
                    self.graph_collapsed,
                    &title,
                    None,
                    theme,
                    font,
                );
                y += section_h;

                if !self.graph_collapsed {
                    for (idx, grow) in self.graph_rows.iter().take(25).enumerate() {
                        let rrect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                        if rrect.max_y() >= tree_rect.min_y() && rrect.min_y() <= tree_rect.max_y() {
                            if self.selected_commit_hash.as_deref() == Some(grow.commit.hash.as_str())
                            {
                                scene.push_quad(
                                    Quad::new(theme.modern.row_rect(rrect))
                                        .with_background(theme.interactive.list_inactive_selection_bg)
                                        .with_corner_radius(theme.modern.item_radius()),
                                );
                            }
                            push_tree_target(&mut targets, rrect, ScmClickTarget::GraphCommitRow(idx));

                            // Colored graph rails + commit node dot
                            let rail_base_x = bounds.min_x() + 12.0;
                            let lane_w = 10.0;
                            for &(lane, cidx) in &grow.active_lanes {
                                let lx = rail_base_x + lane as f32 * lane_w;
                                scene.push_quad(
                                    Quad::new(Rect::from_xywh(lx, y, 2.0, row_h))
                                        .with_background(graph_rail_color(cidx)),
                                );
                            }
                            let dot_x = rail_base_x + grow.lane as f32 * lane_w - 2.5;
                            scene.push_quad(
                                Quad::new(Rect::from_xywh(dot_x, y + 7.5, 7.0, 7.0))
                                    .with_background(graph_rail_color(grow.color_index))
                                    .with_corner_radius(3.5),
                            );
                            if grow.badges.iter().any(|b| b.kind == GraphRefKind::Head) {
                                // HEAD is a ring.
                                scene.push_quad(
                                    Quad::new(Rect::from_xywh(dot_x + 1.5, y + 9.0, 4.0, 4.0))
                                        .with_background(theme.sidebar_bg)
                                        .with_corner_radius(2.0),
                                );
                            }

                            let max_lanes = grow
                                .active_lanes
                                .iter()
                                .map(|(l, _)| *l + 1)
                                .max()
                                .unwrap_or(1)
                                .min(5);
                            let text_x = rail_base_x + max_lanes as f32 * lane_w + 6.0;

                            // Ref pills (branches, tags) at the right edge, as in VS Code.
                            let mut right = bounds.max_x() - 8.0;
                            for badge in grow.badges.iter().take(2) {
                                let name = badge
                                    .label
                                    .strip_prefix("HEAD → ")
                                    .unwrap_or(&badge.label);
                                let icon = match badge.kind {
                                    GraphRefKind::Head => "$(target)",
                                    GraphRefKind::LocalBranch => "$(git-branch)",
                                    GraphRefKind::RemoteBranch => "$(cloud)",
                                    GraphRefKind::Tag => "$(tag)",
                                };
                                let label = format!("{icon} {}", name.trim_start_matches("🏷 "));
                                let size = font.font_size * 0.85;
                                let pill_w = measure_label_width(&label, font, size) + 12.0;
                                if right - pill_w < text_x + 48.0 {
                                    break;
                                }
                                let pill = Rect::from_xywh(right - pill_w, y + 2.0, pill_w, 18.0);
                                let bg = graph_rail_color(grow.color_index);
                                let luma = 0.299 * bg.r + 0.587 * bg.g + 0.114 * bg.b;
                                let fg = if luma > 0.5 { Rgba::black() } else { Rgba::white() };
                                scene.push_finite_quad(
                                    Quad::new(pill).with_background(bg).with_corner_radius(9.0),
                                );
                                let pill_font = font.clone().with_line_height(18.0);
                                let _ = push_label_glyph_runs(
                                    scene,
                                    &label,
                                    Point::new(pill.min_x() + 6.0, pill.min_y()),
                                    pill,
                                    &pill_font,
                                    size,
                                    fg,
                                    false,
                                    false,
                                    false,
                                );
                                right -= pill_w + 4.0;
                            }

                            // Subject, then the author in the description colour.
                            let ty = y + ((row_h - font.line_height) * 0.5).max(0.0);
                            let subject = truncate_plain_text_to_width(
                                &grow.commit.subject,
                                (right - text_x - 6.0).max(0.0),
                                font,
                                font.font_size,
                            );
                            let subject_w = font.text_width_sized(&subject, font.font_size);
                            // The current commit stands out, as its hollow dot does.
                            let is_head = grow.badges.iter().any(|b| b.kind == GraphRefKind::Head);
                            scene.push_finite_text(
                                GlyphRun::new(
                                    subject,
                                    Point::new(text_x, ty),
                                    Rect::from_xywh(text_x, ty, subject_w, font.line_height),
                                    theme.sidebar_fg,
                                    font.font_size,
                                )
                                .with_font_metrics(font)
                                .with_style(is_head, false, false),
                            );
                            let author_x = text_x + subject_w + 8.0;
                            let author_size = font.font_size * 0.9;
                            let author = truncate_plain_text_to_width(
                                &grow.commit.author,
                                (right - author_x - 6.0).max(0.0),
                                font,
                                author_size,
                            );
                            if !author.is_empty() {
                                let w = font.text_width_sized(&author, author_size);
                                scene.push_finite_text(
                                    GlyphRun::new(
                                        author,
                                        Point::new(author_x, ty),
                                        Rect::from_xywh(author_x, ty, w, font.line_height),
                                        theme.chrome.description_fg,
                                        author_size,
                                    )
                                    .with_font_metrics(font),
                                );
                            }
                        }
                        y += row_h;
                    }
                }
            }

            // 9. SUBMODULES
            if !self.submodules.is_empty() {
                y += 6.0;
                let sub_hdr = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
                push_tree_target(&mut targets, sub_hdr, ScmClickTarget::ToggleSubmodulesSection);
                render_section_header(
                scene,
                sub_hdr,
                self.submodules_collapsed,
                "Submodules",
                Some(self.submodules.len()),
                theme,
                font,
            );
                y += section_h;
                if !self.submodules_collapsed {
                    for sm in &self.submodules {
                        let status_tag = match sm.status {
                            GitSubmoduleStatus::Clean => "clean",
                            GitSubmoduleStatus::Uninitialized => "uninit",
                            GitSubmoduleStatus::Modified => "modified",
                            GitSubmoduleStatus::MergeConflict => "conflict",
                        };
                        let label = format!("{} [{}]", sm.path.display(), status_tag);
                        scene.push_text(
                            GlyphRun::new(
                                label,
                                Point::new(bounds.min_x() + 16.0, y + 3.0),
                                Rect::from_xywh(bounds.min_x() + 16.0, y, bounds.width() - 24.0, row_h),
                                theme.editor_foreground,
                                font.font_size * 0.8,
                            )
                            .with_font_metrics(font),
                        );
                        y += row_h;
                    }
                }
            }

            // 10. WORKTREES
            if self.worktrees.len() > 1 {
                y += 6.0;
                let wt_hdr = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
                push_tree_target(&mut targets, wt_hdr, ScmClickTarget::ToggleWorktreesSection);
                render_section_header(
                scene,
                wt_hdr,
                self.worktrees_collapsed,
                "Worktrees",
                Some(self.worktrees.len()),
                theme,
                font,
            );
                y += section_h;
                if !self.worktrees_collapsed {
                    for wt in &self.worktrees {
                        let br = wt.branch.as_deref().unwrap_or("detached");
                        let label = format!("{} [{}]", wt.path.display(), br);
                        scene.push_text(
                            GlyphRun::new(
                                label,
                                Point::new(bounds.min_x() + 16.0, y + 3.0),
                                Rect::from_xywh(bounds.min_x() + 16.0, y, bounds.width() - 24.0, row_h),
                                theme.editor_foreground,
                                font.font_size * 0.8,
                            )
                            .with_font_metrics(font),
                        );
                        y += row_h;
                    }
                }
            }

            if self.repo.staged.is_empty()
                && self.repo.changes.is_empty()
                && self.repo.untracked.is_empty()
                && self.ext_providers.is_empty()
            {
                y += 10.0;
                scene.push_text(
                    GlyphRun::new(
                        "There are no changes to commit.".to_string(),
                        Point::new(bounds.min_x() + 12.0, y),
                        Rect::from_xywh(
                            bounds.min_x() + 12.0,
                            y,
                            (bounds.width() - 24.0).max(0.0),
                            font.line_height,
                        ),
                        theme.chrome.description_fg,
                        font.font_size * 0.82,
                    )
                    .with_font_metrics(font),
                );
            }
            if !self.ext_providers.is_empty() {
                y += 8.0;
                let _ = self.render_ext_providers(tree_rect, y, theme, font, scene, &mut targets);
            }

            if max_scroll > 0.0 && tree_h > 20.0 {
                // Shared overlay slider: shown on hover or scroll, faded out after.
                theme.push_scrollbar(
                    scene,
                    tree_rect,
                    total_content_h,
                    effective_scroll,
                );
            }

            scene.pop_clip();
        }

        *self.click_targets.write() = targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.is_finite_positive() || !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                if mouse.button != MouseButton::Left {
                    return EventResult::Ignored;
                }

                let targets = self.click_targets.read().clone();
                for (rect, target) in targets.into_iter().rev() {
                    if rect.contains(mouse.position) {
                        match target {
                            ScmClickTarget::InitializeRepositoryButton => {
                                let _ = self.initialize_repository();
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::PublishToGitHubButton => {
                                self.last_action = Some(ScmAction::PublishToGitHub);
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::OpenFolderButton => {
                                self.last_action = Some(ScmAction::OpenFolder);
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ReadDocsLink => {
                                self.last_action =
                                    Some(ScmAction::OpenDocs(SCM_GIT_DOCS_URL.to_string()));
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::RefreshButton => {
                                if let Err(err) = self.refresh_from_git() {
                                    self.record_op_error(&err);
                                } else {
                                    self.status_message = None;
                                    self.last_action = Some(ScmAction::Refresh);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::SyncButton => {
                                let _ = self.sync(false, None);
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleViewModeButton => {
                                self.toggle_view_mode();
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::CommitInput => {
                                self.commit_input_focused = true;
                                self.input_state.write().handle_mouse_down(
                                    &self.commit_message,
                                    mouse.position,
                                    rect,
                                    mouse.click_count,
                                    mouse.modifiers.shift,
                                );
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::CommitButton => {
                                let _ = self.execute_commit();
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::CommitMenuButton => {
                                self.commit_menu_request =
                                    Some(Point::new(rect.min_x(), rect.max_y()));
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ConfirmDiscardButton => {
                                if let Err(err) = self.confirm_pending_discard() {
                                    self.record_op_error(&err);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::CancelDiscardButton => {
                                self.cancel_pending_discard();
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::StageAllButton => {
                                if let Err(err) = self.stage_all() {
                                    self.record_op_error(&err);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::UnstageAllButton => {
                                if let Err(err) = self.unstage_all() {
                                    self.record_op_error(&err);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleReposSection => {
                                self.multi_repo.collapsed = !self.multi_repo.collapsed;
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::SelectRepo(idx) => {
                                self.select_repository(idx);
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleStaged => {
                                self.staged_collapsed = !self.staged_collapsed;
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleMergeChanges => {
                                self.merge_collapsed = !self.merge_collapsed;
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleChanges => {
                                self.changes_collapsed = !self.changes_collapsed;
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleUntracked => {
                                self.untracked_collapsed = !self.untracked_collapsed;
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleGraphSection => {
                                self.graph_collapsed = !self.graph_collapsed;
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleSubmodulesSection => {
                                self.submodules_collapsed = !self.submodules_collapsed;
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleWorktreesSection => {
                                self.worktrees_collapsed = !self.worktrees_collapsed;
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ToggleTreeDir(key) => {
                                if !self.collapsed_tree_dirs.remove(&key) {
                                    self.collapsed_tree_dirs.insert(key);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::StageItem(idx) => {
                                if let Some(entry) = self.repo.changes.get(idx).cloned() {
                                    if let Err(err) = self.stage_file(&entry.path) {
                                        self.record_op_error(&err);
                                    }
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::UnstageItem(idx) => {
                                if let Some(entry) = self.repo.staged.get(idx).cloned() {
                                    if let Err(err) = self.unstage_file(&entry.path) {
                                        self.record_op_error(&err);
                                    }
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::StageUntrackedItem(idx) => {
                                if let Some(entry) = self.repo.untracked.get(idx).cloned() {
                                    if let Err(err) = self.stage_file(&entry.path) {
                                        self.record_op_error(&err);
                                    }
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::DiscardItem(idx) => {
                                // NEVER silently discard: require explicit confirmation state!
                                if let Some(entry) = self.repo.changes.get(idx).cloned() {
                                    self.request_discard(entry.path, false);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::DiscardUntrackedItem(idx) => {
                                // NEVER silently delete untracked files: require explicit confirmation!
                                if let Some(entry) = self.repo.untracked.get(idx).cloned() {
                                    self.request_discard(entry.path, true);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::RowMerge(idx) => {
                                self.commit_input_focused = false;
                                if let Some(entry) = self.repo.changes.get(idx).cloned() {
                                    self.selected_row =
                                        Some((ScmRowSection::Merge, entry.path.clone()));
                                    self.last_action =
                                        Some(ScmAction::OpenMergeEditor(entry.path));
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::RowStaged(idx) => {
                                self.commit_input_focused = false;
                                if let Some(entry) = self.repo.staged.get(idx).cloned() {
                                    self.selected_row =
                                        Some((ScmRowSection::Staged, entry.path.clone()));
                                    self.open_diff_for_entry(&entry);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::RowChanges(idx) => {
                                self.commit_input_focused = false;
                                if let Some(entry) = self.repo.changes.get(idx).cloned() {
                                    self.selected_row =
                                        Some((ScmRowSection::Changes, entry.path.clone()));
                                    self.open_diff_for_entry(&entry);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::RowUntracked(idx) => {
                                self.commit_input_focused = false;
                                if let Some(entry) = self.repo.untracked.get(idx).cloned() {
                                    self.selected_row =
                                        Some((ScmRowSection::Untracked, entry.path.clone()));
                                    self.open_diff_for_entry(&entry);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::GraphCommitRow(idx) => {
                                self.commit_input_focused = false;
                                if let Some(hash) =
                                    self.graph_rows.get(idx).map(|r| r.commit.hash.clone())
                                {
                                    self.inspect_commit(&hash);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ExtActionButton(sc_id) => {
                                self.commit_input_focused = false;
                                if let Some(btn) = self
                                    .ext_providers
                                    .iter()
                                    .find(|p| p.id == sc_id)
                                    .and_then(|p| p.action_button.as_ref())
                                {
                                    let cmd_obj = btn.get("command").unwrap_or(btn);
                                    if let Some(cmd) = cmd_obj
                                        .get("command")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        let arguments = cmd_obj
                                            .get("arguments")
                                            .and_then(|v| v.as_array())
                                            .cloned()
                                            .unwrap_or_default();
                                        self.last_action = Some(ScmAction::ExecuteExtCommand {
                                            command: cmd.to_string(),
                                            arguments,
                                        });
                                    }
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::ExtResource(sc_id, g_idx, r_idx) => {
                                self.commit_input_focused = false;
                                if let Some(cmd_val) = self
                                    .ext_providers
                                    .iter()
                                    .find(|p| p.id == sc_id)
                                    .and_then(|p| p.groups.get(g_idx))
                                    .and_then(|g| g.resource_states.get(r_idx))
                                    .and_then(|r| r.command.as_ref())
                                {
                                    if let Some(cmd) = cmd_val
                                        .get("command")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        let arguments = cmd_val
                                            .get("arguments")
                                            .and_then(|v| v.as_array())
                                            .cloned()
                                            .unwrap_or_default();
                                        self.last_action = Some(ScmAction::ExecuteExtCommand {
                                            command: cmd.to_string(),
                                            arguments,
                                        });
                                    }
                                }
                                return EventResult::Consumed;
                            }
                        }
                    }
                }

                self.commit_input_focused = false;
                self.input_state.write().dragging = false;
                EventResult::Consumed
            }
            InputEvent::MouseMove(mouse) => {
                if self
                    .input_state
                    .write()
                    .handle_mouse_move(&self.commit_message, mouse.position)
                {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::MouseUp(_) => {
                if self.input_state.write().handle_mouse_up() {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ScrollWheel(scroll) => {
                if !self.is_repo_active()
                    || !bounds.is_finite_positive()
                    || !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let tree_h = self.last_tree_rect.read().height();
                let content_h = *self.last_tree_content_height.read();
                let max_scroll = if tree_h > 0.0 {
                    (content_h - tree_h).max(0.0)
                } else {
                    0.0
                };
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top.clamp(0.0, max_scroll)
                } else {
                    0.0
                };
                if !scroll.delta_y.is_finite() {
                    self.scroll_top = safe_scroll;
                    return EventResult::Ignored;
                }
                let next = safe_scroll - scroll.delta_y;
                self.scroll_top = if next.is_finite() {
                    next.clamp(0.0, max_scroll)
                } else {
                    0.0
                };
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                if !self.is_repo_active() || !self.commit_input_focused {
                    return EventResult::Ignored;
                }

                let outcome = self
                    .input_state
                    .write()
                    .handle_key_down(&mut self.commit_message, key);
                match outcome {
                    CommitInputKeyOutcome::SubmitCommit => {
                        let _ = self.execute_commit();
                        EventResult::Consumed
                    }
                    CommitInputKeyOutcome::Blur => {
                        self.commit_input_focused = false;
                        EventResult::Consumed
                    }
                    CommitInputKeyOutcome::Consumed => EventResult::Consumed,
                    CommitInputKeyOutcome::Ignored => EventResult::Ignored,
                }
            }
            InputEvent::ImePreedit { text, cursor } => {
                if !self.is_repo_active() || !self.commit_input_focused {
                    return EventResult::Ignored;
                }
                self.input_state
                    .write()
                    .handle_ime_preedit(&self.commit_message, text.clone(), *cursor);
                EventResult::Consumed
            }
            InputEvent::ImeCommit(text) => {
                if !self.is_repo_active() || !self.commit_input_focused {
                    return EventResult::Ignored;
                }
                self.input_state
                    .write()
                    .handle_ime_commit(&mut self.commit_message, text);
                EventResult::Consumed
            }
            InputEvent::ImeDisabled => {
                if self.commit_input_focused {
                    self.input_state.write().ime_composition = None;
                }
                EventResult::Ignored
            }
            _ => EventResult::Ignored,
        }
    }
}

impl ScmView {
    fn render_empty_state(
        &self,
        bounds: Rect,
        header_h: f32,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
        targets: &mut Vec<(Rect, ScmClickTarget)>,
    ) {
        let pad_x = 16.0;
        let content_w = (bounds.width() - pad_x * 2.0).max(0.0);
        if content_w <= 8.0 {
            return;
        }
        let body_size = (font.font_size * 0.9).max(11.0);
        let line_h = (font.line_height * 1.05).max(16.0);
        let btn_h = 30.0;
        let mut cur_y = bounds.min_y() + header_h + 14.0;

        let push_wrapped_paragraph = |scene: &mut Scene,
                                      text: &str,
                                      color: Rgba,
                                      cur_y: &mut f32| {
            for line in wrap_text_lines(text, content_w, font, body_size) {
                if *cur_y + line_h > bounds.max_y() {
                    break;
                }
                scene.push_text(
                    GlyphRun::new(
                        line,
                        Point::new(bounds.min_x() + pad_x, *cur_y),
                        Rect::from_xywh(bounds.min_x() + pad_x, *cur_y, content_w, line_h),
                        color,
                        body_size,
                    )
                    .with_font_metrics(font),
                );
                *cur_y += line_h;
            }
        };

        let push_docs_paragraph = |scene: &mut Scene,
                                   targets: &mut Vec<(Rect, ScmClickTarget)>,
                                   prefix: &str,
                                   link_text: &str,
                                   cur_y: &mut f32| {
            let lines = wrap_text_lines(prefix, content_w, font, body_size);
            for (i, line) in lines.iter().enumerate() {
                if *cur_y + line_h > bounds.max_y() {
                    break;
                }
                let is_last = i + 1 == lines.len();
                scene.push_text(
                    GlyphRun::new(
                        line.clone(),
                        Point::new(bounds.min_x() + pad_x, *cur_y),
                        Rect::from_xywh(bounds.min_x() + pad_x, *cur_y, content_w, line_h),
                        theme.sidebar_fg,
                        body_size,
                    )
                    .with_font_metrics(font),
                );
                if is_last {
                    let line_w = font.text_width_sized(line, body_size);
                    let space_w = font.text_width_sized(" ", body_size);
                    let link_w = font.text_width_sized(link_text, body_size);
                    let (link_x, link_y) = if line_w + space_w + link_w <= content_w {
                        (bounds.min_x() + pad_x + line_w + space_w, *cur_y)
                    } else {
                        *cur_y += line_h;
                        (bounds.min_x() + pad_x, *cur_y)
                    };
                    if link_y + line_h <= bounds.max_y() {
                        let link_rect = Rect::from_xywh(
                            link_x,
                            link_y,
                            link_w.min(content_w),
                            line_h,
                        );
                        targets.push((link_rect, ScmClickTarget::ReadDocsLink));
                        let _ = push_label_glyph_runs(
                            scene,
                            link_text,
                            Point::new(link_x, link_y),
                            link_rect,
                            font,
                            body_size,
                            theme.chrome.link_fg,
                            false,
                            false,
                            true,
                        );
                    }
                }
                *cur_y += line_h;
            }
        };

        match &self.repo_state {
            ScmRepoState::NotAGitRepository(_) => {
                push_wrapped_paragraph(
                    scene,
                    "The folder currently open doesn't have a Git repository. You can initialize a repository which will enable source control features powered by Git.",
                    theme.sidebar_fg,
                    &mut cur_y,
                );
                cur_y += 12.0;

                if cur_y + btn_h <= bounds.max_y() {
                    let init_btn = Rect::from_xywh(bounds.min_x() + pad_x, cur_y, content_w, btn_h);
                    targets.push((init_btn, ScmClickTarget::InitializeRepositoryButton));
                    push_action_button(
                        scene,
                        init_btn,
                        "Initialize Repository",
                        theme.widgets.button_bg,
                        theme.chrome.button_border,
                        theme.chrome.button_fg,
                        font,
                    );
                    cur_y += btn_h + 12.0;
                }

                if let Some(status) = &self.status_message {
                    let err_size = (font.font_size * 0.82).max(10.0);
                    let err_line_h = (font.line_height * 0.95).max(14.0);
                    for line in wrap_text_lines(status, content_w, font, err_size)
                        .into_iter()
                        .take(4)
                    {
                        if cur_y + err_line_h > bounds.max_y() {
                            break;
                        }
                        scene.push_text(
                            GlyphRun::new(
                                line,
                                Point::new(bounds.min_x() + pad_x, cur_y),
                                Rect::from_xywh(
                                    bounds.min_x() + pad_x,
                                    cur_y,
                                    content_w,
                                    err_line_h,
                                ),
                                theme.editor_error_foreground,
                                err_size,
                            )
                            .with_font_metrics(font),
                        );
                        cur_y += err_line_h;
                    }
                    cur_y += 10.0;
                }

                push_docs_paragraph(
                    scene,
                    targets,
                    "To learn more about how to use Git and source control in RustCode",
                    "read our docs.",
                    &mut cur_y,
                );
                cur_y += 12.0;

                push_wrapped_paragraph(
                    scene,
                    "You can directly publish this folder to a GitHub repository. Once published, you'll have access to source control features powered by Git and GitHub.",
                    theme.sidebar_fg,
                    &mut cur_y,
                );
                cur_y += 12.0;

                if cur_y + btn_h <= bounds.max_y() {
                    let pub_btn = Rect::from_xywh(bounds.min_x() + pad_x, cur_y, content_w, btn_h);
                    targets.push((pub_btn, ScmClickTarget::PublishToGitHubButton));
                    push_action_button(
                        scene,
                        pub_btn,
                        "$(github) Publish to GitHub",
                        theme.widgets.button_bg,
                        theme.chrome.button_border,
                        theme.chrome.button_fg,
                        font,
                    );
                }
            }
            ScmRepoState::NoFolder => {
                push_wrapped_paragraph(
                    scene,
                    "In order to use Git features, you can open a folder containing a Git repository or clone from a URL.",
                    theme.sidebar_fg,
                    &mut cur_y,
                );
                cur_y += 12.0;

                if cur_y + btn_h <= bounds.max_y() {
                    let open_btn = Rect::from_xywh(bounds.min_x() + pad_x, cur_y, content_w, btn_h);
                    targets.push((open_btn, ScmClickTarget::OpenFolderButton));
                    push_action_button(
                        scene,
                        open_btn,
                        "Open Folder",
                        theme.widgets.button_bg,
                        theme.chrome.button_border,
                        theme.chrome.button_fg,
                        font,
                    );
                    cur_y += btn_h + 12.0;
                }

                if let Some(status) = &self.status_message {
                    let err_size = (font.font_size * 0.82).max(10.0);
                    let err_line_h = (font.line_height * 0.95).max(14.0);
                    for line in wrap_text_lines(status, content_w, font, err_size)
                        .into_iter()
                        .take(4)
                    {
                        if cur_y + err_line_h > bounds.max_y() {
                            break;
                        }
                        scene.push_text(
                            GlyphRun::new(
                                line,
                                Point::new(bounds.min_x() + pad_x, cur_y),
                                Rect::from_xywh(
                                    bounds.min_x() + pad_x,
                                    cur_y,
                                    content_w,
                                    err_line_h,
                                ),
                                theme.editor_error_foreground,
                                err_size,
                            )
                            .with_font_metrics(font),
                        );
                        cur_y += err_line_h;
                    }
                    cur_y += 10.0;
                }

                push_docs_paragraph(
                    scene,
                    targets,
                    "To learn more about how to use Git and source control in RustCode",
                    "read our docs.",
                    &mut cur_y,
                );
            }
            ScmRepoState::Repository => {}
        }
    }

    fn compute_tree_content_height(
        &self,
        merge_count: usize,
        regular_count: usize,
        section_h: f32,
        row_h: f32,
        font: &FontMetrics,
    ) -> f32 {
        let mut h = 0.0;
        if self.multi_repo.repos.len() > 1 {
            h += section_h
                + if self.multi_repo.collapsed {
                    0.0
                } else {
                    self.multi_repo.repos.len() as f32 * row_h
                }
                + 6.0;
        }
        if merge_count > 0 {
            h += section_h
                + if self.merge_collapsed {
                    0.0
                } else {
                    merge_count as f32 * row_h
                }
                + 6.0;
        }
        let staged_rows = if self.staged_collapsed {
            0
        } else if self.view_mode == ScmViewMode::Tree {
            let pairs: Vec<(usize, &GitStatusEntry)> =
                self.repo.staged.iter().enumerate().collect();
            self.build_tree_rows("staged", &pairs).len()
        } else {
            self.repo.staged.len()
        };
        if !self.repo.staged.is_empty() {
            h += section_h + staged_rows as f32 * row_h + 6.0;
        }

        let changes_rows = if self.changes_collapsed {
            0
        } else if self.view_mode == ScmViewMode::Tree {
            let pairs: Vec<(usize, &GitStatusEntry)> = self
                .repo
                .changes
                .iter()
                .enumerate()
                .filter(|(_, e)| e.status != GitStatusKind::Conflicted)
                .collect();
            self.build_tree_rows("changes", &pairs).len()
        } else {
            regular_count
        };
        h += section_h + changes_rows as f32 * row_h + 6.0;

        if self.untracked_mode == UntrackedChangesMode::Separate {
            h += section_h
                + if self.untracked_collapsed {
                    0.0
                } else {
                    self.repo.untracked.len() as f32 * row_h
                };
        }

        if !self.graph_rows.is_empty()
            || self.ahead_behind.ahead > 0
            || self.ahead_behind.behind > 0
        {
            h += 6.0
                + section_h
                + if self.graph_collapsed {
                    0.0
                } else {
                    self.graph_rows.len().min(25) as f32 * row_h
                };
        }
        if !self.submodules.is_empty() {
            h += 6.0
                + section_h
                + if self.submodules_collapsed {
                    0.0
                } else {
                    self.submodules.len() as f32 * row_h
                };
        }
        if self.worktrees.len() > 1 {
            h += 6.0
                + section_h
                + if self.worktrees_collapsed {
                    0.0
                } else {
                    self.worktrees.len() as f32 * row_h
                };
        }
        if self.repo.staged.is_empty()
            && self.repo.changes.is_empty()
            && self.repo.untracked.is_empty()
        {
            h += 10.0 + font.line_height;
        }
        h + 12.0
    }

    #[allow(clippy::too_many_arguments)]
    fn render_file_row(
        &self,
        row_rect: Rect,
        entry: &GitStatusEntry,
        action_button_count: usize,
        depth: usize,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let file_name = entry
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| entry.path.to_string_lossy().to_string());

        let dir_path = if depth > 0 {
            ""
        } else {
            entry
                .path
                .parent()
                .and_then(|p| p.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("")
        };

        let right_actions_w = match action_button_count {
            0 => 8.0,
            1 => 28.0,
            _ => 48.0,
        };
        // Actions show only on the hovered or selected row, so the letter sits at the edge
        // otherwise.
        let actions_w = if self.row_actions_visible(row_rect) {
            right_actions_w
        } else {
            8.0
        };
        let badge_x = row_rect.max_x() - actions_w - 16.0;
        let icon_x = row_rect.min_x() + 20.0 + depth as f32 * 14.0;
        let icon_advance = self.file_icons.push(
            scene,
            &file_name,
            Point::new(icon_x, row_rect.min_y()),
            row_rect.height(),
            font.font_size,
            theme.sidebar_fg,
        );
        let text_x = icon_x + icon_advance;
        let max_text_right = (badge_x - 6.0).max(text_x);
        // One line box centred on the row for name, folder and letter alike.
        let text_y = row_rect.min_y() + (row_rect.height() - font.line_height) * 0.5;
        let deleted = entry.status == GitStatusKind::Deleted;
        let badge = entry.status.badge_str();
        let badge_color = match (entry.status, entry.is_staged) {
            (GitStatusKind::Modified, true) => theme.git.stage_modified,
            (GitStatusKind::Modified, false) => theme.git.modified,
            (GitStatusKind::Added, _) => theme.git.added,
            (GitStatusKind::Untracked, _) => theme.git.untracked,
            (GitStatusKind::Deleted, true) => theme.git.stage_deleted,
            (GitStatusKind::Deleted, false) => theme.git.deleted,
            (GitStatusKind::Conflicted, _) => theme.git.conflicting,
            (GitStatusKind::Renamed, true) => theme.git.stage_renamed,
            (GitStatusKind::Renamed, false) => theme.git.renamed,
        };

        let file_size = font.font_size;
        let avail_file_w = (max_text_right - text_x).max(0.0);
        let file_name = truncate_plain_text_to_width(&file_name, avail_file_w, font, file_size);
        let file_w = font.text_width_sized(&file_name, file_size);

        if avail_file_w > 0.0 {
            scene.push_text(
                GlyphRun::new(
                    file_name,
                    Point::new(text_x, text_y),
                    Rect::from_xywh(
                        text_x,
                        text_y,
                        file_w.min(avail_file_w),
                        font.line_height.min(row_rect.height()),
                    ),
                    badge_color,
                    file_size,
                )
                .with_font_metrics(font)
                .with_strikethrough(deleted),
            );
        }

        if !dir_path.is_empty() {
            let dir_x = text_x + file_w + 6.0;
            let avail_dir_w = (max_text_right - dir_x).max(0.0);
            if avail_dir_w > 8.0 {
                let dir_size = font.font_size * 0.9;
                let dir_text = truncate_plain_text_to_width(dir_path, avail_dir_w, font, dir_size);
                let dir_w = font.text_width_sized(&dir_text, dir_size);
                scene.push_text(
                    GlyphRun::new(
                        dir_text,
                        Point::new(dir_x, text_y),
                        Rect::from_xywh(
                            dir_x,
                            text_y,
                            dir_w.min(avail_dir_w),
                            font.line_height.min(row_rect.height()),
                        ),
                        theme.chrome.description_fg,
                        dir_size,
                    )
                    .with_font_metrics(font),
                );
            }
        }

        scene.push_text(
            GlyphRun::new(
                badge.to_string(),
                Point::new(badge_x, text_y),
                Rect::from_xywh(
                    badge_x,
                    text_y,
                    16.0,
                    font.line_height.min(row_rect.height()),
                ),
                badge_color,
                font.font_size * 0.9,
            )
            .with_font_metrics(font),
        );
    }

    /// Whether `row` is the selected file row.
    fn row_is_selected(&self, row: &ScmClickTarget) -> bool {
        let Some((section, path)) = &self.selected_row else {
            return false;
        };
        let (row_section, entry) = match row {
            ScmClickTarget::RowMerge(i) => (ScmRowSection::Merge, self.repo.changes.get(*i)),
            ScmClickTarget::RowStaged(i) => (ScmRowSection::Staged, self.repo.staged.get(*i)),
            ScmClickTarget::RowChanges(i) => (ScmRowSection::Changes, self.repo.changes.get(*i)),
            ScmClickTarget::RowUntracked(i) => {
                (ScmRowSection::Untracked, self.repo.untracked.get(*i))
            }
            _ => return false,
        };
        row_section == *section && entry.is_some_and(|e| &e.path == path)
    }

    /// Whether a row's inline actions show: on the hovered row and on the selected row.
    fn row_actions_visible(&self, row_rect: Rect) -> bool {
        is_hovered(self.hover_pos, row_rect) || *self.selected_row_rect.read() == Some(row_rect)
    }

    /// Light the selected row (`list.inactiveSelectionBackground`) or the row under the
    /// pointer (`list.hoverBackground`).
    fn push_row_hover(
        &self,
        scene: &mut Scene,
        row_rect: Rect,
        row: &ScmClickTarget,
        theme: &WorkbenchThemeStyles,
    ) {
        if self.row_is_selected(row) {
            *self.selected_row_rect.write() = Some(row_rect);
            scene.push_finite_quad(
                Quad::new(theme.modern.row_rect(row_rect))
                    .with_background(theme.interactive.list_inactive_selection_bg)
                    .with_corner_radius(theme.modern.item_radius()),
            );
        } else if is_hovered(self.hover_pos, row_rect) {
            push_list_hover(scene, row_rect, theme);
        }
    }

    /// A row's inline action (stage, unstage, discard): shown only while its row is hovered.
    fn push_row_action(
        &self,
        scene: &mut Scene,
        icon: &str,
        button: Rect,
        row_rect: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
    ) {
        if !self.row_actions_visible(row_rect) {
            return;
        }
        if is_hovered(self.hover_pos, button) {
            push_toolbar_hover(scene, button, theme);
        }
        push_centered_icon(
            scene,
            icon,
            button,
            theme.interactive.icon_foreground,
            font,
            font.font_size * 1.2,
        );
    }

    /// A title bar action with the toolbar hover square behind it.
    fn push_header_icon(
        &self,
        scene: &mut Scene,
        icon: &str,
        button: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        icon_size: f32,
    ) {
        if is_hovered(self.hover_pos, button) {
            push_toolbar_hover(scene, button, theme);
        }
        push_centered_icon(scene, icon, button, theme.sidebar_header_fg, font, icon_size);
    }

    /// The row or button under `pos` with its tooltip (file rows show path and status).
    pub(crate) fn hover_target_at(&self, pos: Point) -> Option<HoverTarget> {
        let targets = self.click_targets.read();
        let below = TooltipPlacement::Below;
        // Buttons are recorded after their row, so the last hit is the most specific.
        let (rect, target) = targets.iter().rev().find(|(r, _)| r.contains(pos))?;
        let tip = match target {
            ScmClickTarget::StageItem(_) | ScmClickTarget::StageUntrackedItem(_) => {
                Some("Stage Changes".to_string())
            }
            ScmClickTarget::UnstageItem(_) => Some("Unstage Changes".to_string()),
            ScmClickTarget::DiscardItem(_) | ScmClickTarget::DiscardUntrackedItem(_) => {
                Some("Discard Changes".to_string())
            }
            ScmClickTarget::RefreshButton => Some("Refresh".to_string()),
            ScmClickTarget::SyncButton => Some("Sync Changes".to_string()),
            ScmClickTarget::StageAllButton => Some("Stage All Changes".to_string()),
            ScmClickTarget::UnstageAllButton => Some("Unstage All Changes".to_string()),
            ScmClickTarget::ToggleViewModeButton => Some(match self.view_mode {
                ScmViewMode::List => "View as Tree".to_string(),
                ScmViewMode::Tree => "View as List".to_string(),
            }),
            ScmClickTarget::RowStaged(i) => self.repo.staged.get(*i).map(|e| self.row_tooltip(e)),
            ScmClickTarget::RowChanges(i) | ScmClickTarget::RowMerge(i) => {
                self.repo.changes.get(*i).map(|e| self.row_tooltip(e))
            }
            ScmClickTarget::RowUntracked(i) => {
                self.repo.untracked.get(*i).map(|e| self.row_tooltip(e))
            }
            _ => None,
        };
        let mut hit = HoverTarget::new(format!("scm:{target:?}"), *rect);
        if let Some(tip) = tip {
            hit = hit.with_tooltip(tip, below);
        }
        Some(hit)
    }

    fn row_tooltip(&self, entry: &GitStatusEntry) -> String {
        let path = match &self.workspace_root {
            Some(root) if entry.path.is_relative() => root.join(&entry.path),
            _ => entry.path.clone(),
        };
        let status = match entry.status {
            GitStatusKind::Modified => "Modified",
            GitStatusKind::Added => "Index Added",
            GitStatusKind::Untracked => "Untracked",
            GitStatusKind::Deleted => "Deleted",
            GitStatusKind::Conflicted => "Conflict",
            GitStatusKind::Renamed => "Renamed",
        };
        format!("{} \u{2022} {status}", path.display())
    }

    fn file_diff_contents(&self, entry: &GitStatusEntry) -> (String, String) {
        let path = &entry.path;
        if let Some(backend) = &self.git_backend {
            let full_path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                backend.root().join(path)
            };
            if entry.status == GitStatusKind::Untracked {
                let modif = std::fs::read_to_string(&full_path)
                    .ok()
                    .or_else(|| self.repo.get_file_diff(path).map(|(_, m)| m.to_string()))
                    .unwrap_or_default();
                return (String::new(), modif);
            }
            if entry.is_staged {
                let orig = backend.show_head(path).ok().flatten().unwrap_or_default();
                let modif = if entry.status == GitStatusKind::Deleted {
                    String::new()
                } else {
                    backend
                        .show_stage(path, 0)
                        .ok()
                        .flatten()
                        .or_else(|| std::fs::read_to_string(&full_path).ok())
                        .unwrap_or_default()
                };
                return (orig, modif);
            }
            let orig = backend
                .show_stage(path, 0)
                .ok()
                .flatten()
                .or_else(|| backend.show_head(path).ok().flatten())
                .unwrap_or_default();
            let modif = if entry.status == GitStatusKind::Deleted {
                String::new()
            } else {
                std::fs::read_to_string(&full_path).unwrap_or_default()
            };
            return (orig, modif);
        }

        if let Some((o, m)) = self.repo.get_file_diff(path) {
            return (o.to_string(), m.to_string());
        }
        let full_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.repo.root.join(path)
        };
        let modif = std::fs::read_to_string(&full_path)
            .or_else(|_| std::fs::read_to_string(path))
            .unwrap_or_default();
        (String::new(), modif)
    }

    /// Returns `true` when the SCM commit message text input has keyboard focus.
    pub fn is_input_focused(&self) -> bool {
        self.commit_input_focused
    }

    /// Resolve a repository-relative entry path against `self.repo.root`.
    pub fn resolve_entry_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() || path.has_root() {
            path.to_path_buf()
        } else {
            self.repo.root.join(path)
        }
    }

    fn normalize_repo_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() || path.has_root() {
            if let Ok(stripped) = path.strip_prefix(&self.repo.root) {
                return stripped.to_path_buf();
            }
        }
        path.to_path_buf()
    }

    fn entry_matches_path(&self, entry_path: &Path, raw: &Path, normalized: &Path) -> bool {
        if entry_path == raw || entry_path == normalized {
            return true;
        }
        let entry_abs = self.resolve_entry_path(entry_path);
        let raw_abs = self.resolve_entry_path(raw);
        rustcode_platform::paths_equivalent(&entry_abs, &raw_abs)
    }

    fn find_entry(&self, path: &Path, group: Option<&str>) -> Option<GitStatusEntry> {
        let norm = self.normalize_repo_path(path);
        let matches = |e: &&GitStatusEntry| self.entry_matches_path(&e.path, path, &norm);
        match group {
            Some("index") => self.repo.staged.iter().find(matches).cloned(),
            Some("workingTree") => self
                .repo
                .changes
                .iter()
                .filter(|e| e.status != GitStatusKind::Conflicted)
                .find(matches)
                .or_else(|| self.repo.changes.iter().find(matches))
                .cloned(),
            Some("merge") => self
                .repo
                .changes
                .iter()
                .filter(|e| e.status == GitStatusKind::Conflicted)
                .find(matches)
                .or_else(|| self.repo.changes.iter().find(matches))
                .cloned(),
            Some("untracked") => self.repo.untracked.iter().find(matches).cloned(),
            _ => self
                .repo
                .changes
                .iter()
                .find(matches)
                .or_else(|| self.repo.untracked.iter().find(matches))
                .or_else(|| self.repo.staged.iter().find(matches))
                .cloned(),
        }
    }

    fn row_hit_from_target(&self, target: &ScmClickTarget) -> Option<ScmRowHit> {
        match target {
            ScmClickTarget::RowStaged(i) => self.repo.staged.get(*i).map(|e| ScmRowHit {
                path: e.path.clone(),
                group: "index",
                is_staged: true,
                is_untracked: false,
            }),
            ScmClickTarget::RowChanges(i) => self.repo.changes.get(*i).map(|e| ScmRowHit {
                path: e.path.clone(),
                group: "workingTree",
                is_staged: false,
                is_untracked: e.status == GitStatusKind::Untracked,
            }),
            ScmClickTarget::RowUntracked(i) => self.repo.untracked.get(*i).map(|e| ScmRowHit {
                path: e.path.clone(),
                group: "untracked",
                is_staged: false,
                is_untracked: true,
            }),
            ScmClickTarget::RowMerge(i) => self.repo.changes.get(*i).map(|e| ScmRowHit {
                path: e.path.clone(),
                group: "merge",
                is_staged: false,
                is_untracked: false,
            }),
            _ => None,
        }
    }

    fn context_hit_from_target(&self, target: &ScmClickTarget) -> Option<ScmContextHit> {
        if let Some(row) = self.row_hit_from_target(target) {
            return Some(ScmContextHit::Resource(row));
        }
        match target {
            ScmClickTarget::ToggleStaged => Some(ScmContextHit::Group { group: "index" }),
            ScmClickTarget::ToggleChanges => Some(ScmContextHit::Group {
                group: "workingTree",
            }),
            ScmClickTarget::ToggleUntracked => Some(ScmContextHit::Group { group: "untracked" }),
            ScmClickTarget::ToggleMergeChanges => Some(ScmContextHit::Group { group: "merge" }),
            ScmClickTarget::ToggleTreeDir(key) => {
                parse_tree_dir_key(key).map(|(dir, group)| ScmContextHit::Folder { dir, group })
            }
            _ => None,
        }
    }

    /// Hit-test the rendered SCM change row at vertical coordinate `y` (respecting current scroll
    /// offset, clip bounds, List/Tree mode, and font metrics from the last render).
    pub fn hit_test_row(&self, y: f32) -> Option<ScmRowHit> {
        self.click_targets
            .read()
            .iter()
            .rev()
            .find_map(|(rect, target)| {
                if y >= rect.min_y() && y < rect.max_y() {
                    self.row_hit_from_target(target)
                } else {
                    None
                }
            })
    }

    /// Hit-test the rendered SCM change row under `pos` (ignoring inline row action buttons so
    /// right-clicking anywhere across the row hits that row).
    pub fn hit_test_row_at(&self, pos: Point) -> Option<ScmRowHit> {
        self.click_targets
            .read()
            .iter()
            .rev()
            .find_map(|(rect, target)| {
                if rect.contains(pos) {
                    self.row_hit_from_target(target)
                } else {
                    None
                }
            })
    }

    /// Hit-test a rendered SCM change row, group header, or tree-view folder row under `pos`.
    pub fn hit_test_context_at(&self, pos: Point) -> Option<ScmContextHit> {
        self.click_targets
            .read()
            .iter()
            .rev()
            .find_map(|(rect, target)| {
                if rect.contains(pos) {
                    self.context_hit_from_target(target)
                } else {
                    None
                }
            })
    }

    /// Capture the file row, group header, or folder under `pos` for the next SCM context menu.
    pub fn set_context_target_at(&mut self, pos: Point) -> Option<ScmContextHit> {
        let hit = self.hit_test_context_at(pos);
        if hit.is_some() {
            self.commit_input_focused = false;
        }
        self.context_target = hit.clone();
        hit
    }

    /// Capture the change row under `pos` for `scm/resourceState/context` and return its VS Code
    /// `scmResourceGroup` id (`"index"`, `"workingTree"`, `"untracked"`, or `"merge"`).
    pub fn set_context_row_at(&mut self, pos: Point) -> Option<&'static str> {
        let hit = self.hit_test_row_at(pos).map(ScmContextHit::Resource);
        if hit.is_some() {
            self.commit_input_focused = false;
        }
        self.context_target = hit;
        match &self.context_target {
            Some(ScmContextHit::Resource(row)) => Some(row.group),
            _ => None,
        }
    }

    pub fn context_target(&self) -> Option<&ScmContextHit> {
        self.context_target.as_ref()
    }

    pub fn context_row(&self) -> Option<&ScmRowHit> {
        match self.context_target.as_ref() {
            Some(ScmContextHit::Resource(row)) => Some(row),
            _ => None,
        }
    }

    pub fn context_group(&self) -> Option<&'static str> {
        match self.context_target.as_ref() {
            Some(ScmContextHit::Resource(row)) => Some(row.group),
            Some(ScmContextHit::Group { group }) | Some(ScmContextHit::Folder { group, .. }) => {
                Some(*group)
            }
            None => None,
        }
    }

    /// Resolved path of the last right-clicked SCM file row (for `git.openFile` in `window.rs`).
    pub fn context_file_path(&self) -> Option<PathBuf> {
        self.context_row()
            .map(|row| self.resolve_entry_path(&row.path))
    }

    pub fn set_context_target(&mut self, target: Option<ScmContextHit>) {
        self.context_target = target;
    }

    pub fn clear_context_target(&mut self) {
        self.context_target = None;
    }

    /// Return `(title, original, modified)` diff info for `path` (staged or working tree).
    pub fn diff_info(&self, path: &Path, staged: bool) -> Option<(String, String, String)> {
        let entry = if staged {
            self.find_entry(path, Some("index"))?
        } else {
            self.find_entry(path, Some("workingTree"))
                .or_else(|| self.find_entry(path, Some("untracked")))
                .or_else(|| self.find_entry(path, Some("merge")))?
        };
        let (orig, modif) = self.file_diff_contents(&entry);
        let title = diff_title_for_entry(&entry);
        Some((title, orig, modif))
    }

    /// Queue [`ScmAction::OpenDiff`] in `self.last_action` for `path`.
    /// Returns `true` if a matching status entry was found.
    pub fn open_change(&mut self, path: &Path, staged: Option<bool>) -> bool {
        let entry = match staged {
            Some(true) => self.find_entry(path, Some("index")),
            Some(false) => self
                .find_entry(path, Some("workingTree"))
                .or_else(|| self.find_entry(path, Some("untracked")))
                .or_else(|| self.find_entry(path, Some("merge"))),
            None => self.find_entry(path, None),
        };
        let Some(entry) = entry else {
            return false;
        };
        self.open_diff_for_entry(&entry);
        true
    }

    /// Execute a Git command chosen from an SCM context menu or view title against the stored
    /// path-backed [`ScmContextHit`], consuming `context_target` on handled commands so later
    /// global actions cannot inherit a stale row/group/folder target.
    ///
    /// Returns `false` *without* clearing `context_target` for unhandled commands (including
    /// `git.openFile`, which the window handles via [`Self::context_file_path`] and then clears).
    pub fn run_context_command(&mut self, command: &str) -> bool {
        if !matches!(
            command,
            "git.openChange"
                | "git.stage"
                | "git.unstage"
                | "git.clean"
                | "git.stageAll"
                | "git.unstageAll"
                | "git.cleanAll"
                | "git.commit"
                | "git.commitAmend"
                | "git.commitStagedSigned"
                | "git.commitNoVerify"
                | "git.refresh"
        ) {
            return false;
        }
        let target = self.context_target.take();
        let result: Result<(), GitError> = match command {
            "git.openChange" => {
                if let Some(ScmContextHit::Resource(row)) = &target {
                    if let Some(entry) = self.find_entry(&row.path, Some(row.group)) {
                        self.open_diff_for_entry(&entry);
                    }
                }
                Ok(())
            }
            "git.stage" => match &target {
                Some(ScmContextHit::Resource(row)) if !row.is_staged => self.stage_file(&row.path),
                Some(ScmContextHit::Folder { dir, group }) if *group != "index" => {
                    self.stage_folder_in_group(dir, group).map(|_| ())
                }
                _ => Ok(()),
            },
            "git.unstage" => match &target {
                Some(ScmContextHit::Resource(row)) if row.is_staged => self.unstage_file(&row.path),
                Some(ScmContextHit::Folder { dir, group }) if *group == "index" => {
                    self.unstage_folder(dir).map(|_| ())
                }
                _ => Ok(()),
            },
            "git.clean" => {
                // Single-file discard from UI always routes through the confirmation row first.
                if let Some(ScmContextHit::Resource(row)) = target {
                    if !row.is_staged {
                        self.request_discard(row.path, row.is_untracked);
                    }
                }
                Ok(())
            }
            "git.stageAll" => match &target {
                Some(ScmContextHit::Folder { dir, group }) if *group != "index" => {
                    self.stage_folder_in_group(dir, group).map(|_| ())
                }
                Some(ScmContextHit::Group { group }) if *group != "index" => {
                    self.stage_group(group).map(|_| ())
                }
                _ => self.stage_all(),
            },
            "git.unstageAll" => match &target {
                Some(ScmContextHit::Folder { dir, group }) if *group == "index" => {
                    self.unstage_folder(dir).map(|_| ())
                }
                _ => self.unstage_all(),
            },
            "git.cleanAll" => match &target {
                Some(ScmContextHit::Group { group }) => {
                    self.discard_all_in_group(group).map(|_| ())
                }
                _ => self.discard_all().map(|_| ()),
            },
            "git.commit" => {
                let _ = self.commit(None);
                Ok(())
            }
            "git.commitAmend" | "git.commitStagedSigned" | "git.commitNoVerify" => {
                let mut options = self.commit_options.clone();
                match command {
                    "git.commitAmend" => options.amend = true,
                    "git.commitStagedSigned" => options.signoff = true,
                    _ => options.no_verify = true,
                }
                let message = self.commit_message.clone();
                let _ = self.commit_with_options(&message, &options);
                Ok(())
            }
            "git.refresh" => {
                let res = if self.git_backend.is_some() {
                    self.refresh_from_git()
                } else {
                    Ok(())
                };
                if res.is_ok() {
                    self.last_action = Some(ScmAction::Refresh);
                }
                res
            }
            _ => unreachable!(),
        };
        if let Err(err) = result {
            self.record_op_error(&err);
        }
        true
    }

    fn open_diff_for_entry(&mut self, entry: &GitStatusEntry) {
        let (orig, modif) = self.file_diff_contents(entry);
        let title = diff_title_for_entry(entry);

        self.last_action = Some(ScmAction::OpenDiff {
            path: entry.path.clone(),
            title,
            original: orig,
            modified: modif,
        });
    }
}

fn diff_title_for_entry(entry: &GitStatusEntry) -> String {
    let file_name = entry
        .path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "diff".to_string());
    if entry.is_staged {
        format!("{file_name} (Index)")
    } else if entry.status == GitStatusKind::Untracked {
        format!("{file_name} (Untracked)")
    } else {
        format!("{file_name} (Working Tree)")
    }
}

fn parse_tree_dir_key(key: &str) -> Option<(PathBuf, &'static str)> {
    let (prefix, dir) = key.split_once(':')?;
    let group = match prefix {
        "staged" => "index",
        "changes" => "workingTree",
        "untracked" => "untracked",
        "merge" => "merge",
        _ => return None,
    };
    Some((PathBuf::from(dir), group))
}

fn path_in_folder(entry_path: &Path, dir: &Path) -> bool {
    let norm_dir = dir
        .to_string_lossy()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();
    if norm_dir.is_empty() {
        return true;
    }
    let norm_entry = entry_path.to_string_lossy().replace('\\', "/");
    let norm_entry = norm_entry.trim_start_matches("./");
    norm_entry == norm_dir
        || norm_entry
            .strip_prefix(&norm_dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn render_tree_dir_row(
    row_rect: Rect,
    dir_name: &str,
    collapsed: bool,
    file_count: usize,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) {
    let chevron = if collapsed {
        "chevron-right"
    } else {
        "chevron-down"
    };
    let label = format!("$({chevron}) {} ({})", dir_name, file_count);
    let y = row_rect.min_y() + (row_rect.height() - font.line_height) * 0.5;
    let _ = push_label_glyph_runs(
        scene,
        &label,
        Point::new(row_rect.min_x() + 14.0, y),
        row_rect,
        font,
        font.font_size,
        theme.sidebar_fg,
        false,
        false,
        false,
    );
}

fn push_action_button(
    scene: &mut Scene,
    rect: Rect,
    label: &str,
    bg: Rgba,
    border: Rgba,
    fg: Rgba,
    font: &FontMetrics,
) {
    scene.push_quad(
        Quad::new(rect)
            .with_background(bg)
            .with_border_edges(border, Edges::all(1.0))
            .with_corner_radius(3.0),
    );
    let label_size = (font.font_size * 0.9).max(11.0);
    let label_w = measure_label_width(label, font, label_size);
    let text_x = (rect.min_x() + (rect.width() - label_w) * 0.5).max(rect.min_x() + 4.0);
    let text_y = rect.min_y() + ((rect.height() - font.line_height) * 0.5).max(0.0);
    let _ = push_label_glyph_runs(
        scene,
        label,
        Point::new(text_x, text_y),
        rect,
        font,
        label_size,
        fg,
        false,
        false,
        false,
    );
}

fn push_centered_icon(
    scene: &mut Scene,
    icon_label: &str,
    rect: Rect,
    color: Rgba,
    font: &FontMetrics,
    font_size: f32,
) {
    let w = measure_label_width(icon_label, font, font_size);
    let x = rect.min_x() + ((rect.width() - w) * 0.5).max(0.0);
    // Glyphs sit in the middle of a `line_height` box: centre that box on the rect.
    let y = rect.min_y() + (rect.height() - font.line_height) * 0.5;
    let _ = push_label_glyph_runs(
        scene,
        icon_label,
        Point::new(x, y),
        rect,
        font,
        font_size,
        color,
        false,
        false,
        false,
    );
}

/// Top-level section of the view (Graph, Repositories, ...).
fn render_section_header(
    scene: &mut Scene,
    rect: Rect,
    collapsed: bool,
    title: &str,
    count: Option<usize>,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    crate::section::push_section_header(scene, rect, collapsed, false, title, count, theme, font);
}

/// A resource group ("Staged Changes", "Changes"): a plain tree row with a count badge.
fn render_group_row(
    scene: &mut Scene,
    rect: Rect,
    collapsed: bool,
    title: &str,
    count: usize,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    let chevron = if collapsed {
        "$(chevron-right)"
    } else {
        "$(chevron-down)"
    };
    let text_y = rect.min_y() + ((rect.height() - font.line_height) * 0.5).max(0.0);
    let _ = push_label_glyph_runs(
        scene,
        &format!("{chevron} {title}"),
        Point::new(rect.min_x() + 8.0, text_y),
        Rect::from_xywh(
            rect.min_x() + 8.0,
            rect.min_y(),
            (rect.width() - 48.0).max(0.0),
            rect.height(),
        ),
        font,
        font.font_size,
        theme.sidebar_fg,
        false,
        false,
        false,
    );
    crate::section::push_count_badge(
        scene,
        count,
        rect.max_x() - 8.0,
        rect.min_y() + rect.height() * 0.5,
        theme,
        font,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::os_ux::InMemoryClipboardBackend;
    use rustcode_platform::render::{KeyCode, KeyEvent, MouseButton, MouseEvent, ScrollEvent};
    use rustcode_protocols::git::InMemoryGitBackend;

    fn click_rect_center(scm: &mut ScmView, bounds: Rect, target: ScmClickTarget) -> EventResult {
        let rect = scm
            .target_rect(target.clone())
            .unwrap_or_else(|| panic!("expected click target {:?}", target));
        let pt = Point::new(
            rect.min_x() + rect.width() * 0.5,
            rect.min_y() + rect.height() * 0.5,
        );
        scm.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(pt, MouseButton::Left)),
            bounds,
        )
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A repository with one commit and a staged edit, or `None` without git.
    fn repo_with_staged_edit() -> Option<tempfile::TempDir> {
        if std::process::Command::new("git").arg("--version").output().is_err() {
            return None;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git_in(dir, &["init", "-q", "-b", "main"]);
        git_in(dir, &["config", "user.email", "dev@example.com"]);
        git_in(dir, &["config", "user.name", "Dev"]);
        git_in(dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git_in(dir, &["add", "."]);
        git_in(dir, &["commit", "-q", "-m", "first"]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        git_in(dir, &["add", "."]);
        Some(tmp)
    }

    #[test]
    fn test_scm_commit_kinds_live_in_a_menu_beside_the_commit_button() {
        let Some(tmp) = repo_with_staged_edit() else {
            return;
        };
        let mut scm = ScmView::default();
        assert!(scm.open_workspace_git(tmp.path()).unwrap());

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);
        for old_button in ["Amend", "Sign", "GPG", "NoVer", "Undo"] {
            assert!(!scene.glyph_runs().iter().any(|r| r.text == old_button));
        }
        let commit = scm.target_rect(ScmClickTarget::CommitButton).unwrap();
        let arrow = scm.target_rect(ScmClickTarget::CommitMenuButton).unwrap();
        assert!(arrow.min_x() >= commit.max_x());

        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::CommitMenuButton),
            EventResult::Consumed
        );
        assert_eq!(
            scm.commit_menu_request,
            Some(Point::new(arrow.min_x(), arrow.max_y()))
        );

        // "Commit Staged (Signed Off)" from that menu adds the sign-off line.
        scm.set_commit_message("second");
        assert!(scm.run_context_command("git.commitStagedSigned"));
        let body = git_in(tmp.path(), &["log", "-1", "--format=%B"]);
        assert!(body.contains("second"));
        assert!(body.contains("Signed-off-by: Dev <dev@example.com>"));
        // The sign-off was for that one commit.
        assert!(!scm.commit_options.signoff);

        // "Commit (Amend)" rewrites the last commit instead of adding one.
        std::fs::write(tmp.path().join("a.txt"), "three\n").unwrap();
        git_in(tmp.path(), &["add", "."]);
        scm.refresh_from_git().unwrap();
        assert!(scm.run_context_command("git.commitAmend"));
        assert_eq!(git_in(tmp.path(), &["rev-list", "--count", "HEAD"]).trim(), "2");
        assert_eq!(git_in(tmp.path(), &["show", "HEAD:a.txt"]), "three\n");
    }

    #[test]
    fn test_scm_lists_untracked_files_in_changes_unless_set_otherwise() {
        let Some(tmp) = repo_with_staged_edit() else {
            return;
        };
        let dir = tmp.path();
        git_in(dir, &["commit", "-q", "-m", "second"]);
        std::fs::write(dir.join("a.txt"), "edited\n").unwrap();
        std::fs::write(dir.join("new.txt"), "new\n").unwrap();

        let mut scm = ScmView::default();
        assert!(scm.open_workspace_git(dir).unwrap());
        let listed: Vec<_> = scm.repo.changes.iter().map(|e| (e.path.clone(), e.status)).collect();
        assert_eq!(
            listed,
            vec![
                (PathBuf::from("a.txt"), GitStatusKind::Modified),
                (PathBuf::from("new.txt"), GitStatusKind::Untracked),
            ]
        );
        assert!(scm.repo.untracked.is_empty());
        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Changes"));
        assert!(!scene.contains_text("Untracked"));

        // Discarding the untracked row from Changes deletes the file after the prompt.
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::DiscardItem(1)),
            EventResult::Consumed
        );
        assert!(scm.pending_discard_confirm.as_ref().unwrap().is_untracked);
        scm.confirm_pending_discard().unwrap();
        assert!(!dir.join("new.txt").exists());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "edited\n");

        std::fs::write(dir.join("new.txt"), "new\n").unwrap();
        scm.set_untracked_mode(UntrackedChangesMode::Separate);
        assert_eq!(scm.repo.changes.len(), 1);
        assert_eq!(scm.repo.untracked.len(), 1);
        scm.set_untracked_mode(UntrackedChangesMode::Hidden);
        assert_eq!(scm.repo.changes.len(), 1);
        assert!(scm.repo.untracked.is_empty());
    }

    #[test]
    fn test_scm_view_default_is_empty_no_sample_data() {
        let scm = ScmView::default();
        assert!(scm.git_backend.is_none());
        assert_eq!(scm.repo_state(), &ScmRepoState::NoFolder);
        assert!(!scm.is_repo_active());
        assert!(scm.branch_name().is_none());
        assert_eq!(scm.change_count(), 0);

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Source Control"));
        assert!(scene.contains_text("Open Folder"));
        assert!(!scene.contains_text("Message (Ctrl+Enter to commit)"));
        assert!(!scene.contains_text("Staged Changes"));
        assert!(!scene.contains_text("Untracked"));
        assert!(scm.target_rect(ScmClickTarget::CommitButton).is_none());
    }

    #[test]
    fn test_scm_view_commit_multiline_history_and_staging_actions() {
        let mut scm = ScmView::default();
        let backend = Arc::new(InMemoryGitBackend::new(ScmRepository::sample_repository()));
        scm.set_git_backend(backend);
        assert!(scm.is_repo_active());
        assert_eq!(scm.branch_name(), Some("main"));
        assert_eq!(scm.change_count(), 3);

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Source Control"));
        assert!(scene.contains_text("Staged Changes"));

        // Focus and type multiline message using Enter for newline and Ctrl+Enter to commit
        scm.commit_input_focused = true;
        for ch in ['f', 'e', 'a', 't'] {
            scm.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        scm.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        scm.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('b'), Modifiers::none())),
            bounds,
        );
        assert_eq!(scm.commit_message, "feat\nb");
        assert!(scm.commit_counter_label().contains("4/72"));
        assert!(scm.commit_counter_label().contains("2 lines"));

        // Ctrl+Enter submits commit and records message into history
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        let res = scm.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, ctrl)),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(scm.commit_message.is_empty());
        assert_eq!(scm.repo.commits.len(), 1);
        assert_eq!(scm.commit_history(), vec!["feat\nb".to_string()]);

        // Pressing ArrowUp recalls previous commit message from history
        scm.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())),
            bounds,
        );
        assert_eq!(scm.commit_message, "feat\nb");
    }

    #[test]
    fn test_scm_commit_input_clipboard_selection_arrows_and_ime() {
        let mut scm = ScmView::default();
        let backend = Arc::new(InMemoryGitBackend::new(ScmRepository::sample_repository()));
        scm.set_git_backend(backend);
        let clipboard = Arc::new(InMemoryClipboardBackend::new());
        scm.set_clipboard_backend(clipboard.clone());

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);

        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::CommitInput),
            EventResult::Consumed
        );
        assert!(scm.commit_input_focused);

        // Paste multiline text via Ctrl+V (preserves internal newline, strips trailing newline)
        clipboard.write_text("feat: initial\nbody line\n").unwrap();
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        assert_eq!(
            scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('v'), ctrl)), bounds),
            EventResult::Consumed
        );
        assert_eq!(scm.commit_message, "feat: initial\nbody line");

        // Ctrl+A selects all, Ctrl+C copies
        scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('a'), ctrl)), bounds);
        assert_eq!(scm.commit_selection_range(), Some((0, scm.commit_message.len())));
        clipboard.write_text("other").unwrap();
        scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl)), bounds);
        assert_eq!(clipboard.read_text().unwrap(), "feat: initial\nbody line");

        // Ctrl+X cuts selection
        scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('x'), ctrl)), bounds);
        assert_eq!(scm.commit_message, "");

        // IME commit inserts Unicode text
        scm.handle_event(&InputEvent::ImeCommit("fix: 日本語".to_string()), bounds);
        assert_eq!(scm.commit_message, "fix: 日本語");

        // Home + Shift+Right*3 + Delete removes "fix"
        scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Home, Modifiers::none())), bounds);
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        for _ in 0..3 {
            scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, shift)), bounds);
        }
        scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Delete, Modifiers::none())), bounds);
        assert_eq!(scm.commit_message, ": 日本語");
    }

    #[test]
    fn test_scm_uninitialized_folder_initialize_and_confirmed_discard_lifecycle() {
        let tmp = std::env::temp_dir().join(format!(
            "rc_scm_init_flow_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("README.md"), "# Hello\n").unwrap();
        std::fs::write(tmp.join("src").join("main.rs"), "fn main() {}\n").unwrap();

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 680.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut scm = ScmView::default();
        scm.set_untracked_mode(UntrackedChangesMode::Separate);
        assert!(!scm.open_workspace_git(&tmp).unwrap());
        assert_eq!(scm.repo_state(), &ScmRepoState::NotAGitRepository(tmp.clone()));

        let mut uninit_scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut uninit_scene);
        assert!(uninit_scene.contains_text("Initialize Repository"));

        // Initialize Repository
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::InitializeRepositoryButton),
            EventResult::Consumed
        );
        assert!(scm.is_repo_active());
        assert_eq!(scm.last_action, Some(ScmAction::InitializeRepository));
        assert_eq!(scm.repo.untracked.len(), 2);

        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&tmp)
                .args(args)
                .output()
                .expect("git should run");
            assert!(out.status.success());
        };
        run_git(&["config", "user.name", "RustCode Test"]);
        run_git(&["config", "user.email", "test@rustcode.local"]);
        run_git(&["config", "commit.gpgsign", "false"]);
        run_git(&["config", "core.autocrlf", "false"]);

        // Stage all & commit
        let mut s2 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s2);
        click_rect_center(&mut scm, bounds, ScmClickTarget::StageAllButton);
        scm.set_commit_message("Initial commit");
        let mut s4 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s4);
        click_rect_center(&mut scm, bounds, ScmClickTarget::CommitButton);
        assert_eq!(scm.change_count(), 0);
        assert_eq!(scm.repo.commits.len(), 1);

        // Modify tracked file & add untracked file -> verify discard NEVER happens silently
        std::fs::write(tmp.join("README.md"), "# Hello Updated\n").unwrap();
        std::fs::write(tmp.join("scratch.txt"), "temp\n").unwrap();
        scm.refresh_from_git().unwrap();
        assert_eq!(scm.repo.changes.len(), 1);
        assert_eq!(scm.repo.untracked.len(), 1);

        let mut s5 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s5);
        click_rect_center(&mut scm, bounds, ScmClickTarget::DiscardItem(0));
        // File MUST STILL BE MODIFIED until explicitly confirmed!
        assert!(scm.pending_discard_confirm.is_some());
        assert_eq!(
            std::fs::read_to_string(tmp.join("README.md")).unwrap(),
            "# Hello Updated\n"
        );

        // Render confirmation banner and click Confirm Discard
        let mut s6 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s6);
        assert!(s6.contains_text("Confirm Discard"));
        click_rect_center(&mut scm, bounds, ScmClickTarget::ConfirmDiscardButton);
        assert!(scm.pending_discard_confirm.is_none());
        assert_eq!(
            std::fs::read_to_string(tmp.join("README.md")).unwrap(),
            "# Hello\n"
        );

        // Confirmed discard of untracked file
        let mut s7 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s7);
        click_rect_center(&mut scm, bounds, ScmClickTarget::DiscardUntrackedItem(0));
        assert!(tmp.join("scratch.txt").exists());
        assert!(scm.pending_discard_confirm.as_ref().unwrap().is_untracked);
        let mut s8 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s8);
        click_rect_center(&mut scm, bounds, ScmClickTarget::ConfirmDiscardButton);
        assert!(!tmp.join("scratch.txt").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_scm_tree_mode_multi_repo_commit_graph_and_gutter_diff_peek() {
        // 1. Multi-repo discovery with two sibling git repos
        let root = std::env::temp_dir().join(format!(
            "rc_scm_multi_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let repo_a = root.join("repo_a");
        let repo_b = root.join("repo_b");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();
        for dir in [&repo_a, &repo_b] {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["init", "-b", "main"])
                .output()
                .unwrap();
            assert!(out.status.success());
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["config", "user.name", "Tester"])
                .output();
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["config", "user.email", "t@test.local"])
                .output();
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["config", "commit.gpgsign", "false"])
                .output();
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["config", "core.autocrlf", "false"])
                .output();
        }
        std::fs::create_dir_all(repo_a.join("src")).unwrap();
        std::fs::write(repo_a.join("src/lib.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_a)
            .args(["add", "."])
            .output();
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo_a)
            .args(["commit", "-m", "init a"])
            .output();
        std::fs::write(repo_a.join("src/lib.rs"), "fn alpha() {}\nfn b() {}\n").unwrap();

        let mut scm = ScmView::default();
        let discovered = scm.discover_workspace_repos(&[root.as_path()]);
        assert_eq!(discovered, 2);
        assert!(scm.is_repo_active());

        // Select repo_a explicitly
        let idx_a = scm
            .multi_repo
            .repos
            .iter()
            .position(|r| r.name == "repo_a")
            .unwrap();
        assert!(scm.select_repository(idx_a));

        // 2. Tree View mode groups `src/lib.rs` under directory `src`
        scm.toggle_view_mode();
        assert_eq!(scm.view_mode, ScmViewMode::Tree);
        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 720.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("REPOSITORIES"));
        assert!(scene.contains_text("src (1)"));

        // 3. Commit graph lanes & badges
        let commits = vec![
            GitGraphCommit {
                hash: "aaa1111".to_string(),
                short_hash: "aaa1111".to_string(),
                parents: vec!["bbb2222".to_string(), "ccc3333".to_string()],
                author: "Dev".to_string(),
                author_email: "dev@example.com".to_string(),
                timestamp: 1000,
                subject: "Merge feature".to_string(),
                refs: vec!["HEAD -> main".to_string(), "tag: v1.0".to_string()],
            },
            GitGraphCommit {
                hash: "bbb2222".to_string(),
                short_hash: "bbb2222".to_string(),
                parents: vec![],
                author: "Dev".to_string(),
                author_email: "dev@example.com".to_string(),
                timestamp: 900,
                subject: "Initial".to_string(),
                refs: vec!["origin/main".to_string()],
            },
        ];
        let rows = compute_commit_graph_lanes(&commits);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].lane, 0);
        assert_eq!(rows[0].parent_edges.len(), 2);
        assert_eq!(rows[0].badges[0].kind, GraphRefKind::Head);
        assert_eq!(rows[0].badges[1].kind, GraphRefKind::Tag);

        // 4. Inline GutterDiffPeekView with word-level diff + Stage Hunk + Revert Hunk
        let peek = scm
            .open_gutter_diff_peek(Path::new("src/lib.rs"), 1)
            .unwrap();
        assert!(peek.is_open);
        let preview_lines = peek.diff_preview_lines();
        assert!(preview_lines.iter().any(|l| l.is_deleted && l.text.contains("fn a()")));
        assert!(preview_lines.iter().any(|l| !l.is_deleted && l.text.contains("fn alpha()")));
        assert!(preview_lines.iter().any(|l| !l.highlight_spans.is_empty()));

        let reverted = peek
            .revert_active_hunk_in_text("fn alpha() {}\nfn b() {}\n")
            .unwrap();
        assert_eq!(reverted, "fn a() {}\nfn b() {}\n");

        let mut peek_scene = Scene::new();
        peek.render(Rect::from_xywh(0.0, 0.0, 640.0, 180.0), &theme, &font, &mut peek_scene);
        assert!(peek_scene.contains_text("Stage Hunk"));
        assert!(peek_scene.contains_text("Revert Hunk"));

        // 5. Commit with options (--amend / --signoff) & Undo Last Commit
        scm.stage_hunk(Path::new("src/lib.rs"), 0).unwrap();
        assert_eq!(scm.repo.staged.len(), 1);
        scm.commit_with_options(
            "feat: rename a to alpha",
            &GitCommitOptions {
                signoff: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(scm.repo.commits.len(), 2);
        scm.undo_last_commit().unwrap();
        assert_eq!(scm.repo.commits.len(), 1);
        assert_eq!(scm.repo.staged.len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_scm_initialize_repository_missing_git_binary_shows_error() {
        let tmp = std::env::temp_dir().join(format!(
            "rc_scm_missing_git_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let mut scm = ScmView::default();
        scm.set_git_binary("definitely-missing-git-binary-xyz");
        assert!(matches!(
            scm.open_workspace_git(&tmp),
            Err(GitError::GitNotFound)
        ));
        assert_eq!(scm.repo_state(), &ScmRepoState::NotAGitRepository(tmp.clone()));
        assert!(!scm.is_repo_active());

        let init_err = scm.initialize_repository();
        assert!(matches!(init_err, Err(GitError::GitNotFound)));
        assert!(!scm.is_repo_active());
        assert!(matches!(
            scm.last_action,
            Some(ScmAction::OperationError { .. })
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_scm_tree_scroll_and_nan_safety() {
        let mut repo = ScmRepository::new(PathBuf::from("/workspace/many"));
        for i in 0..40 {
            repo.untracked.push(GitStatusEntry {
                path: PathBuf::from(format!("file_{i}.txt")),
                status: GitStatusKind::Untracked,
                is_staged: false,
            });
        }
        let mut scm = ScmView::new(repo);
        scm.untracked_mode = UntrackedChangesMode::Separate;
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 320.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);

        let res = scm.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 220.0), 0.0, -100.0)),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(scm.scroll_top > 0.0);

        let _ = scm.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 220.0), 0.0, f32::NAN)),
            bounds,
        );
        assert!(scm.scroll_top.is_finite());
    }

    #[test]
    fn test_scm_ignores_right_and_middle_clicks() {
        let tmp = std::env::temp_dir().join(format!(
            "rc_scm_non_left_click_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut scm = ScmView::default();
        assert!(!scm.open_workspace_git(&tmp).unwrap());
        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);
        let init_rect = scm
            .target_rect(ScmClickTarget::InitializeRepositoryButton)
            .unwrap();
        let init_pt = Point::new(
            init_rect.min_x() + init_rect.width() * 0.5,
            init_rect.min_y() + init_rect.height() * 0.5,
        );
        for btn in [MouseButton::Right, MouseButton::Middle] {
            let res = scm.handle_event(&InputEvent::MouseDown(MouseEvent::new(init_pt, btn)), bounds);
            assert_eq!(res, EventResult::Ignored);
        }
        assert!(!scm.is_repo_active());
        assert!(!tmp.join(".git").exists());

        let backend = Arc::new(InMemoryGitBackend::new(ScmRepository::sample_repository()));
        scm.set_git_backend(backend);
        scm.set_commit_message("should not commit");
        let mut active_scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut active_scene);

        for target in [
            ScmClickTarget::DiscardItem(0),
            ScmClickTarget::StageItem(0),
            ScmClickTarget::CommitButton,
        ] {
            let rect = scm.target_rect(target).unwrap();
            let pt = Point::new(rect.min_x() + rect.width() * 0.5, rect.min_y() + rect.height() * 0.5);
            for btn in [MouseButton::Right, MouseButton::Middle] {
                let res = scm.handle_event(&InputEvent::MouseDown(MouseEvent::new(pt, btn)), bounds);
                assert_eq!(res, EventResult::Ignored);
            }
        }
        assert!(scm.pending_discard_confirm.is_none());
        assert!(scm.repo.commits.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_scm_git_ops_branches_tags_stash_remotes_and_commit_inspect() {
        if std::process::Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "rc_scm_git_ops_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .expect("git")
        };
        assert!(git(&["init"]).status.success());
        git(&["config", "user.name", "Tester"]);
        git(&["config", "user.email", "t@test.local"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&["config", "core.autocrlf", "false"]);

        std::fs::write(root.join("app.rs"), "line1\nline2\nline3\n").unwrap();
        assert!(git(&["add", "."]).status.success());
        assert!(git(&["commit", "-m", "initial"]).status.success());

        let mut scm = ScmView::default();
        assert!(scm.open_workspace_git(&root).unwrap());

        // Branch create & checkout
        scm.create_branch("feature/ui", true).unwrap();
        let branches = scm.list_branches().unwrap();
        assert!(branches.iter().any(|b| b.name == "feature/ui" && b.is_current));

        // Tag create & list
        scm.create_tag("v0.1.0", Some("first tag")).unwrap();
        let tags = scm.list_tags().unwrap();
        assert!(tags.iter().any(|t| t.name == "v0.1.0"));

        // Remote add & remove
        scm.add_remote("upstream", "https://example.invalid/repo.git")
            .unwrap();
        assert!(scm.remotes.iter().any(|r| r.name == "upstream"));
        scm.remove_remote("upstream").unwrap();
        assert!(!scm.remotes.iter().any(|r| r.name == "upstream"));

        // Modify file, stash push & pop
        std::fs::write(root.join("app.rs"), "line1_mod\nline2\nline3_mod\n").unwrap();
        scm.refresh_from_git().unwrap();
        assert!(!scm.repo.changes.is_empty());
        scm.stash_push(Some("wip stash"), false).unwrap();
        assert!(scm.repo.changes.is_empty());
        scm.stash_pop(0).unwrap();
        assert!(!scm.repo.changes.is_empty());

        // Inspect commit files for HEAD commit
        let head_hash = scm.repo.commits[0].hash.clone();
        let files = scm.inspect_commit(&head_hash);
        assert!(files.iter().any(|p| p.ends_with("app.rs")));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_scm_row_actions_show_only_on_hover_with_icons_and_strike_through_deletes() {
        let mut repo = ScmRepository::empty(PathBuf::from("/repo"));
        repo.current_branch.name = "main".to_string();
        repo.changes.push(GitStatusEntry {
            path: PathBuf::from("src/app.py"),
            status: GitStatusKind::Modified,
            is_staged: false,
        });
        repo.changes.push(GitStatusEntry {
            path: PathBuf::from("gone.rs"),
            status: GitStatusKind::Deleted,
            is_staged: false,
        });
        let mut scm = ScmView::new(repo);
        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 640.0);
        let font = FontMetrics::default_ui();
        let theme = WorkbenchThemeStyles::dark_default();
        let add = rustcode_platform::render::codicon("add").unwrap().to_string();
        let discard = rustcode_platform::render::codicon("discard").unwrap().to_string();
        let count = |scene: &Scene, glyph: &str| {
            scene.glyph_runs().iter().filter(|r| r.text == glyph).count()
        };

        let mut idle = Scene::new();
        scm.render(bounds, &theme, &font, &mut idle);
        // Only the title bar's Stage All "+" is drawn; no row shows its actions.
        assert_eq!(count(&idle, &add), 1);
        assert_eq!(count(&idle, &discard), 0);
        let deleted = idle
            .glyph_runs()
            .into_iter()
            .find(|r| r.text == "gone.rs")
            .expect("deleted row");
        assert!(deleted.strikethrough);
        // Each row has a file icon before its name.
        assert!(idle.glyph_runs().iter().any(|r| r.font_family == "seti"));

        let row = scm.target_rect(ScmClickTarget::RowChanges(0)).expect("row");
        scm.hover_pos = Some(Point::new(row.min_x() + 40.0, row.min_y() + 5.0));
        let mut hovered = Scene::new();
        scm.render(bounds, &theme, &font, &mut hovered);
        assert_eq!(count(&hovered, &add), 2);
        assert_eq!(count(&hovered, &discard), 1);
        assert!(hovered
            .quads()
            .iter()
            .any(|q| q.bounds == row && q.background == Some(theme.list_hover_bg)));

        // The "+" and the status letter share the row's vertical centre.
        let plus = hovered
            .glyph_runs()
            .into_iter()
            .rfind(|r| r.text == add)
            .cloned()
            .expect("row +");
        let letter = hovered
            .glyph_runs()
            .into_iter()
            .find(|r| r.text == "M" && r.origin.y >= row.min_y() - 1.0 && r.origin.y < row.max_y())
            .cloned()
            .expect("M letter");
        let centre = |r: &GlyphRun| r.origin.y + r.line_height.unwrap_or(0.0) * 0.5;
        assert!((centre(&plus) - centre(&letter)).abs() < 0.51);
        assert!((centre(&letter) - (row.min_y() + row.height() * 0.5)).abs() < 0.51);

        let tip = scm
            .hover_target_at(Point::new(row.min_x() + 40.0, row.min_y() + 5.0))
            .and_then(|t| t.tooltip)
            .expect("row tooltip");
        assert!(tip.contains("app.py") && tip.ends_with("Modified"));

        // The selected row keeps its actions after the pointer leaves.
        scm.selected_row = Some((ScmRowSection::Changes, PathBuf::from("src/app.py")));
        scm.hover_pos = None;
        let mut selected = Scene::new();
        scm.render(bounds, &theme, &font, &mut selected);
        assert_eq!(count(&selected, &add), 2);
        assert!(selected.quads().iter().any(|q| q.bounds == row
            && q.background == Some(theme.interactive.list_inactive_selection_bg)));
    }

    #[test]
    fn test_scm_hit_test_row_and_context_across_groups_scroll_and_tree_mode() {
        let mut repo = ScmRepository::empty(PathBuf::from("/repo"));
        repo.current_branch.name = "main".to_string();
        repo.staged.push(GitStatusEntry {
            path: PathBuf::from("src/staged.rs"),
            status: GitStatusKind::Modified,
            is_staged: true,
        });
        repo.changes.push(GitStatusEntry {
            path: PathBuf::from("src/conflict.rs"),
            status: GitStatusKind::Conflicted,
            is_staged: false,
        });
        repo.changes.push(GitStatusEntry {
            path: PathBuf::from("src/mod_a.rs"),
            status: GitStatusKind::Modified,
            is_staged: false,
        });
        repo.untracked.push(GitStatusEntry {
            path: PathBuf::from("new_file.rs"),
            status: GitStatusKind::Untracked,
            is_staged: false,
        });

        let mut scm = ScmView::new(repo);
        scm.untracked_mode = UntrackedChangesMode::Separate;
        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 640.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        scm.render(bounds, &theme, &font, &mut Scene::new());

        let center = |r: Rect| Point::new(r.min_x() + r.width() * 0.5, r.min_y() + r.height() * 0.5);

        // Staged row -> group "index", is_staged = true
        let staged_rect = scm
            .target_rect(ScmClickTarget::RowStaged(0))
            .expect("staged row rect");
        let staged_hit = scm.hit_test_row(staged_rect.min_y() + 4.0).expect("staged hit");
        assert_eq!(staged_hit.path, PathBuf::from("src/staged.rs"));
        assert_eq!(staged_hit.group, "index");
        assert!(staged_hit.is_staged);
        assert!(!staged_hit.is_untracked);

        // Right-clicking directly on an inline unstage button still resolves the row underneath
        let unstage_btn = scm
            .target_rect(ScmClickTarget::UnstageItem(0))
            .expect("unstage button rect");
        assert_eq!(scm.hit_test_row_at(center(unstage_btn)), Some(staged_hit));

        // Merge row -> group "merge"
        let merge_rect = scm
            .target_rect(ScmClickTarget::RowMerge(0))
            .expect("merge row rect");
        let merge_hit = scm.hit_test_row_at(center(merge_rect)).expect("merge hit");
        assert_eq!(merge_hit.path, PathBuf::from("src/conflict.rs"));
        assert_eq!(merge_hit.group, "merge");
        assert!(!merge_hit.is_staged);

        // Working tree row -> group "workingTree"
        let change_rect = scm
            .target_rect(ScmClickTarget::RowChanges(1))
            .expect("changes row rect");
        let change_hit = scm.hit_test_row_at(center(change_rect)).expect("change hit");
        assert_eq!(change_hit.path, PathBuf::from("src/mod_a.rs"));
        assert_eq!(change_hit.group, "workingTree");
        assert!(!change_hit.is_staged);
        assert!(!change_hit.is_untracked);

        // Untracked row -> group "untracked", is_untracked = true
        let untracked_rect = scm
            .target_rect(ScmClickTarget::RowUntracked(0))
            .expect("untracked row rect");
        let untracked_hit = scm
            .hit_test_row_at(center(untracked_rect))
            .expect("untracked hit");
        assert_eq!(untracked_hit.path, PathBuf::from("new_file.rs"));
        assert_eq!(untracked_hit.group, "untracked");
        assert!(!untracked_hit.is_staged);
        assert!(untracked_hit.is_untracked);

        // Group header hits resolve ScmContextHit::Group
        let staged_hdr = scm
            .target_rect(ScmClickTarget::ToggleStaged)
            .expect("staged header rect");
        assert_eq!(
            scm.hit_test_context_at(center(staged_hdr)),
            Some(ScmContextHit::Group { group: "index" })
        );
        let changes_hdr = scm
            .target_rect(ScmClickTarget::ToggleChanges)
            .expect("changes header rect");
        assert_eq!(
            scm.hit_test_context_at(center(changes_hdr)),
            Some(ScmContextHit::Group {
                group: "workingTree"
            })
        );
        let untracked_hdr = scm
            .target_rect(ScmClickTarget::ToggleUntracked)
            .expect("untracked header rect");
        assert_eq!(
            scm.hit_test_context_at(center(untracked_hdr)),
            Some(ScmContextHit::Group { group: "untracked" })
        );

        // Hitting a row clears commit_input_focused; hitting the commit box returns None
        scm.commit_input_focused = true;
        let commit_rect = scm
            .target_rect(ScmClickTarget::CommitInput)
            .expect("commit input rect");
        assert_eq!(scm.set_context_row_at(center(commit_rect)), None);
        assert!(scm.commit_input_focused);
        assert_eq!(scm.set_context_row_at(center(staged_rect)), Some("index"));
        assert!(!scm.commit_input_focused);

        // Tree mode directory hits resolve ScmContextHit::Folder with group
        scm.view_mode = ScmViewMode::Tree;
        scm.render(bounds, &theme, &font, &mut Scene::new());
        let staged_dir = scm
            .target_rect(ScmClickTarget::ToggleTreeDir("staged:src".to_string()))
            .expect("staged tree dir rect");
        assert_eq!(
            scm.hit_test_context_at(center(staged_dir)),
            Some(ScmContextHit::Folder {
                dir: PathBuf::from("src"),
                group: "index",
            })
        );
        let changes_dir = scm
            .target_rect(ScmClickTarget::ToggleTreeDir("changes:src".to_string()))
            .expect("changes tree dir rect");
        assert_eq!(
            scm.hit_test_context_at(center(changes_dir)),
            Some(ScmContextHit::Folder {
                dir: PathBuf::from("src"),
                group: "workingTree",
            })
        );

        // Scroll offset updates hit-test positions accurately
        scm.view_mode = ScmViewMode::List;
        for i in 0..20 {
            scm.repo.changes.push(GitStatusEntry {
                path: PathBuf::from(format!("extra_{i}.rs")),
                status: GitStatusKind::Modified,
                is_staged: false,
            });
        }
        let scroll_bounds = Rect::from_xywh(0.0, 0.0, 300.0, 500.0);
        scm.scroll_top = 0.0;
        scm.render(scroll_bounds, &theme, &font, &mut Scene::new());
        let before_rect = scm
            .target_rect(ScmClickTarget::RowChanges(1))
            .expect("row 1 before scroll");
        let probe_y = before_rect.min_y() + 4.0;
        assert_eq!(
            scm.hit_test_row(probe_y).expect("hit before scroll").path,
            PathBuf::from("src/mod_a.rs")
        );
        scm.scroll_top = 44.0;
        scm.render(scroll_bounds, &theme, &font, &mut Scene::new());
        let after_rect = scm
            .target_rect(ScmClickTarget::RowChanges(1))
            .expect("row 1 after scroll");
        assert!(after_rect.min_y() < before_rect.min_y());
        assert_eq!(
            scm.hit_test_row(after_rect.min_y() + 4.0)
                .expect("hit shifted row 1")
                .path,
            PathBuf::from("src/mod_a.rs")
        );
        assert_eq!(
            scm.hit_test_row(probe_y).expect("hit at fixed y after scroll").path,
            PathBuf::from("extra_1.rs")
        );
    }

    #[test]
    fn test_scm_context_commands_path_backed_and_git_operations() {
        let root = std::env::temp_dir().join("rc_scm_unit_repo");
        let mut repo = ScmRepository::empty(root.clone());
        repo.current_branch.name = "main".to_string();
        repo.set_file_diff("a.rs", "old a", "new a");
        repo.set_file_diff("b.rs", "old b", "new b");
        repo.staged.push(GitStatusEntry {
            path: PathBuf::from("a.rs"),
            status: GitStatusKind::Modified,
            is_staged: true,
        });
        repo.changes.push(GitStatusEntry {
            path: PathBuf::from("b.rs"),
            status: GitStatusKind::Modified,
            is_staged: false,
        });
        repo.changes.push(GitStatusEntry {
            path: PathBuf::from("src/c.rs"),
            status: GitStatusKind::Modified,
            is_staged: false,
        });
        repo.changes.push(GitStatusEntry {
            path: PathBuf::from("src2/other.rs"),
            status: GitStatusKind::Modified,
            is_staged: false,
        });
        repo.untracked.push(GitStatusEntry {
            path: PathBuf::from("u.rs"),
            status: GitStatusKind::Untracked,
            is_staged: false,
        });
        repo.untracked.push(GitStatusEntry {
            path: PathBuf::from("src/v.rs"),
            status: GitStatusKind::Untracked,
            is_staged: false,
        });

        let mut scm = ScmView::new(repo);

        // diff_info and open_change produce accurate titles & contents
        let (title, orig, modif) = scm.diff_info(Path::new("a.rs"), true).expect("staged diff");
        assert_eq!(title, "a.rs (Index)");
        assert_eq!(orig, "old a");
        assert_eq!(modif, "new a");
        assert!(scm.open_change(Path::new("b.rs"), Some(false)));
        assert!(matches!(
            scm.last_action.as_ref(),
            Some(ScmAction::OpenDiff { path, title, .. })
                if path.as_path() == Path::new("b.rs") && title == "b.rs (Working Tree)"
        ));

        // Path-backed context target survives row reordering before command execution
        scm.set_context_target(Some(ScmContextHit::Resource(ScmRowHit {
            path: PathBuf::from("b.rs"),
            group: "workingTree",
            is_staged: false,
            is_untracked: false,
        })));
        scm.repo.changes.insert(
            0,
            GitStatusEntry {
                path: PathBuf::from("z_inserted.rs"),
                status: GitStatusKind::Modified,
                is_staged: false,
            },
        );
        assert!(scm.run_context_command("git.stage"));
        assert!(
            scm.context_target().is_none(),
            "handled context command must consume context_target"
        );
        assert!(scm.repo.staged.iter().any(|e| e.path == Path::new("b.rs")));
        assert!(scm
            .repo
            .changes
            .iter()
            .any(|e| e.path == Path::new("z_inserted.rs")));

        // git.openFile returns false without clearing context_target so window.rs can open it
        scm.set_context_target(Some(ScmContextHit::Resource(ScmRowHit {
            path: PathBuf::from("b.rs"),
            group: "index",
            is_staged: true,
            is_untracked: false,
        })));
        assert!(!scm.run_context_command("git.openFile"));
        assert_eq!(scm.context_file_path(), Some(root.join("b.rs")));
        scm.clear_context_target();

        // Unstage via context command (only staged row)
        scm.set_context_target(Some(ScmContextHit::Resource(ScmRowHit {
            path: PathBuf::from("a.rs"),
            group: "index",
            is_staged: true,
            is_untracked: false,
        })));
        assert!(scm.run_context_command("git.unstage"));
        assert!(!scm.repo.staged.iter().any(|e| e.path == Path::new("a.rs")));
        assert!(scm.repo.changes.iter().any(|e| e.path == Path::new("a.rs")));

        // Single-file discard for untracked routes through confirmation with is_untracked = true
        scm.set_context_target(Some(ScmContextHit::Resource(ScmRowHit {
            path: PathBuf::from("u.rs"),
            group: "untracked",
            is_staged: false,
            is_untracked: true,
        })));
        assert!(scm.run_context_command("git.clean"));
        assert_eq!(
            scm.pending_discard_confirm,
            Some(PendingDiscardConfirm {
                path: PathBuf::from("u.rs"),
                is_untracked: true,
            })
        );
        assert_eq!(
            scm.confirm_pending_discard().unwrap(),
            Some(PathBuf::from("u.rs"))
        );
        assert!(!scm.repo.untracked.iter().any(|e| e.path == Path::new("u.rs")));

        // Group-scoped folder context command only stages entries in that group (not untracked)
        scm.set_context_target(Some(ScmContextHit::Folder {
            dir: PathBuf::from("src"),
            group: "workingTree",
        }));
        assert!(scm.run_context_command("git.stageAll"));
        assert!(scm.context_target().is_none());
        assert!(scm.repo.staged.iter().any(|e| e.path == Path::new("src/c.rs")));
        assert!(
            scm.repo.untracked.iter().any(|e| e.path == Path::new("src/v.rs")),
            "staging workingTree folder 'src' must not stage untracked files under 'src'"
        );
        assert!(!scm
            .repo
            .staged
            .iter()
            .any(|e| e.path == Path::new("src2/other.rs")));
        assert_eq!(scm.unstage_folder(Path::new("src")).unwrap(), 1);

        // Folder stage/unstage strictly respects directory boundaries (src != src2)
        assert_eq!(scm.stage_folder(Path::new("src")).unwrap(), 2);
        assert!(scm.repo.staged.iter().any(|e| e.path == Path::new("src/c.rs")));
        assert!(scm.repo.staged.iter().any(|e| e.path == Path::new("src/v.rs")));
        assert!(!scm
            .repo
            .staged
            .iter()
            .any(|e| e.path == Path::new("src2/other.rs")));
        assert_eq!(scm.unstage_folder(Path::new("src")).unwrap(), 2);

        // Group-scoped git.stageAll consumes target so a subsequent global git.stageAll stages all
        scm.set_context_target(Some(ScmContextHit::Group { group: "untracked" }));
        assert!(scm.run_context_command("git.stageAll"));
        assert!(scm.repo.untracked.is_empty());
        assert!(!scm.repo.changes.is_empty());
        assert!(scm.context_target().is_none());
        assert!(scm.run_context_command("git.stageAll"));
        assert!(scm.repo.changes.is_empty());
        assert!(scm.run_context_command("git.unstageAll"));
        assert!(scm.repo.staged.is_empty());

        // Absolute path normalization for stage_file / discard_file
        scm.stage_file(&root.join("a.rs")).unwrap();
        assert!(scm.repo.staged.iter().any(|e| e.path == Path::new("a.rs")));

        // discard_all_in_group("index") never discards staged files
        assert!(scm.discard_all_in_group("index").unwrap().is_empty());
        assert!(scm.repo.staged.iter().any(|e| e.path == Path::new("a.rs")));

        // discard_all clears remaining working-tree and untracked files
        let discarded = scm.discard_all().unwrap();
        assert!(!discarded.is_empty());
        assert!(scm.repo.changes.is_empty());
        assert!(scm.repo.untracked.is_empty());

        // commit(None) uses commit_message input box
        scm.commit_message = "commit from input box".to_string();
        let hash = scm.commit(None).unwrap();
        assert!(!hash.is_empty());
        assert!(scm.repo.staged.is_empty());
        assert!(scm.commit_message.is_empty());
    }

    #[test]
    fn scm_tracks_upstream_remote_read_only_state_for_real_and_in_memory_backends() {
        // 1. InMemoryGitBackend: fetch-only remote (empty push_url), `git://`, and non-`no_push`
        // sentinels.
        let mem_backend = Arc::new(InMemoryGitBackend::new(ScmRepository::sample_repository()));
        mem_backend.set_remotes(vec![GitRemote {
            name: "origin".to_string(),
            fetch_url: "https://example.invalid/repo.git".to_string(),
            push_url: String::new(),
        }]);
        mem_backend.set_ahead_behind(GitAheadBehind {
            ahead: 2,
            behind: 1,
            upstream: Some("origin/main".to_string()),
        });
        let mut scm_mem = ScmView::default();
        scm_mem.set_git_backend(mem_backend.clone());
        assert!(scm_mem.upstream_remote_read_only);
        assert!(scm_mem.is_upstream_remote_read_only());

        // Switching to a writable push URL flips read-only off on refresh.
        mem_backend.set_remotes(vec![GitRemote {
            name: "origin".to_string(),
            fetch_url: "https://example.invalid/repo.git".to_string(),
            push_url: "https://example.invalid/repo.git".to_string(),
        }]);
        scm_mem.refresh_from_git().unwrap();
        assert!(!scm_mem.upstream_remote_read_only);
        assert!(!scm_mem.is_upstream_remote_read_only());

        // `git://` and non-exact-`no_push` sentinels are NOT read-only (VS Code parity).
        for push_url in [
            "git://example.invalid/repo.git",
            "NO_PUSH",
            "no-push",
            "nopush",
            "disabled",
            "disable",
        ] {
            mem_backend.set_remotes(vec![GitRemote {
                name: "origin".to_string(),
                fetch_url: "git://example.invalid/repo.git".to_string(),
                push_url: push_url.to_string(),
            }]);
            scm_mem.refresh_from_git().unwrap();
            assert!(
                !scm_mem.upstream_remote_read_only,
                "expected push_url={push_url:?} to NOT be read-only"
            );
            assert!(!scm_mem.is_upstream_remote_read_only());
        }

        // Exact `"no_push"` sets read-only true, and clearing backend resets read-only state.
        mem_backend.set_remotes(vec![GitRemote {
            name: "origin".to_string(),
            fetch_url: "https://example.invalid/repo.git".to_string(),
            push_url: "no_push".to_string(),
        }]);
        scm_mem.refresh_from_git().unwrap();
        assert!(scm_mem.upstream_remote_read_only);
        scm_mem.clear_git_backend();
        assert!(!scm_mem.upstream_remote_read_only);

        // 2. Real git repository with `git remote set-url --push origin no_push`.
        if std::process::Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let bare = temp.path().join("origin.git");
        let work = temp.path().join("work");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        let run_git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&bare, &["init", "--bare", "-b", "main"]);
        run_git(&work, &["init", "-b", "main"]);
        run_git(&work, &["config", "user.name", "Tester"]);
        run_git(&work, &["config", "user.email", "t@test.local"]);
        run_git(&work, &["config", "commit.gpgsign", "false"]);

        let bare_url = bare.to_string_lossy().into_owned();
        run_git(&work, &["remote", "add", "origin", &bare_url]);
        std::fs::write(work.join("README.md"), "hi\n").unwrap();
        run_git(&work, &["add", "."]);
        run_git(&work, &["commit", "-m", "init"]);
        run_git(&work, &["push", "-u", "origin", "main"]);

        let mut scm = ScmView::default();
        assert!(scm.open_workspace_git(&work).unwrap());
        scm.refresh_graph_and_sync_status();
        assert!(!scm.upstream_remote_read_only);

        run_git(&work, &["remote", "set-url", "--push", "origin", "no_push"]);
        scm.refresh_graph_and_sync_status();
        assert!(scm.upstream_remote_read_only);
        assert!(scm.is_upstream_remote_read_only());

        // Restoring writable push URL via ScmView::set_remote_url clears read-only immediately.
        scm.set_remote_url("origin", &bare_url, true).unwrap();
        assert!(!scm.upstream_remote_read_only);
        assert!(!scm.is_upstream_remote_read_only());
    }
}
