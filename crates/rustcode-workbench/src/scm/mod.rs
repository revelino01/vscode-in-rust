//! Source Control Management (SCM) view for the primary sidebar.
//!
//! Renders VS Code-compatible empty states when no folder is open or when the open folder
//! is not a Git repository (with a working "Initialize Repository" action), and the full
//! active Git workflow (commit input, staging/unstaging, discard, diffing, merge conflicts,
//! and refresh) once a repository is active.

mod input;

use input::{wrap_text_lines, CommitInputKeyOutcome, CommitInputState};
use parking_lot::RwLock;
use rustcode_ext_host::scm::ExtSourceControlState;
use rustcode_platform::os_ux::ClipboardBackend;
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, render_ime_preedit, CursorShape, Edges,
    EventResult, FontMetrics, GlyphRun, InputEvent, MouseButton, Point, Quad, Rect, Scene, View,
    WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use rustcode_protocols::git::{
    GitBackend, GitCliBackend, GitError, GitStatusEntry, GitStatusKind, ScmRepository,
};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScmClickTarget {
    InitializeRepositoryButton,
    PublishToGitHubButton,
    OpenFolderButton,
    ReadDocsLink,
    RefreshButton,
    CommitButton,
    StageAllButton,
    UnstageAllButton,
    CommitInput,
    ToggleStaged,
    ToggleMergeChanges,
    ToggleChanges,
    ToggleUntracked,
    StageItem(usize),
    UnstageItem(usize),
    StageUntrackedItem(usize),
    DiscardItem(usize),
    RowMerge(usize),
    RowStaged(usize),
    RowChanges(usize),
    RowUntracked(usize),
    ExtActionButton(String),
    ExtResource(String, usize, usize),
}

pub struct ScmView {
    pub repo: ScmRepository,
    pub git_backend: Option<Arc<dyn GitBackend>>,
    pub ext_providers: Vec<ExtSourceControlState>,
    pub commit_message: String,
    pub commit_input_focused: bool,
    pub cursor_blink_visible: bool,
    pub staged_collapsed: bool,
    pub merge_collapsed: bool,
    pub changes_collapsed: bool,
    pub untracked_collapsed: bool,
    pub scroll_top: f32,
    pub last_action: Option<ScmAction>,
    pub status_message: Option<String>,
    pub localizer: Localizer,
    repo_state: ScmRepoState,
    workspace_root: Option<PathBuf>,
    git_binary: String,
    input_state: RwLock<CommitInputState>,
    click_targets: RwLock<Vec<(Rect, ScmClickTarget)>>,
    last_tree_rect: RwLock<Rect>,
    last_tree_content_height: RwLock<f32>,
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
            staged_collapsed: false,
            merge_collapsed: false,
            changes_collapsed: false,
            untracked_collapsed: false,
            scroll_top: 0.0,
            last_action: None,
            status_message: None,
            localizer: Localizer::default(),
            repo_state,
            workspace_root: None,
            git_binary: "git".to_string(),
            input_state: RwLock::new(CommitInputState::default()),
            click_targets: RwLock::new(Vec::new()),
            last_tree_rect: RwLock::new(Rect::zero()),
            last_tree_content_height: RwLock::new(0.0),
        }
    }

    pub fn repo_state(&self) -> &ScmRepoState {
        &self.repo_state
    }

    pub fn is_repo_active(&self) -> bool {
        matches!(self.repo_state, ScmRepoState::Repository)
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
            let prov_title = if badge_count > 0 {
                format!("{} ({})", provider.label.to_uppercase(), badge_count)
            } else {
                provider.label.to_uppercase()
            };
            render_section_header(scene, prov_hdr, false, &prov_title, theme, font);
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
                render_section_header(
                    scene,
                    g_hdr,
                    false,
                    &format!("{} ({})", group.label.to_uppercase(), group.resource_states.len()),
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
        self.status_message = None;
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
        self.scroll_top = 0.0;
        self.status_message = None;
    }

    /// Transition back to the uninitialized state for the current workspace (e.g. if `.git` was removed).
    pub fn mark_not_a_git_repo(&mut self, workspace_root: Option<PathBuf>) {
        self.git_backend = None;
        self.commit_input_focused = false;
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

    /// Returns the IME caret rectangle in window coordinates when the commit message box is focused.
    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !self.is_repo_active()
            || !self.commit_input_focused
            || !bounds.is_finite_positive()
            || !font.is_finite()
        {
            return None;
        }
        let header_h = 36.0;
        let input_padding = 10.0;
        let input_w = (bounds.width() - input_padding * 2.0).max(0.0);
        let input_h = 32.0;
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
        let scroll_x = input.compute_scroll_x(&self.commit_message, font, text_size, inner_w);
        let cursor_w = font.text_width_sized(&self.commit_message[..cursor], text_size);
        let caret_x = (input_rect.min_x() + 8.0 + cursor_w - scroll_x)
            .clamp(input_rect.min_x() + 4.0, (input_rect.max_x() - 4.0).max(input_rect.min_x() + 4.0));
        Some(Rect::from_xywh(
            caret_x,
            input_rect.min_y() + 6.0,
            2.0,
            font.line_height.min(input_h - 8.0).max(12.0),
        ))
    }

    pub fn open_workspace_git(&mut self, workspace_root: &Path) -> Result<bool, GitError> {
        let root_buf = workspace_root.to_path_buf();
        self.workspace_root = Some(root_buf.clone());
        self.scroll_top = 0.0;
        match GitCliBackend::discover_with_git_binary(workspace_root, &self.git_binary) {
            Ok(Some(backend)) => {
                self.git_backend = Some(Arc::new(backend));
                self.repo_state = ScmRepoState::Repository;
                self.status_message = None;
                self.refresh_from_git()?;
                Ok(true)
            }
            Ok(None) => {
                self.git_backend = None;
                self.repo = ScmRepository::empty(workspace_root);
                self.repo_state = ScmRepoState::NotAGitRepository(root_buf);
                self.commit_input_focused = false;
                self.status_message = None;
                Ok(false)
            }
            Err(err) => {
                self.git_backend = None;
                self.repo = ScmRepository::empty(workspace_root);
                self.repo_state = ScmRepoState::NotAGitRepository(root_buf);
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
                    self.repo = refreshed;
                    self.repo_state = ScmRepoState::Repository;
                    Ok(())
                }
                Err(GitError::NotAGitRepository(_)) => {
                    self.mark_not_a_git_repo(None);
                    Ok(())
                }
                Err(err) => Err(err),
            }
        } else if let ScmRepoState::NotAGitRepository(root) = self.repo_state.clone() {
            // Re-check if a Git repository was created externally (e.g. via terminal `git init`).
            match GitCliBackend::discover_with_git_binary(&root, &self.git_binary) {
                Ok(Some(backend)) => {
                    self.git_backend = Some(Arc::new(backend));
                    self.repo_state = ScmRepoState::Repository;
                    self.status_message = None;
                    let mut refreshed = ScmRepository::empty(
                        self.git_backend.as_ref().unwrap().root(),
                    );
                    refreshed.refresh_from_backend(self.git_backend.as_ref().unwrap().as_ref())?;
                    self.repo = refreshed;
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

    pub fn stage_file(&mut self, path: &Path) -> Result<(), GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            backend.stage(path)?;
            self.refresh_from_git()?;
        } else {
            self.repo.stage_file(path);
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::StageFile(path.to_path_buf()));
        Ok(())
    }

    pub fn unstage_file(&mut self, path: &Path) -> Result<(), GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            backend.unstage(path)?;
            self.refresh_from_git()?;
        } else {
            self.repo.unstage_file(path);
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::UnstageFile(path.to_path_buf()));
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

    pub fn discard_file(&mut self, path: &Path) -> Result<(), GitError> {
        if !self.is_repo_active() {
            return Err(GitError::NotAGitRepository(self.repo.root.clone()));
        }
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            backend.discard(path)?;
            self.refresh_from_git()?;
        } else {
            self.repo.discard_file(path);
        }
        self.status_message = None;
        self.last_action = Some(ScmAction::DiscardChanges(path.to_path_buf()));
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
        if !self.is_repo_active() {
            let err = "No Git repository open".to_string();
            self.status_message = Some(err.clone());
            self.last_action = Some(ScmAction::OperationError {
                message: err.clone(),
            });
            return Err(err);
        }
        let msg = message.trim().to_string();
        if msg.is_empty() {
            let err = "Cannot commit empty message".to_string();
            self.status_message = Some(err.clone());
            self.commit_input_focused = true;
            self.last_action = Some(ScmAction::OperationError {
                message: err.clone(),
            });
            return Err(err);
        }
        if let Some(backend) = self.git_backend.as_ref().cloned() {
            match backend.commit(&msg) {
                Ok(commit) => {
                    self.commit_message.clear();
                    self.input_state.write().reset_after_commit();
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
        self.commit_with_message(&msg)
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

        // 1. Sidebar Background & Border
        scene.push_quad(
            Quad::new(bounds)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.sidebar_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );

        // 2. Header (height 36.0)
        let header_h = 36.0;
        let header_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h);
        scene.push_quad(
            Quad::new(header_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let is_active = self.is_repo_active();
        let title_text = if is_active {
            match self.branch_name() {
                Some(branch) => self
                    .localizer
                    .localize("scm.titleBranch", "SOURCE CONTROL: {0}", &[branch]),
                None => self.localizer.t("scm.title", "SOURCE CONTROL"),
            }
        } else {
            self.localizer.t("scm.title", "SOURCE CONTROL")
        };

        let title_right_reserve = if is_active { 76.0 } else { 16.0 };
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
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
        }

        // Empty / Uninitialized states: render extension SCM providers if present, otherwise empty state.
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

        // Header Actions (active repo only): Refresh, Stage All [+], Unstage All [-]
        let btn_y = bounds.min_y() + ((header_h - 20.0) * 0.5).max(0.0);
        let icon_size = (font.font_size * 0.95).max(12.0);
        let btn_refresh = Rect::from_xywh(bounds.max_x() - 68.0, btn_y, 20.0, 20.0);
        targets.push((btn_refresh, ScmClickTarget::RefreshButton));
        push_centered_icon(scene, "$(refresh)", btn_refresh, theme.sidebar_header_fg, font, icon_size);

        let btn_stage_all = Rect::from_xywh(bounds.max_x() - 46.0, btn_y, 20.0, 20.0);
        targets.push((btn_stage_all, ScmClickTarget::StageAllButton));
        push_centered_icon(scene, "$(add)", btn_stage_all, theme.sidebar_header_fg, font, icon_size);

        let btn_unstage_all = Rect::from_xywh(bounds.max_x() - 24.0, btn_y, 20.0, 20.0);
        targets.push((btn_unstage_all, ScmClickTarget::UnstageAllButton));
        push_centered_icon(scene, "$(remove)", btn_unstage_all, theme.sidebar_header_fg, font, icon_size);

        let mut cur_y = bounds.min_y() + header_h + 8.0;

        // 3. Commit Input Box
        let input_padding = 10.0;
        let input_w = (bounds.width() - input_padding * 2.0).max(0.0);
        let input_h = 32.0;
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
            input_rect.min_y() + 2.0,
            (input_w - 16.0).max(0.0),
            (input_h - 4.0).max(0.0),
        );
        if inner_rect.is_finite_positive() {
            scene.push_clip(inner_rect);
            let text_size = font.font_size * 0.9;
            let text_y = input_rect.min_y() + ((input_h - font.line_height) * 0.5).max(0.0);
            let input_guard = self.input_state.read();
            let has_ime = input_guard
                .ime_composition
                .as_ref()
                .is_some_and(|c| !c.text.is_empty());

            if self.commit_message.is_empty() && !has_ime {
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

                // Selection highlight
                if self.commit_input_focused {
                    if let Some((sel_start, sel_end)) = input_guard.selection_range(&self.commit_message) {
                        let start_x = text_origin_x
                            + font.text_width_sized(&self.commit_message[..sel_start], text_size);
                        let end_x = text_origin_x
                            + font.text_width_sized(&self.commit_message[..sel_end], text_size);
                        let sel_w = (end_x - start_x).max(0.0);
                        if sel_w > 0.0 {
                            scene.push_quad(
                                Quad::new(Rect::from_xywh(
                                    start_x,
                                    input_rect.min_y() + 5.0,
                                    sel_w,
                                    font.line_height.min(input_h - 8.0),
                                ))
                                .with_background(theme.editor_selection),
                            );
                        }
                    }
                }

                if let Some(comp) = input_guard
                    .ime_composition
                    .as_ref()
                    .filter(|c| !c.text.is_empty())
                {
                    let cursor = input_guard.effective_cursor(&self.commit_message);
                    let before = &self.commit_message[..cursor];
                    let after = &self.commit_message[cursor..];
                    let mut x = text_origin_x;
                    if !before.is_empty() {
                        let bw = font.text_width_sized(before, text_size);
                        scene.push_text(
                            GlyphRun::new(
                                before.to_string(),
                                Point::new(x, text_y),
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
                        text_y,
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
                                Point::new(x, text_y),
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
                            self.commit_message.clone(),
                            Point::new(text_origin_x, text_y),
                            inner_rect,
                            theme.widgets.input_fg,
                            text_size,
                        )
                        .with_font_metrics(font),
                    );
                    if self.commit_input_focused && self.cursor_blink_visible {
                        let cursor = input_guard.effective_cursor(&self.commit_message);
                        let cursor_x = text_origin_x
                            + font.text_width_sized(&self.commit_message[..cursor], text_size);
                        scene.push_quad(
                            Quad::new(Rect::from_xywh(
                                cursor_x,
                                input_rect.min_y() + 6.0,
                                1.5,
                                font.line_height.min(input_h - 10.0),
                            ))
                            .with_background(theme.editor_cursor),
                        );
                    }
                }
            }
            scene.pop_clip();
        }

        cur_y += input_h + 8.0;

        // 4. Commit Button
        let commit_btn_h = 28.0;
        let commit_btn_rect = Rect::from_xywh(bounds.min_x() + input_padding, cur_y, input_w, commit_btn_h);
        targets.push((commit_btn_rect, ScmClickTarget::CommitButton));
        push_action_button(
            scene,
            commit_btn_rect,
            "$(check) Commit",
            theme.widgets.button_bg,
            theme.chrome.button_border,
            theme.chrome.button_fg,
            font,
        );

        cur_y += commit_btn_h + 8.0;

        // Status message (commit error or success hash) — word-wrapped so long errors remain readable
        if let Some(status) = &self.status_message {
            let status_color = if status.starts_with("Committed:") {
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

        // 5. Scrollable Changes Tree Region
        let tree_top = cur_y;
        let tree_h = (bounds.max_y() - tree_top).max(0.0);
        let tree_rect = Rect::from_xywh(bounds.min_x(), tree_top, bounds.width(), tree_h);
        *self.last_tree_rect.write() = tree_rect;

        // Partition changes into conflicted ("MERGE CHANGES") and regular changes ("CHANGES")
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

            // 5a. MERGE CHANGES
            if !merge_indices.is_empty() {
                let hdr_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
                push_tree_target(&mut targets, hdr_rect, ScmClickTarget::ToggleMergeChanges);
                render_section_header(
                    scene,
                    hdr_rect,
                    self.merge_collapsed,
                    &format!("MERGE CHANGES ({})", merge_indices.len()),
                    theme,
                    font,
                );
                y += section_h;

                if !self.merge_collapsed {
                    for &idx in &merge_indices {
                        let entry = &self.repo.changes[idx];
                        let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                        if row_rect.max_y() >= tree_rect.min_y() && row_rect.min_y() <= tree_rect.max_y() {
                            push_tree_target(&mut targets, row_rect, ScmClickTarget::RowMerge(idx));
                            let btn_stage = Rect::from_xywh(bounds.max_x() - 24.0, y + 2.0, 18.0, 18.0);
                            push_tree_target(&mut targets, btn_stage, ScmClickTarget::StageItem(idx));
                            push_centered_icon(
                                scene,
                                "$(add)",
                                btn_stage,
                                theme.sidebar_header_fg,
                                font,
                                font.font_size * 0.85,
                            );
                            Self::render_file_row(row_rect, entry, 1, theme, font, scene);
                        }
                        y += row_h;
                    }
                }
                y += 6.0;
            }

            // 5b. STAGED CHANGES
            let staged_hdr_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
            push_tree_target(&mut targets, staged_hdr_rect, ScmClickTarget::ToggleStaged);
            render_section_header(
                scene,
                staged_hdr_rect,
                self.staged_collapsed,
                &format!("STAGED CHANGES ({})", self.repo.staged.len()),
                theme,
                font,
            );
            y += section_h;

            if !self.staged_collapsed {
                for (idx, entry) in self.repo.staged.iter().enumerate() {
                    let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                    if row_rect.max_y() >= tree_rect.min_y() && row_rect.min_y() <= tree_rect.max_y() {
                        push_tree_target(&mut targets, row_rect, ScmClickTarget::RowStaged(idx));
                        let btn_unstage = Rect::from_xywh(bounds.max_x() - 24.0, y + 2.0, 18.0, 18.0);
                        push_tree_target(&mut targets, btn_unstage, ScmClickTarget::UnstageItem(idx));
                        push_centered_icon(
                            scene,
                            "$(remove)",
                            btn_unstage,
                            theme.sidebar_header_fg,
                            font,
                            font.font_size * 0.85,
                        );
                        Self::render_file_row(row_rect, entry, 1, theme, font, scene);
                    }
                    y += row_h;
                }
            }
            y += 6.0;

            // 6. CHANGES
            let changes_hdr_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
            push_tree_target(&mut targets, changes_hdr_rect, ScmClickTarget::ToggleChanges);
            render_section_header(
                scene,
                changes_hdr_rect,
                self.changes_collapsed,
                &format!("CHANGES ({})", regular_indices.len()),
                theme,
                font,
            );
            y += section_h;

            if !self.changes_collapsed {
                for &idx in &regular_indices {
                    let entry = &self.repo.changes[idx];
                    let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                    if row_rect.max_y() >= tree_rect.min_y() && row_rect.min_y() <= tree_rect.max_y() {
                        push_tree_target(&mut targets, row_rect, ScmClickTarget::RowChanges(idx));
                        let btn_stage = Rect::from_xywh(bounds.max_x() - 44.0, y + 2.0, 18.0, 18.0);
                        push_tree_target(&mut targets, btn_stage, ScmClickTarget::StageItem(idx));
                        push_centered_icon(
                            scene,
                            "$(add)",
                            btn_stage,
                            theme.sidebar_header_fg,
                            font,
                            font.font_size * 0.85,
                        );

                        let btn_discard = Rect::from_xywh(bounds.max_x() - 24.0, y + 2.0, 18.0, 18.0);
                        push_tree_target(&mut targets, btn_discard, ScmClickTarget::DiscardItem(idx));
                        push_centered_icon(
                            scene,
                            "$(discard)",
                            btn_discard,
                            theme.sidebar_header_fg,
                            font,
                            font.font_size * 0.85,
                        );
                        Self::render_file_row(row_rect, entry, 2, theme, font, scene);
                    }
                    y += row_h;
                }
            }
            y += 6.0;

            // 7. UNTRACKED
            let untracked_hdr_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), section_h);
            push_tree_target(&mut targets, untracked_hdr_rect, ScmClickTarget::ToggleUntracked);
            render_section_header(
                scene,
                untracked_hdr_rect,
                self.untracked_collapsed,
                &format!("UNTRACKED ({})", self.repo.untracked.len()),
                theme,
                font,
            );
            y += section_h;

            if !self.untracked_collapsed {
                for (idx, entry) in self.repo.untracked.iter().enumerate() {
                    let row_rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), row_h);
                    if row_rect.max_y() >= tree_rect.min_y() && row_rect.min_y() <= tree_rect.max_y() {
                        push_tree_target(&mut targets, row_rect, ScmClickTarget::RowUntracked(idx));
                        let btn_stage = Rect::from_xywh(bounds.max_x() - 24.0, y + 2.0, 18.0, 18.0);
                        push_tree_target(&mut targets, btn_stage, ScmClickTarget::StageUntrackedItem(idx));
                        push_centered_icon(
                            scene,
                            "$(add)",
                            btn_stage,
                            theme.sidebar_header_fg,
                            font,
                            font.font_size * 0.85,
                        );
                        Self::render_file_row(row_rect, entry, 1, theme, font, scene);
                    }
                    y += row_h;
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
                let _ = self.render_ext_providers(
                    tree_rect,
                    y,
                    theme,
                    font,
                    scene,
                    &mut targets,
                );
            }

            // Thin scrollbar thumb when tree overflows
            if max_scroll > 0.0 && tree_h > 20.0 {
                let thumb_h = ((tree_h / total_content_h) * tree_h).clamp(24.0, tree_h);
                let thumb_y = tree_top + (effective_scroll / max_scroll) * (tree_h - thumb_h);
                scene.push_quad(
                    Quad::new(Rect::from_xywh(bounds.max_x() - 5.0, thumb_y, 4.0, thumb_h))
                        .with_background(theme.widgets.scrollbar_slider)
                        .with_corner_radius(2.0),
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
                // Check targets in reverse so small action buttons on rows have priority over the row itself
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
                                    let msg = err.to_string();
                                    self.status_message = Some(msg.clone());
                                    self.last_action =
                                        Some(ScmAction::OperationError { message: msg });
                                } else {
                                    self.status_message = None;
                                    self.last_action = Some(ScmAction::Refresh);
                                }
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
                            ScmClickTarget::StageAllButton => {
                                if let Err(err) = self.stage_all() {
                                    let msg = err.to_string();
                                    self.status_message = Some(msg.clone());
                                    self.last_action =
                                        Some(ScmAction::OperationError { message: msg });
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::UnstageAllButton => {
                                if let Err(err) = self.unstage_all() {
                                    let msg = err.to_string();
                                    self.status_message = Some(msg.clone());
                                    self.last_action =
                                        Some(ScmAction::OperationError { message: msg });
                                }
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
                            ScmClickTarget::StageItem(idx) => {
                                if let Some(entry) = self.repo.changes.get(idx).cloned() {
                                    if let Err(err) = self.stage_file(&entry.path) {
                                        let msg = err.to_string();
                                        self.status_message = Some(msg.clone());
                                        self.last_action =
                                            Some(ScmAction::OperationError { message: msg });
                                    }
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::UnstageItem(idx) => {
                                if let Some(entry) = self.repo.staged.get(idx).cloned() {
                                    if let Err(err) = self.unstage_file(&entry.path) {
                                        let msg = err.to_string();
                                        self.status_message = Some(msg.clone());
                                        self.last_action =
                                            Some(ScmAction::OperationError { message: msg });
                                    }
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::StageUntrackedItem(idx) => {
                                if let Some(entry) = self.repo.untracked.get(idx).cloned() {
                                    if let Err(err) = self.stage_file(&entry.path) {
                                        let msg = err.to_string();
                                        self.status_message = Some(msg.clone());
                                        self.last_action =
                                            Some(ScmAction::OperationError { message: msg });
                                    }
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::DiscardItem(idx) => {
                                if let Some(entry) = self.repo.changes.get(idx).cloned() {
                                    if let Err(err) = self.discard_file(&entry.path) {
                                        let msg = err.to_string();
                                        self.status_message = Some(msg.clone());
                                        self.last_action =
                                            Some(ScmAction::OperationError { message: msg });
                                    }
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::RowMerge(idx) => {
                                self.commit_input_focused = false;
                                if let Some(entry) = self.repo.changes.get(idx).cloned() {
                                    self.last_action =
                                        Some(ScmAction::OpenMergeEditor(entry.path));
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::RowStaged(idx) => {
                                self.commit_input_focused = false;
                                if let Some(entry) = self.repo.staged.get(idx).cloned() {
                                    self.open_diff_for_entry(&entry);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::RowChanges(idx) => {
                                self.commit_input_focused = false;
                                if let Some(entry) = self.repo.changes.get(idx).cloned() {
                                    self.open_diff_for_entry(&entry);
                                }
                                return EventResult::Consumed;
                            }
                            ScmClickTarget::RowUntracked(idx) => {
                                self.commit_input_focused = false;
                                if let Some(entry) = self.repo.untracked.get(idx).cloned() {
                                    self.open_diff_for_entry(&entry);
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
                                      color: rustcode_platform::render::Rgba,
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
                // Explanatory copy matching VS Code's uninitialized Git repository view
                push_wrapped_paragraph(
                    scene,
                    "The folder currently open doesn't have a Git repository. You can initialize a repository which will enable source control features powered by Git.",
                    theme.sidebar_fg,
                    &mut cur_y,
                );
                cur_y += 12.0;

                // Prominent "Initialize Repository" primary button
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

                // Error feedback if git init failed or git is not installed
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

                // Secondary docs guidance
                push_docs_paragraph(
                    scene,
                    targets,
                    "To learn more about how to use Git and source control in RustCode",
                    "read our docs.",
                    &mut cur_y,
                );
                cur_y += 12.0;

                // Publish to GitHub guidance + button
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
        if merge_count > 0 {
            h += section_h + if self.merge_collapsed { 0.0 } else { merge_count as f32 * row_h } + 6.0;
        }
        h += section_h + if self.staged_collapsed { 0.0 } else { self.repo.staged.len() as f32 * row_h } + 6.0;
        h += section_h + if self.changes_collapsed { 0.0 } else { regular_count as f32 * row_h } + 6.0;
        h += section_h + if self.untracked_collapsed { 0.0 } else { self.repo.untracked.len() as f32 * row_h };
        if self.repo.staged.is_empty()
            && self.repo.changes.is_empty()
            && self.repo.untracked.is_empty()
        {
            h += 10.0 + font.line_height;
        }
        h + 12.0
    }

    fn render_file_row(
        row_rect: Rect,
        entry: &GitStatusEntry,
        action_button_count: usize,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let file_name = entry
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| entry.path.to_string_lossy().to_string());

        let dir_path = entry
            .path
            .parent()
            .and_then(|p| p.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("");

        let right_actions_w = match action_button_count {
            0 => 8.0,
            1 => 28.0,
            _ => 48.0,
        };
        let badge_x = row_rect.max_x() - right_actions_w - 16.0;
        let text_x = row_rect.min_x() + 20.0;
        let max_text_right = (badge_x - 6.0).max(text_x);

        let file_size = font.font_size * 0.85;
        let file_w = font.text_width_sized(&file_name, file_size);
        let avail_file_w = (max_text_right - text_x).max(0.0);

        if avail_file_w > 0.0 {
            scene.push_text(
                GlyphRun::new(
                    file_name,
                    Point::new(text_x, row_rect.min_y() + 3.0),
                    Rect::from_xywh(
                        text_x,
                        row_rect.min_y() + 3.0,
                        file_w.min(avail_file_w),
                        font.line_height.min(row_rect.height()),
                    ),
                    theme.editor_foreground,
                    file_size,
                )
                .with_font_metrics(font),
            );
        }

        // Directory hint (clamped before badge)
        if !dir_path.is_empty() {
            let dir_x = text_x + file_w + 6.0;
            let avail_dir_w = (max_text_right - dir_x).max(0.0);
            if avail_dir_w > 8.0 {
                let dir_size = font.font_size * 0.75;
                let dir_w = font.text_width_sized(dir_path, dir_size);
                scene.push_text(
                    GlyphRun::new(
                        dir_path.to_string(),
                        Point::new(dir_x, row_rect.min_y() + 3.0),
                        Rect::from_xywh(
                            dir_x,
                            row_rect.min_y() + 3.0,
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

        // Status badge: M / A / D / U / R / C (using theme `gitDecoration.*` tokens)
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
        scene.push_text(
            GlyphRun::new(
                badge.to_string(),
                Point::new(badge_x, row_rect.min_y() + 3.0),
                Rect::from_xywh(
                    badge_x,
                    row_rect.min_y() + 3.0,
                    16.0,
                    font.line_height.min(row_rect.height()),
                ),
                badge_color,
                font.font_size * 0.85,
            )
            .with_font_metrics(font),
        );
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
            // Working tree change: compare Index (:0:) falling back to HEAD vs disk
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

    fn open_diff_for_entry(&mut self, entry: &GitStatusEntry) {
        let (orig, modif) = self.file_diff_contents(entry);

        let file_name = entry
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "diff".to_string());
        let title = if entry.is_staged {
            format!("{} (Index)", file_name)
        } else if entry.status == GitStatusKind::Untracked {
            format!("{} (Untracked)", file_name)
        } else {
            format!("{} (Working Tree)", file_name)
        };

        self.last_action = Some(ScmAction::OpenDiff {
            path: entry.path.clone(),
            title,
            original: orig,
            modified: modif,
        });
    }
}

fn push_action_button(
    scene: &mut Scene,
    rect: Rect,
    label: &str,
    bg: rustcode_platform::render::Rgba,
    border: rustcode_platform::render::Rgba,
    fg: rustcode_platform::render::Rgba,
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
    color: rustcode_platform::render::Rgba,
    font: &FontMetrics,
    font_size: f32,
) {
    let w = measure_label_width(icon_label, font, font_size);
    let x = rect.min_x() + ((rect.width() - w) * 0.5).max(0.0);
    let y = rect.min_y() + ((rect.height() - font_size) * 0.5).max(0.0);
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

fn render_section_header(
    scene: &mut Scene,
    rect: Rect,
    collapsed: bool,
    title: &str,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    scene.push_quad(Quad::new(rect).with_background(theme.chrome.side_section_bg));
    let chevron = if collapsed {
        "$(chevron-right)"
    } else {
        "$(chevron-down)"
    };
    let full = format!("{chevron} {title}");
    let size = font.font_size * 0.8;
    let text_y = rect.min_y() + ((rect.height() - font.line_height) * 0.5).max(0.0);
    let _ = push_label_glyph_runs(
        scene,
        &full,
        Point::new(rect.min_x() + 6.0, text_y),
        Rect::from_xywh(
            rect.min_x() + 6.0,
            rect.min_y(),
            (rect.width() - 12.0).max(0.0),
            rect.height(),
        ),
        font,
        size,
        theme.sidebar_header_fg,
        true,
        false,
        false,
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
        scm.handle_event(&InputEvent::MouseDown(MouseEvent::new(pt, MouseButton::Left)), bounds)
    }

    #[test]
    fn test_scm_view_default_is_empty_no_sample_data() {
        let scm = ScmView::default();
        assert!(scm.git_backend.is_none());
        assert_eq!(scm.repo_state(), &ScmRepoState::NoFolder);
        assert!(!scm.is_repo_active());
        assert!(scm.branch_name().is_none());
        assert_eq!(scm.change_count(), 0);
        assert!(scm.repo.staged.is_empty());
        assert!(scm.repo.changes.is_empty());
        assert!(scm.repo.untracked.is_empty());
        assert!(scm.repo.commits.is_empty());

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("SOURCE CONTROL"));
        assert!(scene.contains_text("Open Folder"));
        assert!(!scene.contains_text("Message (Ctrl+Enter to commit)"));
        assert!(!scene.contains_text("STAGED CHANGES"));
        assert!(!scene.contains_text("UNTRACKED"));
        assert!(scm.target_rect(ScmClickTarget::CommitButton).is_none());
        assert!(scm.target_rect(ScmClickTarget::StageAllButton).is_none());
        assert!(scm.target_rect(ScmClickTarget::UnstageAllButton).is_none());
    }

    #[test]
    fn test_scm_view_commit_and_staging_actions() {
        let mut scm = ScmView::default();
        let backend = Arc::new(InMemoryGitBackend::new(ScmRepository::sample_repository()));
        scm.set_git_backend(backend);
        assert!(scm.is_repo_active());
        assert_eq!(scm.branch_name(), Some("main"));
        assert_eq!(scm.repo.staged.len(), 1);
        assert_eq!(scm.repo.changes.len(), 1);
        assert_eq!(scm.repo.untracked.len(), 1);
        assert_eq!(scm.change_count(), 3);

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.quads().is_empty());
        assert!(scene.contains_text("SOURCE CONTROL: main"));
        assert!(scene.contains_text("Commit"));
        assert!(scene.contains_text("STAGED CHANGES (1)"));

        // Focus and type commit message including Space and Shift
        scm.commit_input_focused = true;
        let key_f = InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('f'), Modifiers::none()));
        scm.handle_event(&key_f, bounds);
        let key_space = InputEvent::KeyDown(KeyEvent::new(KeyCode::Space, Modifiers::none()));
        scm.handle_event(&key_space, bounds);
        let key_cap = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Char('a'),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ));
        scm.handle_event(&key_cap, bounds);
        assert_eq!(scm.commit_message, "f A");

        // Type full message and press Ctrl+Enter
        scm.commit_message = "feat: initial commit".to_string();
        let enter_key = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::Enter,
            Modifiers {
                ctrl: true,
                ..Default::default()
            },
        ));
        let res = scm.handle_event(&enter_key, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert!(scm.commit_message.is_empty());
        assert!(scm.repo.staged.is_empty());
        assert_eq!(scm.repo.commits.len(), 1);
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

        // Click commit input to focus
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::CommitInput),
            EventResult::Consumed
        );
        assert!(scm.commit_input_focused);

        // Paste text with trailing newline via Ctrl+V
        clipboard.write_text("feat: initial\nmessage\n").unwrap();
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        assert_eq!(
            scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('v'), ctrl)), bounds),
            EventResult::Consumed
        );
        assert_eq!(scm.commit_message, "feat: initial message");

        // Ctrl+A selects all, Ctrl+C copies
        assert_eq!(
            scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('a'), ctrl)), bounds),
            EventResult::Consumed
        );
        assert_eq!(scm.commit_selection_range(), Some((0, scm.commit_message.len())));
        clipboard.write_text("other").unwrap();
        assert_eq!(
            scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('c'), ctrl)), bounds),
            EventResult::Consumed
        );
        assert_eq!(clipboard.read_text().unwrap(), "feat: initial message");

        // Ctrl+X cuts selection to clipboard and empties input
        assert_eq!(
            scm.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('x'), ctrl)), bounds),
            EventResult::Consumed
        );
        assert_eq!(scm.commit_message, "");
        assert_eq!(clipboard.read_text().unwrap(), "feat: initial message");

        // IME commit inserts Unicode text
        assert_eq!(
            scm.handle_event(&InputEvent::ImeCommit("fix: 日本語".to_string()), bounds),
            EventResult::Consumed
        );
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
    fn test_scm_uninitialized_folder_initialize_and_full_lifecycle() {
        let tmp = std::env::temp_dir().join(format!(
            "rc_scm_init_flow_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("README.md"), "# Hello\n").unwrap();
        std::fs::write(tmp.join("src").join("main.rs"), "fn main() {}\n").unwrap();

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Open non-git folder: must show empty-repo UI and hide commit/stage controls
        let mut scm = ScmView::default();
        assert!(!scm.open_workspace_git(&tmp).unwrap());
        assert_eq!(scm.repo_state(), &ScmRepoState::NotAGitRepository(tmp.clone()));
        assert!(!scm.is_repo_active());
        assert!(scm.branch_name().is_none());
        assert_eq!(scm.change_count(), 0);

        let mut uninit_scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut uninit_scene);
        assert!(uninit_scene.contains_text("Initialize Repository"));
        assert!(uninit_scene.contains_text("Publish to GitHub"));
        assert!(uninit_scene.contains_text("read our docs."));
        let uninit_all_text = uninit_scene.all_text().replace('\n', " ");
        assert!(uninit_all_text.contains(
            "The folder currently open doesn't have a Git repository. You can initialize a repository which will enable source control features powered by Git."
        ));
        assert!(!uninit_scene.contains_text("Message (Ctrl+Enter to commit)"));
        assert!(!uninit_scene.contains_text("STAGED CHANGES"));
        assert!(!uninit_scene.contains_text("UNTRACKED"));
        assert!(scm.target_rect(ScmClickTarget::CommitButton).is_none());
        assert!(scm.target_rect(ScmClickTarget::StageAllButton).is_none());
        assert!(scm.target_rect(ScmClickTarget::UnstageAllButton).is_none());
        assert!(scm.target_rect(ScmClickTarget::InitializeRepositoryButton).is_some());

        // 2. Click "Initialize Repository" -> runs `git init` and transitions to active repo
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::InitializeRepositoryButton),
            EventResult::Consumed
        );
        assert!(scm.is_repo_active());
        assert!(tmp.join(".git").exists());
        assert_eq!(scm.last_action, Some(ScmAction::InitializeRepository));
        assert!(scm.branch_name().is_some());
        // Both root README.md and nested src/main.rs must be detected as individual untracked files
        assert_eq!(scm.repo.untracked.len(), 2);
        assert_eq!(scm.change_count(), 2);

        // Configure repo-local git author so commit succeeds regardless of host git config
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

        // 3. Render active SCM view -> now shows commit input, Commit button, and UNTRACKED (2)
        let mut active_scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut active_scene);
        assert!(active_scene.contains_text("Message (Ctrl+Enter to commit)"));
        assert!(active_scene.contains_text("Commit"));
        assert!(active_scene.contains_text("UNTRACKED (2)"));
        assert!(!active_scene.contains_text("Initialize Repository"));

        // 4. Click stage on first untracked file, then unstage it on unborn HEAD
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::StageUntrackedItem(0)),
            EventResult::Consumed
        );
        assert_eq!(scm.repo.staged.len(), 1);
        assert_eq!(scm.repo.untracked.len(), 1);

        let mut staged_scene = Scene::new();
        scm.render(bounds, &theme, &font, &mut staged_scene);
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::UnstageItem(0)),
            EventResult::Consumed
        );
        assert!(scm.repo.staged.is_empty());
        assert_eq!(scm.repo.untracked.len(), 2);

        // 5. Stage all via header button, click Commit with empty message -> error feedback
        let mut s2 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s2);
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::StageAllButton),
            EventResult::Consumed
        );
        assert_eq!(scm.repo.staged.len(), 2);
        assert!(scm.repo.untracked.is_empty());

        let mut s3 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s3);
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::CommitButton),
            EventResult::Consumed
        );
        assert_eq!(
            scm.status_message.as_deref(),
            Some("Cannot commit empty message")
        );

        // 6. Type commit message and commit via Commit button
        scm.set_commit_message("Initial commit");
        let mut s4 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s4);
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::CommitButton),
            EventResult::Consumed
        );
        assert!(scm.commit_message.is_empty());
        assert_eq!(scm.change_count(), 0);
        assert_eq!(scm.repo.commits.len(), 1);
        assert_eq!(scm.repo.commits[0].message, "Initial commit");

        // 7. Modify tracked file, click row to open diff, then discard changes
        std::fs::write(tmp.join("README.md"), "# Hello Updated\n").unwrap();
        scm.refresh_from_git().unwrap();
        assert_eq!(scm.repo.changes.len(), 1);

        let mut s5 = Scene::new();
        scm.render(bounds, &theme, &font, &mut s5);
        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::RowChanges(0)),
            EventResult::Consumed
        );
        match &scm.last_action {
            Some(ScmAction::OpenDiff {
                original, modified, ..
            }) => {
                assert_eq!(original, "# Hello\n");
                assert_eq!(modified, "# Hello Updated\n");
            }
            other => panic!("expected OpenDiff, got {:?}", other),
        }

        assert_eq!(
            click_rect_center(&mut scm, bounds, ScmClickTarget::DiscardItem(0)),
            EventResult::Consumed
        );
        assert_eq!(scm.change_count(), 0);
        assert_eq!(std::fs::read_to_string(tmp.join("README.md")).unwrap(), "# Hello\n");

        let _ = std::fs::remove_dir_all(&tmp);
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
        assert!(scm
            .status_message
            .as_deref()
            .is_some_and(|m| m.contains("git executable not found")));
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

        // NaN delta must not poison scroll_top
        let _ = scm.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 220.0), 0.0, f32::NAN)),
            bounds,
        );
        assert!(scm.scroll_top.is_finite());
    }

    #[test]
    fn test_scm_view_git_cli_backend_real_repo() {
        let tmp =
            std::env::temp_dir().join(format!("rc_scm_cli_{}", uuid::Uuid::new_v4().simple()));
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

        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.name", "RustCode Test"]);
        run_git(&["config", "user.email", "test@rustcode.local"]);
        run_git(&["config", "commit.gpgsign", "false"]);
        run_git(&["config", "core.autocrlf", "false"]);

        let tracked = tmp.join("hello.txt");
        std::fs::write(&tracked, "v1\n").unwrap();
        run_git(&["add", "hello.txt"]);
        run_git(&["commit", "-m", "initial"]);

        std::fs::write(&tracked, "v2\n").unwrap();
        std::fs::write(tmp.join("notes.txt"), "untracked\n").unwrap();

        let mut scm = ScmView::default();
        assert!(scm.open_workspace_git(&tmp).unwrap());
        assert_eq!(scm.branch_name(), Some("main"));
        assert_eq!(scm.repo.changes.len(), 1);
        assert_eq!(scm.repo.untracked.len(), 1);

        let diff = scm.diff_for_file(Path::new("hello.txt"), false).unwrap();
        assert!(diff.contains("-v1"));
        assert!(diff.contains("+v2"));

        scm.stage_file(Path::new("hello.txt")).unwrap();
        assert_eq!(scm.repo.staged.len(), 1);
        assert!(scm.repo.changes.is_empty());

        // Modify file again while staged -> staged diff must show HEAD vs Index (v1 vs v2),
        // working tree diff must show Index vs Disk (v2 vs v3)
        std::fs::write(&tracked, "v3\n").unwrap();
        scm.refresh_from_git().unwrap();
        assert_eq!(scm.repo.staged.len(), 1);
        assert_eq!(scm.repo.changes.len(), 1);
        let staged_entry = scm.repo.staged[0].clone();
        scm.open_diff_for_entry(&staged_entry);
        match &scm.last_action {
            Some(ScmAction::OpenDiff {
                title,
                original,
                modified,
                ..
            }) => {
                assert_eq!(title, "hello.txt (Index)");
                assert_eq!(original, "v1\n");
                assert_eq!(modified, "v2\n");
            }
            other => panic!("expected staged OpenDiff, got {:?}", other),
        }
        let change_entry = scm.repo.changes[0].clone();
        scm.open_diff_for_entry(&change_entry);
        match &scm.last_action {
            Some(ScmAction::OpenDiff {
                title,
                original,
                modified,
                ..
            }) => {
                assert_eq!(title, "hello.txt (Working Tree)");
                assert_eq!(original, "v2\n");
                assert_eq!(modified, "v3\n");
            }
            other => panic!("expected working tree OpenDiff, got {:?}", other),
        }

        scm.unstage_file(Path::new("hello.txt")).unwrap();
        assert!(scm.repo.staged.is_empty());
        assert_eq!(scm.repo.changes.len(), 1);

        scm.stage_all().unwrap();
        assert_eq!(scm.repo.staged.len(), 2);
        let commit_hash = scm
            .commit_with_message("feat: update and add notes")
            .unwrap();
        assert!(!commit_hash.is_empty());
        assert!(scm.repo.staged.is_empty());
        assert!(scm.repo.changes.is_empty());
        assert!(scm.repo.untracked.is_empty());
        assert_eq!(scm.repo.commits.len(), 2);

        let _ = std::fs::remove_dir_all(&tmp);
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

        // 1. Non-git folder: right/middle-click on Initialize Repository must NOT init git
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
        assert!(scm.last_action.is_none());

        // 2. Active repo: right/middle-click on Discard, Stage, and Commit must NOT trigger actions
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
        assert_eq!(scm.repo.changes.len(), 1);
        assert_eq!(scm.repo.staged.len(), 1);
        assert!(scm.repo.commits.is_empty());
        assert!(scm.last_action.is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
