//! Git SCM repository model, `GitBackend` trait, `InMemoryGitBackend`, real `GitCliBackend`,
//! unified diff/patch builder, and full Git workflow operations.

pub mod ops;
pub mod patch;

pub use ops::{
    clone_repo, clone_repo_with_git_binary, discover_repos, is_read_only_push_url,
    parse_ahead_behind, parse_git_clone_progress_line, parse_git_commit_graph,
    parse_git_remotes, parse_git_submodules, parse_git_worktrees, resolve_upstream_remote,
    GitAheadBehind, GitAskPassCredentials, GitAskPassGuard, GitCloneOptions, GitCloneProgress,
    GitCommitOptions, GitFetchOptions, GitGraphCommit, GitMergeOptions, GitPullOptions,
    GitPushOptions, GitRebaseOptions, GitRemote, GitResetMode, GitSubmoduleEntry,
    GitSubmoduleStatus, GitWorktreeEntry,
};
pub use patch::{
    apply_selected_line_changes, build_selected_lines_patch, build_single_hunk_patch,
    extract_gutter_changes, parse_unified_diff, GitDiffFile, GitDiffHunk, GitDiffLine,
    GitDiffLineKind, GitGutterChange, GitGutterChangeKind,
};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitStatusKind {
    Untracked,
    Modified,
    Added,
    Deleted,
    Renamed,
    Conflicted,
}

impl GitStatusKind {
    pub fn badge_str(&self) -> &'static str {
        match self {
            Self::Untracked => "U",
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
            Self::Conflicted => "C",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitStatusEntry {
    pub path: PathBuf,
    pub status: GitStatusKind,
    pub is_staged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub upstream: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitBranchEntry {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub commit_oid: Option<String>,
    pub subject: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitTagEntry {
    pub name: String,
    pub target_oid: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitStashEntry {
    pub index: usize,
    pub selector: String,
    pub branch: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlameLine {
    pub line: usize,
    pub commit_hash: String,
    pub author: String,
    pub author_time: u64,
    pub summary: String,
    pub is_uncommitted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitInfo {
    pub hash: String,
    pub author: String,
    pub message: String,
    pub timestamp: u64,
}

/// Formats a UNIX epoch timestamp (seconds) into a human-friendly relative time string.
pub fn format_relative_time(timestamp_secs: u64, now_secs: u64) -> String {
    if timestamp_secs == 0 || now_secs <= timestamp_secs {
        return "just now".to_string();
    }
    let diff = now_secs - timestamp_secs;
    if diff < 60 {
        "just now".to_string()
    } else if diff < 3600 {
        let mins = diff / 60;
        if mins == 1 {
            "1 minute ago".to_string()
        } else {
            format!("{} minutes ago", mins)
        }
    } else if diff < 86_400 {
        let hours = diff / 3600;
        if hours == 1 {
            "1 hour ago".to_string()
        } else {
            format!("{} hours ago", hours)
        }
    } else if diff < 2_592_000 {
        let days = diff / 86_400;
        if days == 1 {
            "1 day ago".to_string()
        } else {
            format!("{} days ago", days)
        }
    } else if diff < 31_536_000 {
        let months = diff / 2_592_000;
        if months == 1 {
            "1 month ago".to_string()
        } else {
            format!("{} months ago", months)
        }
    } else {
        let years = diff / 31_536_000;
        if years == 1 {
            "1 year ago".to_string()
        } else {
            format!("{} years ago", years)
        }
    }
}

/// Formats a UNIX epoch timestamp (seconds) relative to current system time.
pub fn format_relative_time_now(timestamp_secs: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(timestamp_secs);
    format_relative_time(timestamp_secs, now)
}

/// Snapshot returned by `GitBackend::status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitStatusSnapshot {
    pub branch: BranchInfo,
    pub head_oid: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: Vec<GitStatusEntry>,
    pub changes: Vec<GitStatusEntry>,
    pub untracked: Vec<GitStatusEntry>,
}

/// Errors produced by `GitBackend` operations.
#[derive(Debug, Error)]
pub enum GitError {
    #[error("git executable not found in PATH")]
    GitNotFound,
    #[error("not a git repository: {0}")]
    NotAGitRepository(PathBuf),
    #[error("cannot commit with empty commit message")]
    EmptyCommitMessage,
    #[error("no changes staged to commit")]
    NothingToCommit,
    #[error("Git user.name and user.email are not configured. Run `git config --global user.name \"Your Name\"` and `git config --global user.email \"you@example.com\"`.")]
    MissingAuthorIdentity,
    #[error("git command `{command}` failed (exit {code:?}): {stderr}")]
    CommandFailed {
        command: String,
        code: Option<i32>,
        stderr: String,
    },
    #[error("failed to parse git output: {0}")]
    ParseError(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Backend abstraction for Git SCM operations (real `git` CLI or deterministic in-memory mock).
pub trait GitBackend: Send + Sync {
    fn root(&self) -> &Path;
    /// `true` when every query costs real time, so callers must not run them in bulk.
    fn is_slow(&self) -> bool {
        false
    }
    fn is_git_repo(&self) -> bool;
    fn status(&self) -> Result<GitStatusSnapshot, GitError>;
    fn current_branch(&self) -> Result<BranchInfo, GitError>;
    fn diff(&self, path: &Path, staged: bool) -> Result<String, GitError>;
    fn show_head(&self, path: &Path) -> Result<Option<String>, GitError>;
    fn stage(&self, path: &Path) -> Result<(), GitError>;
    fn unstage(&self, path: &Path) -> Result<(), GitError>;
    fn stage_all(&self) -> Result<(), GitError>;
    fn unstage_all(&self) -> Result<(), GitError>;
    fn discard(&self, path: &Path) -> Result<(), GitError>;
    fn commit(&self, message: &str) -> Result<CommitInfo, GitError>;
    fn log(&self, limit: usize) -> Result<Vec<CommitInfo>, GitError>;
    fn list_branches(&self) -> Result<Vec<GitBranchEntry>, GitError>;
    fn checkout(&self, target: &str) -> Result<(), GitError>;
    fn create_branch(&self, name: &str, checkout: bool) -> Result<(), GitError>;
    fn delete_branch(&self, name: &str, force: bool) -> Result<(), GitError>;
    fn list_tags(&self) -> Result<Vec<GitTagEntry>, GitError>;
    fn create_tag(&self, name: &str, message: Option<&str>) -> Result<(), GitError>;
    fn delete_tag(&self, name: &str) -> Result<(), GitError>;
    fn stash_list(&self) -> Result<Vec<GitStashEntry>, GitError>;
    fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<(), GitError>;
    fn stash_apply(&self, index: usize) -> Result<(), GitError>;
    fn stash_pop(&self, index: usize) -> Result<(), GitError>;
    fn stash_drop(&self, index: usize) -> Result<(), GitError>;
    fn blame(&self, path: &Path) -> Result<Vec<BlameLine>, GitError>;
    fn file_history(&self, path: &Path, limit: usize) -> Result<Vec<CommitInfo>, GitError>;
    fn show_stage(&self, path: &Path, stage: u8) -> Result<Option<String>, GitError>;
    fn show_at_revision(&self, rev: &str, path: &Path) -> Result<Option<String>, GitError>;

    // --- Extended M6.3 Git Workflow Operations (defaulted for backwards compatibility) ---

    fn list_remotes(&self) -> Result<Vec<GitRemote>, GitError> {
        Ok(Vec::new())
    }
    /// Returns the configured remote name for `branch` (e.g. from
    /// `git config branch.<branch>.pushRemote` or `branch.<branch>.remote`).
    fn branch_remote(&self, _branch: &str) -> Result<Option<String>, GitError> {
        Ok(None)
    }
    fn add_remote(&self, _name: &str, _url: &str) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git remote add".to_string(),
            code: Some(1),
            stderr: "remote operations not supported by this backend".to_string(),
        })
    }
    fn remove_remote(&self, _name: &str) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git remote remove".to_string(),
            code: Some(1),
            stderr: "remote operations not supported by this backend".to_string(),
        })
    }
    fn set_remote_url(&self, _name: &str, _url: &str, _push: bool) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git remote set-url".to_string(),
            code: Some(1),
            stderr: "remote operations not supported by this backend".to_string(),
        })
    }
    fn push(&self, _opts: &GitPushOptions) -> Result<String, GitError> {
        Err(GitError::CommandFailed {
            command: "git push".to_string(),
            code: Some(1),
            stderr: "push not supported by this backend".to_string(),
        })
    }
    fn pull(&self, _opts: &GitPullOptions) -> Result<String, GitError> {
        Err(GitError::CommandFailed {
            command: "git pull".to_string(),
            code: Some(1),
            stderr: "pull not supported by this backend".to_string(),
        })
    }
    fn fetch(&self, _opts: &GitFetchOptions) -> Result<String, GitError> {
        Err(GitError::CommandFailed {
            command: "git fetch".to_string(),
            code: Some(1),
            stderr: "fetch not supported by this backend".to_string(),
        })
    }
    fn sync(
        &self,
        rebase: bool,
        askpass: Option<&GitAskPassCredentials>,
    ) -> Result<(), GitError> {
        self.pull(&GitPullOptions {
            rebase,
            askpass: askpass.cloned(),
            ..Default::default()
        })?;
        self.push(&GitPushOptions {
            askpass: askpass.cloned(),
            ..Default::default()
        })?;
        Ok(())
    }
    fn publish(
        &self,
        remote: Option<&str>,
        branch: Option<&str>,
        askpass: Option<&GitAskPassCredentials>,
    ) -> Result<String, GitError> {
        let br = match branch {
            Some(b) => b.to_string(),
            None => self.current_branch()?.name,
        };
        self.push(&GitPushOptions {
            remote: Some(remote.unwrap_or("origin").to_string()),
            branch: Some(br),
            set_upstream: true,
            askpass: askpass.cloned(),
            ..Default::default()
        })
    }
    fn commit_with_options(
        &self,
        message: &str,
        _options: &GitCommitOptions,
    ) -> Result<CommitInfo, GitError> {
        self.commit(message)
    }
    fn undo_last_commit(&self) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git reset --soft HEAD~1".to_string(),
            code: Some(1),
            stderr: "undo_last_commit not supported by this backend".to_string(),
        })
    }
    fn merge(&self, _branch: &str, _opts: &GitMergeOptions) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git merge".to_string(),
            code: Some(1),
            stderr: "merge not supported by this backend".to_string(),
        })
    }
    fn merge_abort(&self) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git merge --abort".to_string(),
            code: Some(1),
            stderr: "merge --abort not supported by this backend".to_string(),
        })
    }
    fn merge_continue(&self) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git merge --continue".to_string(),
            code: Some(1),
            stderr: "merge --continue not supported by this backend".to_string(),
        })
    }
    fn rebase(&self, _upstream: &str, _opts: &GitRebaseOptions) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git rebase".to_string(),
            code: Some(1),
            stderr: "rebase not supported by this backend".to_string(),
        })
    }
    fn rebase_abort(&self) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git rebase --abort".to_string(),
            code: Some(1),
            stderr: "rebase --abort not supported by this backend".to_string(),
        })
    }
    fn rebase_continue(&self) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git rebase --continue".to_string(),
            code: Some(1),
            stderr: "rebase --continue not supported by this backend".to_string(),
        })
    }
    fn rebase_skip(&self) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git rebase --skip".to_string(),
            code: Some(1),
            stderr: "rebase --skip not supported by this backend".to_string(),
        })
    }
    fn cherry_pick(&self, _commit: &str) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git cherry-pick".to_string(),
            code: Some(1),
            stderr: "cherry-pick not supported by this backend".to_string(),
        })
    }
    fn cherry_pick_abort(&self) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git cherry-pick --abort".to_string(),
            code: Some(1),
            stderr: "cherry-pick --abort not supported by this backend".to_string(),
        })
    }
    fn cherry_pick_continue(&self) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git cherry-pick --continue".to_string(),
            code: Some(1),
            stderr: "cherry-pick --continue not supported by this backend".to_string(),
        })
    }
    fn revert(&self, _commit: &str, _no_commit: bool) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git revert".to_string(),
            code: Some(1),
            stderr: "revert not supported by this backend".to_string(),
        })
    }
    fn reset(&self, _target: &str, _mode: GitResetMode) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git reset".to_string(),
            code: Some(1),
            stderr: "reset not supported by this backend".to_string(),
        })
    }
    fn bisect_start(&self, _bad: Option<&str>, _good: &[&str]) -> Result<String, GitError> {
        Err(GitError::CommandFailed {
            command: "git bisect start".to_string(),
            code: Some(1),
            stderr: "bisect not supported by this backend".to_string(),
        })
    }
    fn bisect_good(&self, _rev: Option<&str>) -> Result<String, GitError> {
        Err(GitError::CommandFailed {
            command: "git bisect good".to_string(),
            code: Some(1),
            stderr: "bisect not supported by this backend".to_string(),
        })
    }
    fn bisect_bad(&self, _rev: Option<&str>) -> Result<String, GitError> {
        Err(GitError::CommandFailed {
            command: "git bisect bad".to_string(),
            code: Some(1),
            stderr: "bisect not supported by this backend".to_string(),
        })
    }
    fn bisect_reset(&self) -> Result<String, GitError> {
        Err(GitError::CommandFailed {
            command: "git bisect reset".to_string(),
            code: Some(1),
            stderr: "bisect not supported by this backend".to_string(),
        })
    }
    fn bisect_log(&self) -> Result<String, GitError> {
        Err(GitError::CommandFailed {
            command: "git bisect log".to_string(),
            code: Some(1),
            stderr: "bisect not supported by this backend".to_string(),
        })
    }
    fn diff_hunks(&self, path: &Path, staged: bool) -> Result<Vec<GitDiffHunk>, GitError> {
        let raw = self.diff(path, staged)?;
        Ok(parse_unified_diff(&raw)
            .into_iter()
            .next()
            .map(|f| f.hunks)
            .unwrap_or_default())
    }
    fn gutter_diff(&self, path: &Path) -> Result<Vec<GitGutterChange>, GitError> {
        let raw = self.diff(path, false)?;
        Ok(extract_gutter_changes(&raw))
    }
    fn stage_hunk(&self, _path: &Path, _hunk_index: usize) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "stage_hunk".to_string(),
            code: Some(1),
            stderr: "stage_hunk not supported by this backend".to_string(),
        })
    }
    fn unstage_hunk(&self, _path: &Path, _hunk_index: usize) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "unstage_hunk".to_string(),
            code: Some(1),
            stderr: "unstage_hunk not supported by this backend".to_string(),
        })
    }
    fn stage_lines(&self, _path: &Path, _selected_lines: &[usize]) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "stage_lines".to_string(),
            code: Some(1),
            stderr: "stage_lines not supported by this backend".to_string(),
        })
    }
    fn stage_buffer_ranges(
        &self,
        _path: &Path,
        _buffer_text: &str,
        _selected_ranges: &[(usize, usize)],
    ) -> Result<bool, GitError> {
        Err(GitError::CommandFailed {
            command: "stage_buffer_ranges".to_string(),
            code: Some(1),
            stderr: "stage_buffer_ranges not supported by this backend".to_string(),
        })
    }
    fn unstage_lines(&self, _path: &Path, _selected_lines: &[usize]) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "unstage_lines".to_string(),
            code: Some(1),
            stderr: "unstage_lines not supported by this backend".to_string(),
        })
    }
    fn discard_tracked(&self, path: &Path) -> Result<(), GitError> {
        self.discard(path)
    }
    fn discard_untracked(&self, _path: &Path) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "discard_untracked".to_string(),
            code: Some(1),
            stderr: "discard_untracked not supported by this backend".to_string(),
        })
    }
    fn list_submodules(&self) -> Result<Vec<GitSubmoduleEntry>, GitError> {
        Ok(Vec::new())
    }
    fn submodule_update(&self, _init: bool, _recursive: bool) -> Result<(), GitError> {
        Ok(())
    }
    fn list_worktrees(&self) -> Result<Vec<GitWorktreeEntry>, GitError> {
        Ok(Vec::new())
    }
    fn add_worktree(
        &self,
        _path: &Path,
        _branch_or_ref: &str,
        _create_branch: bool,
    ) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git worktree add".to_string(),
            code: Some(1),
            stderr: "worktrees not supported by this backend".to_string(),
        })
    }
    fn remove_worktree(&self, _path: &Path, _force: bool) -> Result<(), GitError> {
        Err(GitError::CommandFailed {
            command: "git worktree remove".to_string(),
            code: Some(1),
            stderr: "worktrees not supported by this backend".to_string(),
        })
    }
    fn ahead_behind(
        &self,
        _local_rev: Option<&str>,
        _remote_rev: Option<&str>,
    ) -> Result<GitAheadBehind, GitError> {
        Ok(GitAheadBehind::default())
    }
    fn incoming_commits(&self, _limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        Ok(Vec::new())
    }
    fn outgoing_commits(&self, _limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        Ok(Vec::new())
    }
    fn commit_graph(
        &self,
        _limit: usize,
        _all_refs: bool,
    ) -> Result<Vec<GitGraphCommit>, GitError> {
        Ok(Vec::new())
    }
}

/// SCM repository tracking working tree, staged index, branches, and commit operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScmRepository {
    pub root: PathBuf,
    pub current_branch: BranchInfo,
    pub staged: Vec<GitStatusEntry>,
    pub changes: Vec<GitStatusEntry>,
    pub untracked: Vec<GitStatusEntry>,
    pub commits: Vec<CommitInfo>,
    pub file_contents: HashMap<PathBuf, (String, String)>, // (HEAD content, working tree content)
}

impl Default for ScmRepository {
    fn default() -> Self {
        Self::new(PathBuf::from("."))
    }
}

impl ScmRepository {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            current_branch: BranchInfo {
                name: "main".to_string(),
                is_current: true,
                upstream: Some("origin/main".to_string()),
            },
            staged: Vec::new(),
            changes: Vec::new(),
            untracked: Vec::new(),
            commits: Vec::new(),
            file_contents: HashMap::new(),
        }
    }

    /// Creates an empty SCM repository model with no fabricated branch/upstream or sample entries.
    pub fn empty(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            current_branch: BranchInfo {
                name: String::new(),
                is_current: true,
                upstream: None,
            },
            staged: Vec::new(),
            changes: Vec::new(),
            untracked: Vec::new(),
            commits: Vec::new(),
            file_contents: HashMap::new(),
        }
    }

    /// Loads live repository state from disk using `GitCliBackend`.
    pub fn from_git_cli(root: impl AsRef<Path>) -> Result<Self, GitError> {
        let backend = GitCliBackend::new(root.as_ref());
        Self::from_backend(&backend)
    }

    /// Loads repository state from any `GitBackend` implementation.
    pub fn from_backend(backend: &dyn GitBackend) -> Result<Self, GitError> {
        let mut repo = Self::empty(backend.root());
        repo.refresh_from_backend(backend)?;
        Ok(repo)
    }

    /// Refreshes this repository snapshot in-place from a `GitBackend`.
    pub fn refresh_from_backend(&mut self, backend: &dyn GitBackend) -> Result<(), GitError> {
        let snap = backend.status()?;
        self.current_branch = snap.branch;
        self.staged = snap.staged;
        self.changes = snap.changes;
        self.untracked = snap.untracked;
        self.commits = backend.log(20)?;
        self.file_contents.clear();

        const MAX_PRELOAD_FILES: usize = 100;
        const MAX_PRELOAD_BYTES: u64 = 512 * 1024;
        let mut seen = std::collections::HashSet::new();
        // Slow backends load a file's contents when its diff is opened.
        let preload_limit = if backend.is_slow() { 0 } else { MAX_PRELOAD_FILES };
        for entry in self.staged.iter().chain(self.changes.iter()) {
            if seen.len() >= preload_limit {
                break;
            }
            if !seen.insert(entry.path.clone()) {
                continue;
            }
            let head_content = backend.show_head(&entry.path)?.unwrap_or_default();
            let full_path = backend.root().join(&entry.path);
            let work_content = match std::fs::metadata(&full_path) {
                Ok(meta) if meta.is_file() && meta.len() <= MAX_PRELOAD_BYTES => {
                    std::fs::read_to_string(&full_path).unwrap_or_default()
                }
                _ => String::new(),
            };
            self.file_contents
                .insert(entry.path.clone(), (head_content, work_content));
        }

        Ok(())
    }

    pub fn set_file_diff(&mut self, path: impl AsRef<Path>, original: &str, modified: &str) {
        let p = path.as_ref().to_path_buf();
        self.file_contents.insert(p, (original.to_string(), modified.to_string()));
    }

    pub fn get_file_diff(&self, path: impl AsRef<Path>) -> Option<(&str, &str)> {
        self.file_contents
            .get(path.as_ref())
            .map(|(o, m)| (o.as_str(), m.as_str()))
    }

    pub fn stage_file(&mut self, path: impl AsRef<Path>) -> bool {
        let p = path.as_ref();

        // Check if in changes
        if let Some(pos) = self.changes.iter().position(|e| e.path == p) {
            let mut entry = self.changes.remove(pos);
            entry.is_staged = true;
            self.staged.retain(|e| e.path != p);
            self.staged.push(entry);
            return true;
        }

        // Check if in untracked
        if let Some(pos) = self.untracked.iter().position(|e| e.path == p) {
            let mut entry = self.untracked.remove(pos);
            entry.is_staged = true;
            entry.status = GitStatusKind::Added;
            self.staged.retain(|e| e.path != p);
            self.staged.push(entry);
            return true;
        }

        false
    }

    pub fn unstage_file(&mut self, path: impl AsRef<Path>) -> bool {
        let p = path.as_ref();
        if let Some(pos) = self.staged.iter().position(|e| e.path == p) {
            let mut entry = self.staged.remove(pos);
            entry.is_staged = false;
            if entry.status == GitStatusKind::Added {
                entry.status = GitStatusKind::Untracked;
                self.untracked.retain(|e| e.path != p);
                self.untracked.push(entry);
            } else {
                self.changes.retain(|e| e.path != p);
                self.changes.push(entry);
            }
            return true;
        }
        false
    }

    pub fn stage_all(&mut self) {
        let all_changes = std::mem::take(&mut self.changes);
        for mut c in all_changes {
            c.is_staged = true;
            self.staged.push(c);
        }

        let all_untracked = std::mem::take(&mut self.untracked);
        for mut u in all_untracked {
            u.is_staged = true;
            u.status = GitStatusKind::Added;
            self.staged.push(u);
        }
    }

    pub fn unstage_all(&mut self) {
        let all_staged = std::mem::take(&mut self.staged);
        for mut s in all_staged {
            s.is_staged = false;
            if s.status == GitStatusKind::Added {
                s.status = GitStatusKind::Untracked;
                self.untracked.push(s);
            } else {
                self.changes.push(s);
            }
        }
    }

    pub fn discard_file(&mut self, path: impl AsRef<Path>) -> bool {
        let p = path.as_ref();
        if let Some(pos) = self.changes.iter().position(|e| e.path == p) {
            self.changes.remove(pos);
            // Revert modified content back to original if present
            if let Some((orig, modif)) = self.file_contents.get_mut(p) {
                *modif = orig.clone();
            }
            return true;
        }
        false
    }

    pub fn commit(&mut self, message: &str) -> Result<CommitInfo, String> {
        let trimmed = message.trim();
        if trimmed.is_empty() {
            return Err("Cannot commit with empty commit message".to_string());
        }

        if self.staged.is_empty() {
            return Err("No changes staged to commit".to_string());
        }

        // Generate synthetic commit hash for in-memory tracker
        let hash = format!("{:07x}", self.commits.len() + 1);
        let commit = CommitInfo {
            hash: hash.clone(),
            author: "RustCode Developer <dev@rustcode.local>".to_string(),
            message: trimmed.to_string(),
            timestamp: 1700000000 + self.commits.len() as u64 * 60,
        };

        // Update original contents to match committed state for staged files
        for entry in &self.staged {
            if let Some((orig, modif)) = self.file_contents.get_mut(&entry.path) {
                *orig = modif.clone();
            }
        }

        self.staged.clear();
        self.commits.push(commit.clone());
        Ok(commit)
    }

    /// Sample repository with pre-configured staged, changed, and untracked files for tests/previews.
    pub fn sample_repository() -> Self {
        let mut repo = Self::new(PathBuf::from("/workspace/sample-project"));

        let file_rs = PathBuf::from("src/main.rs");
        repo.changes.push(GitStatusEntry {
            path: file_rs.clone(),
            status: GitStatusKind::Modified,
            is_staged: false,
        });
        repo.set_file_diff(
            &file_rs,
            "fn main() {\n    println!(\"Hello\");\n}\n",
            "fn main() {\n    let name = \"RustCode\";\n    println!(\"Hello, {}\", name);\n}\n",
        );

        let cargo_toml = PathBuf::from("Cargo.toml");
        repo.staged.push(GitStatusEntry {
            path: cargo_toml.clone(),
            status: GitStatusKind::Modified,
            is_staged: true,
        });
        repo.set_file_diff(
            &cargo_toml,
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
            "[package]\nname = \"demo\"\nversion = \"0.2.0\"\n",
        );

        let readme = PathBuf::from("README.md");
        repo.untracked.push(GitStatusEntry {
            path: readme.clone(),
            status: GitStatusKind::Untracked,
            is_staged: false,
        });
        repo.set_file_diff(&readme, "", "# Demo Project\n\nBuilt with RustCode.\n");

        repo
    }
}

#[derive(Debug, Clone, Default)]
struct InMemoryGitExtras {
    branches: Vec<GitBranchEntry>,
    tags: Vec<GitTagEntry>,
    stashes: Vec<GitStashEntry>,
    stash_snapshots: Vec<(Vec<GitStatusEntry>, Vec<GitStatusEntry>)>,
    blame_by_path: HashMap<PathBuf, Vec<BlameLine>>,
    history_by_path: HashMap<PathBuf, Vec<CommitInfo>>,
    stages_by_path: HashMap<(PathBuf, u8), String>,
    revisions_by_path: HashMap<(String, PathBuf), String>,
    remotes: Vec<GitRemote>,
    ahead_behind: Option<GitAheadBehind>,
    branch_remotes: HashMap<String, String>,
}

/// Deterministic in-memory `GitBackend` backed by `ScmRepository` for headless/unit tests.
pub struct InMemoryGitBackend {
    root: PathBuf,
    repo: RwLock<ScmRepository>,
    extras: RwLock<InMemoryGitExtras>,
}

impl InMemoryGitBackend {
    pub fn new(repo: ScmRepository) -> Self {
        let root = repo.root.clone();
        let mut extras = InMemoryGitExtras::default();
        if !repo.current_branch.name.trim().is_empty() {
            extras.branches.push(GitBranchEntry {
                name: repo.current_branch.name.clone(),
                is_current: true,
                is_remote: false,
                upstream: repo.current_branch.upstream.clone(),
                ahead: 0,
                behind: 0,
                commit_oid: repo.commits.last().map(|c| c.hash.clone()),
                subject: repo.commits.last().map(|c| c.message.clone()),
            });
        }
        Self {
            root,
            repo: RwLock::new(repo),
            extras: RwLock::new(extras),
        }
    }

    pub fn snapshot(&self) -> ScmRepository {
        self.repo.read().clone()
    }

    pub fn set_branches(&self, branches: Vec<GitBranchEntry>) {
        self.extras.write().branches = branches;
    }

    pub fn set_tags(&self, tags: Vec<GitTagEntry>) {
        self.extras.write().tags = tags;
    }

    pub fn set_blame(&self, path: impl AsRef<Path>, lines: Vec<BlameLine>) {
        self.extras
            .write()
            .blame_by_path
            .insert(path.as_ref().to_path_buf(), lines);
    }

    pub fn set_file_history(&self, path: impl AsRef<Path>, commits: Vec<CommitInfo>) {
        self.extras
            .write()
            .history_by_path
            .insert(path.as_ref().to_path_buf(), commits);
    }

    pub fn set_stage_content(&self, path: impl AsRef<Path>, stage: u8, content: impl Into<String>) {
        self.extras
            .write()
            .stages_by_path
            .insert((path.as_ref().to_path_buf(), stage), content.into());
    }

    pub fn set_revision_content(
        &self,
        rev: impl Into<String>,
        path: impl AsRef<Path>,
        content: impl Into<String>,
    ) {
        self.extras
            .write()
            .revisions_by_path
            .insert((rev.into(), path.as_ref().to_path_buf()), content.into());
    }

    pub fn set_remotes(&self, remotes: Vec<GitRemote>) {
        self.extras.write().remotes = remotes;
    }

    pub fn set_ahead_behind(&self, ahead_behind: GitAheadBehind) {
        self.extras.write().ahead_behind = Some(ahead_behind);
    }

    pub fn set_branch_remote(&self, branch: impl Into<String>, remote: impl Into<String>) {
        self.extras
            .write()
            .branch_remotes
            .insert(branch.into(), remote.into());
    }
}

impl GitBackend for InMemoryGitBackend {
    fn root(&self) -> &Path {
        &self.root
    }

    fn is_git_repo(&self) -> bool {
        true
    }

    fn status(&self) -> Result<GitStatusSnapshot, GitError> {
        let repo = self.repo.read();
        Ok(GitStatusSnapshot {
            branch: repo.current_branch.clone(),
            head_oid: repo.commits.last().map(|c| c.hash.clone()),
            ahead: 0,
            behind: 0,
            staged: repo.staged.clone(),
            changes: repo.changes.clone(),
            untracked: repo.untracked.clone(),
        })
    }

    fn current_branch(&self) -> Result<BranchInfo, GitError> {
        Ok(self.repo.read().current_branch.clone())
    }

    fn diff(&self, path: &Path, _staged: bool) -> Result<String, GitError> {
        let repo = self.repo.read();
        if let Some((orig, modif)) = repo.get_file_diff(path) {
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

    fn show_head(&self, path: &Path) -> Result<Option<String>, GitError> {
        Ok(self
            .repo
            .read()
            .get_file_diff(path)
            .map(|(orig, _)| orig.to_string()))
    }

    fn stage(&self, path: &Path) -> Result<(), GitError> {
        self.repo.write().stage_file(path);
        Ok(())
    }

    fn unstage(&self, path: &Path) -> Result<(), GitError> {
        self.repo.write().unstage_file(path);
        Ok(())
    }

    fn stage_all(&self) -> Result<(), GitError> {
        self.repo.write().stage_all();
        Ok(())
    }

    fn unstage_all(&self) -> Result<(), GitError> {
        self.repo.write().unstage_all();
        Ok(())
    }

    fn discard(&self, path: &Path) -> Result<(), GitError> {
        self.repo.write().discard_file(path);
        Ok(())
    }

    fn commit(&self, message: &str) -> Result<CommitInfo, GitError> {
        let mut repo = self.repo.write();
        if message.trim().is_empty() {
            return Err(GitError::EmptyCommitMessage);
        }
        if repo.staged.is_empty() {
            return Err(GitError::NothingToCommit);
        }
        repo.commit(message).map_err(|e| GitError::CommandFailed {
            command: "commit".to_string(),
            code: Some(1),
            stderr: e,
        })
    }

    fn log(&self, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        let repo = self.repo.read();
        Ok(repo.commits.iter().rev().take(limit).cloned().collect())
    }

    fn list_branches(&self) -> Result<Vec<GitBranchEntry>, GitError> {
        Ok(self.extras.read().branches.clone())
    }

    fn checkout(&self, target: &str) -> Result<(), GitError> {
        let target = target.trim();
        if target.is_empty() {
            return Err(GitError::CommandFailed {
                command: "git checkout".to_string(),
                code: Some(1),
                stderr: "Empty checkout target".to_string(),
            });
        }
        let mut extras = self.extras.write();
        let branch_exists = extras.branches.iter().any(|b| b.name == target);
        let tag_exists = extras.tags.iter().any(|t| t.name == target);
        if !branch_exists && !tag_exists {
            return Err(GitError::CommandFailed {
                command: format!("git checkout {}", target),
                code: Some(1),
                stderr: format!("pathspec '{}' did not match any ref", target),
            });
        }
        let mut upstream = None;
        for b in &mut extras.branches {
            b.is_current = b.name == target && !b.is_remote;
            if b.is_current {
                upstream = b.upstream.clone();
            }
        }
        let mut repo = self.repo.write();
        repo.current_branch.name = if branch_exists {
            target.to_string()
        } else {
            "(detached)".to_string()
        };
        repo.current_branch.upstream = upstream;
        Ok(())
    }

    fn create_branch(&self, name: &str, checkout: bool) -> Result<(), GitError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(GitError::CommandFailed {
                command: "git branch".to_string(),
                code: Some(1),
                stderr: "Branch name cannot be empty".to_string(),
            });
        }
        let mut extras = self.extras.write();
        if extras
            .branches
            .iter()
            .any(|b| !b.is_remote && b.name == trimmed)
        {
            return Err(GitError::CommandFailed {
                command: format!("git branch {}", trimmed),
                code: Some(128),
                stderr: format!("a branch named '{}' already exists", trimmed),
            });
        }
        if checkout {
            for b in &mut extras.branches {
                b.is_current = false;
            }
        }
        extras.branches.push(GitBranchEntry {
            name: trimmed.to_string(),
            is_current: checkout,
            is_remote: false,
            upstream: None,
            ahead: 0,
            behind: 0,
            commit_oid: None,
            subject: None,
        });
        if checkout {
            let mut repo = self.repo.write();
            repo.current_branch.name = trimmed.to_string();
            repo.current_branch.upstream = None;
        }
        Ok(())
    }

    fn delete_branch(&self, name: &str, _force: bool) -> Result<(), GitError> {
        let trimmed = name.trim();
        let mut extras = self.extras.write();
        if extras
            .branches
            .iter()
            .any(|b| b.is_current && b.name == trimmed)
        {
            return Err(GitError::CommandFailed {
                command: format!("git branch -d {}", trimmed),
                code: Some(1),
                stderr: format!("Cannot delete checked-out branch '{}'", trimmed),
            });
        }
        let before = extras.branches.len();
        extras.branches.retain(|b| b.is_remote || b.name != trimmed);
        if extras.branches.len() == before {
            return Err(GitError::CommandFailed {
                command: format!("git branch -d {}", trimmed),
                code: Some(1),
                stderr: format!("branch '{}' not found", trimmed),
            });
        }
        Ok(())
    }

    fn list_tags(&self) -> Result<Vec<GitTagEntry>, GitError> {
        Ok(self.extras.read().tags.clone())
    }

    fn create_tag(&self, name: &str, message: Option<&str>) -> Result<(), GitError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(GitError::CommandFailed {
                command: "git tag".to_string(),
                code: Some(1),
                stderr: "Tag name cannot be empty".to_string(),
            });
        }
        let mut extras = self.extras.write();
        if extras.tags.iter().any(|t| t.name == trimmed) {
            return Err(GitError::CommandFailed {
                command: format!("git tag {}", trimmed),
                code: Some(128),
                stderr: format!("tag '{}' already exists", trimmed),
            });
        }
        let head_oid = self
            .repo
            .read()
            .commits
            .last()
            .map(|c| c.hash.clone())
            .unwrap_or_else(|| "0000000".to_string());
        extras.tags.push(GitTagEntry {
            name: trimmed.to_string(),
            target_oid: head_oid,
            message: message.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string),
        });
        Ok(())
    }

    fn delete_tag(&self, name: &str) -> Result<(), GitError> {
        let trimmed = name.trim();
        let mut extras = self.extras.write();
        let before = extras.tags.len();
        extras.tags.retain(|t| t.name != trimmed);
        if extras.tags.len() == before {
            return Err(GitError::CommandFailed {
                command: format!("git tag -d {}", trimmed),
                code: Some(1),
                stderr: format!("tag '{}' not found", trimmed),
            });
        }
        Ok(())
    }

    fn stash_list(&self) -> Result<Vec<GitStashEntry>, GitError> {
        Ok(self.extras.read().stashes.clone())
    }

    fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<(), GitError> {
        let mut repo = self.repo.write();
        let mut extras = self.extras.write();
        if repo.changes.is_empty() && (!include_untracked || repo.untracked.is_empty()) {
            return Ok(());
        }
        let changes = std::mem::take(&mut repo.changes);
        let untracked = if include_untracked {
            std::mem::take(&mut repo.untracked)
        } else {
            Vec::new()
        };
        let branch = (!repo.current_branch.name.is_empty()).then(|| repo.current_branch.name.clone());
        let msg = message
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("WIP")
            .to_string();
        extras.stash_snapshots.insert(0, (changes, untracked));
        extras.stashes.insert(
            0,
            GitStashEntry {
                index: 0,
                selector: "stash@{0}".to_string(),
                branch,
                message: msg,
            },
        );
        for (idx, s) in extras.stashes.iter_mut().enumerate() {
            s.index = idx;
            s.selector = format!("stash@{{{}}}", idx);
        }
        Ok(())
    }

    fn stash_apply(&self, index: usize) -> Result<(), GitError> {
        let extras = self.extras.read();
        let Some((changes, untracked)) = extras.stash_snapshots.get(index) else {
            return Err(GitError::CommandFailed {
                command: format!("git stash apply stash@{{{}}}", index),
                code: Some(1),
                stderr: format!("stash@{{{}}} is not a valid reference", index),
            });
        };
        let mut repo = self.repo.write();
        repo.changes.extend(changes.clone());
        repo.untracked.extend(untracked.clone());
        Ok(())
    }

    fn stash_pop(&self, index: usize) -> Result<(), GitError> {
        self.stash_apply(index)?;
        self.stash_drop(index)
    }

    fn stash_drop(&self, index: usize) -> Result<(), GitError> {
        let mut extras = self.extras.write();
        if index >= extras.stashes.len() {
            return Err(GitError::CommandFailed {
                command: format!("git stash drop stash@{{{}}}", index),
                code: Some(1),
                stderr: format!("stash@{{{}}} is not a valid reference", index),
            });
        }
        extras.stashes.remove(index);
        if index < extras.stash_snapshots.len() {
            extras.stash_snapshots.remove(index);
        }
        for (idx, s) in extras.stashes.iter_mut().enumerate() {
            s.index = idx;
            s.selector = format!("stash@{{{}}}", idx);
        }
        Ok(())
    }

    fn blame(&self, path: &Path) -> Result<Vec<BlameLine>, GitError> {
        Ok(self
            .extras
            .read()
            .blame_by_path
            .get(path)
            .cloned()
            .unwrap_or_default())
    }

    fn file_history(&self, path: &Path, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let extras = self.extras.read();
        if let Some(hist) = extras.history_by_path.get(path) {
            return Ok(hist.iter().take(limit).cloned().collect());
        }
        let repo = self.repo.read();
        Ok(repo.commits.iter().rev().take(limit).cloned().collect())
    }

    fn show_stage(&self, path: &Path, stage: u8) -> Result<Option<String>, GitError> {
        if let Some(content) = self
            .extras
            .read()
            .stages_by_path
            .get(&(path.to_path_buf(), stage))
            .cloned()
        {
            return Ok(Some(content));
        }
        if stage == 0 {
            let repo = self.repo.read();
            let is_staged = repo.staged.iter().any(|e| e.path == path);
            if let Some((orig, modif)) = repo.get_file_diff(path) {
                return Ok(Some(if is_staged {
                    modif.to_string()
                } else {
                    orig.to_string()
                }));
            }
        }
        Ok(None)
    }

    fn show_at_revision(&self, rev: &str, path: &Path) -> Result<Option<String>, GitError> {
        if rev == "HEAD" {
            return self.show_head(path);
        }
        Ok(self
            .extras
            .read()
            .revisions_by_path
            .get(&(rev.to_string(), path.to_path_buf()))
            .cloned())
    }

    fn list_remotes(&self) -> Result<Vec<GitRemote>, GitError> {
        Ok(self.extras.read().remotes.clone())
    }

    fn branch_remote(&self, branch: &str) -> Result<Option<String>, GitError> {
        Ok(self.extras.read().branch_remotes.get(branch).cloned())
    }

    fn ahead_behind(
        &self,
        _local_rev: Option<&str>,
        _remote_rev: Option<&str>,
    ) -> Result<GitAheadBehind, GitError> {
        Ok(self
            .extras
            .read()
            .ahead_behind
            .clone()
            .unwrap_or_default())
    }
}

/// Real `git` CLI SCM backend executing `git -C <repo_root> ...` subprocesses.
#[derive(Debug, Clone)]
pub struct GitCliBackend {
    repo_root: PathBuf,
    git_binary: String,
}

impl GitCliBackend {
    pub fn new(repo_root: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
            git_binary: "git".to_string(),
        }
    }

    /// Creates a `GitCliBackend` with a custom `git` executable path (useful for testing).
    pub fn with_git_binary(repo_root: impl Into<PathBuf>, git_binary: impl Into<String>) -> Self {
        Self {
            repo_root: repo_root.into(),
            git_binary: git_binary.into(),
        }
    }

    /// Discovers whether `start_dir` is inside a Git working tree and, if so,
    /// returns a `GitCliBackend` rooted at the repository's top-level directory.
    ///
    /// Returns `Ok(None)` if `start_dir` does not exist, is not a directory, is a bare
    /// repository / `.git` internals directory, or is not inside any Git repository.
    /// Returns `Err(GitError::GitNotFound)` if `git` is not installed in `PATH`.
    pub fn discover(start_dir: impl AsRef<Path>) -> Result<Option<Self>, GitError> {
        Self::discover_with_git_binary(start_dir, "git")
    }

    /// Same as [`Self::discover`], using a custom `git` executable path.
    pub fn discover_with_git_binary(
        start_dir: impl AsRef<Path>,
        git_binary: impl Into<String>,
    ) -> Result<Option<Self>, GitError> {
        let start = start_dir.as_ref();
        let git_bin = git_binary.into();
        if !start.is_dir() {
            return Ok(None);
        }
        let probe = Self::with_git_binary(start.to_path_buf(), git_bin.clone());
        let inside_out = probe.run_git(&["rev-parse", "--is-inside-work-tree"])?;
        if !inside_out.status.success() {
            return Ok(None);
        }
        if String::from_utf8_lossy(&inside_out.stdout).trim() != "true" {
            return Ok(None);
        }

        let resolved_root = match probe.run_git(&["rev-parse", "--show-toplevel"]) {
            Ok(out) if out.status.success() => {
                let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if raw.is_empty() {
                    start.to_path_buf()
                } else {
                    let normalized = normalize_git_toplevel_path(&raw);
                    if normalized.is_dir() {
                        // Preserve `start`'s exact casing/format when `start` IS the repo root.
                        match (std::fs::canonicalize(start), std::fs::canonicalize(&normalized)) {
                            (Ok(a), Ok(b)) if a == b => start.to_path_buf(),
                            _ => normalized,
                        }
                    } else {
                        start.to_path_buf()
                    }
                }
            }
            _ => start.to_path_buf(),
        };

        Ok(Some(Self::with_git_binary(resolved_root, git_bin)))
    }

    /// Initializes a new Git repository at `self.repo_root` by executing `git init`.
    pub fn init(&self) -> Result<(), GitError> {
        if !self.repo_root.is_dir() {
            return Err(GitError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("directory does not exist: {}", self.repo_root.display()),
            )));
        }
        self.run_git_checked(&["init"])?;
        Ok(())
    }

    /// Runs `git init` in `dir` and returns a `GitCliBackend` for the newly initialized repository.
    pub fn init_repo(dir: impl AsRef<Path>) -> Result<Self, GitError> {
        Self::init_repo_with_git_binary(dir, "git")
    }

    /// Same as [`Self::init_repo`], using a custom `git` executable path.
    pub fn init_repo_with_git_binary(
        dir: impl AsRef<Path>,
        git_binary: impl Into<String>,
    ) -> Result<Self, GitError> {
        let backend = Self::with_git_binary(dir.as_ref().to_path_buf(), git_binary);
        backend.init()?;
        Ok(backend)
    }

    fn build_command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.git_binary);
        cmd.arg("-C")
            .arg(&self.repo_root)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            // `git status` must not rewrite the index: the file watcher would see it and
            // ask for another status.
            .env("GIT_OPTIONAL_LOCKS", "0");

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        cmd
    }

    fn run_git(&self, args: &[&str]) -> Result<std::process::Output, GitError> {
        if !self.repo_root.exists() {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }

        let mut cmd = self.build_command(args);
        match cmd.output() {
            Ok(out) => Ok(out),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(GitError::GitNotFound),
            Err(e) => Err(GitError::Io(e)),
        }
    }

    fn run_git_checked(&self, args: &[&str]) -> Result<Vec<u8>, GitError> {
        let out = self.run_git(args)?;
        if out.status.success() {
            return Ok(out.stdout);
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if is_not_a_git_repo_stderr(&stderr) {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }
        Err(GitError::CommandFailed {
            command: format!("git {}", args.join(" ")),
            code: out.status.code(),
            stderr,
        })
    }

    fn has_head_commit(&self) -> Result<bool, GitError> {
        let out = self.run_git(&["rev-parse", "--verify", "HEAD"])?;
        if out.status.success() {
            return Ok(true);
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if is_not_a_git_repo_stderr(&stderr) {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }
        Ok(false)
    }

    fn to_repo_relative_path(&self, path: &Path) -> String {
        let rel = if path.is_absolute() {
            if let Ok(stripped) = path.strip_prefix(&self.repo_root) {
                stripped.to_path_buf()
            } else if let (Ok(canon_root), Ok(canon_path)) =
                (std::fs::canonicalize(&self.repo_root), std::fs::canonicalize(path))
            {
                canon_path
                    .strip_prefix(&canon_root)
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|_| path.to_path_buf())
            } else {
                path.to_path_buf()
            }
        } else {
            path.to_path_buf()
        };

        let s = rel.to_string_lossy().replace('\\', "/");
        s.strip_prefix("./").unwrap_or(&s).to_string()
    }
}

impl GitBackend for GitCliBackend {
    fn root(&self) -> &Path {
        &self.repo_root
    }

    // One process per query.
    fn is_slow(&self) -> bool {
        true
    }

    fn is_git_repo(&self) -> bool {
        if !self.repo_root.is_dir() {
            return false;
        }
        match self.run_git(&["rev-parse", "--is-inside-work-tree"]) {
            Ok(out) if out.status.success() => {
                String::from_utf8_lossy(&out.stdout).trim() == "true"
            }
            _ => false,
        }
    }

    fn status(&self) -> Result<GitStatusSnapshot, GitError> {
        let stdout = self.run_git_checked(&["status", "--porcelain=v2", "-b", "-z", "-uall"])?;
        parse_porcelain_v2_z(&stdout)
    }

    fn current_branch(&self) -> Result<BranchInfo, GitError> {
        Ok(self.status()?.branch)
    }

    fn diff(&self, path: &Path, staged: bool) -> Result<String, GitError> {
        let rel = self.to_repo_relative_path(path);
        let args: Vec<&str> = if staged {
            vec!["diff", "--cached", "--", &rel]
        } else {
            vec!["diff", "--", &rel]
        };
        let stdout = self.run_git_checked(&args)?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    fn show_head(&self, path: &Path) -> Result<Option<String>, GitError> {
        let rel = self.to_repo_relative_path(path);
        let spec = format!("HEAD:{}", rel);
        let out = self.run_git(&["show", &spec])?;
        if out.status.success() {
            return Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()));
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if is_not_a_git_repo_stderr(&stderr) {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }
        if is_missing_head_object_stderr(&stderr) {
            return Ok(None);
        }
        Err(GitError::CommandFailed {
            command: format!("git show {}", spec),
            code: out.status.code(),
            stderr,
        })
    }

    fn stage(&self, path: &Path) -> Result<(), GitError> {
        let rel = self.to_repo_relative_path(path);
        self.run_git_checked(&["add", "--", &rel])?;
        Ok(())
    }

    fn unstage(&self, path: &Path) -> Result<(), GitError> {
        let rel = self.to_repo_relative_path(path);
        let out = self.run_git(&["restore", "--staged", "--", &rel])?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if is_not_a_git_repo_stderr(&stderr) {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }

        if self.has_head_commit()? {
            self.run_git_checked(&["reset", "HEAD", "--", &rel])?;
        } else {
            self.run_git_checked(&["rm", "--cached", "-f", "--", &rel])?;
        }
        Ok(())
    }

    fn stage_all(&self) -> Result<(), GitError> {
        self.run_git_checked(&["add", "-A"])?;
        Ok(())
    }

    fn unstage_all(&self) -> Result<(), GitError> {
        let out = self.run_git(&["restore", "--staged", "--", "."])?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if is_not_a_git_repo_stderr(&stderr) {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }

        if self.has_head_commit()? {
            self.run_git_checked(&["reset", "HEAD", "--", "."])?;
        } else {
            let rm_out = self.run_git(&["rm", "--cached", "-r", "-f", "--", "."])?;
            if !rm_out.status.success() {
                let rm_err = String::from_utf8_lossy(&rm_out.stderr).trim().to_string();
                if !rm_err.contains("did not match any files") {
                    return Err(GitError::CommandFailed {
                        command: "git rm --cached -r -f -- .".to_string(),
                        code: rm_out.status.code(),
                        stderr: rm_err,
                    });
                }
            }
        }
        Ok(())
    }

    fn discard(&self, path: &Path) -> Result<(), GitError> {
        let rel = self.to_repo_relative_path(path);
        let out = self.run_git(&["restore", "--worktree", "--", &rel])?;
        if out.status.success() {
            return Ok(());
        }
        self.run_git_checked(&["checkout", "--", &rel])?;
        Ok(())
    }

    fn commit(&self, message: &str) -> Result<CommitInfo, GitError> {
        let trimmed = message.trim();
        if trimmed.is_empty() {
            return Err(GitError::EmptyCommitMessage);
        }

        let out = self.run_git(&["commit", "-m", trimmed])?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let combined = match (stderr.is_empty(), stdout.is_empty()) {
                (false, false) => format!("{}\n{}", stderr, stdout),
                (false, true) => stderr,
                (true, false) => stdout,
                (true, true) => String::new(),
            };
            if is_not_a_git_repo_stderr(&combined) {
                return Err(GitError::NotAGitRepository(self.repo_root.clone()));
            }
            if is_missing_author_identity_error(&combined) {
                return Err(GitError::MissingAuthorIdentity);
            }
            let lower = combined.to_ascii_lowercase();
            if lower.contains("nothing to commit")
                || lower.contains("no changes added to commit")
                || lower.contains("nothing added to commit")
            {
                return Err(GitError::NothingToCommit);
            }
            return Err(GitError::CommandFailed {
                command: "git commit -m <msg>".to_string(),
                code: out.status.code(),
                stderr: combined,
            });
        }

        let commits = self.log(1)?;
        if let Some(latest) = commits.into_iter().next() {
            Ok(latest)
        } else {
            Ok(CommitInfo {
                hash: "HEAD".to_string(),
                author: String::new(),
                message: trimmed.to_string(),
                timestamp: 0,
            })
        }
    }

    fn log(&self, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_str = limit.to_string();
        let out = self.run_git(&[
            "log",
            "-n",
            &limit_str,
            "--format=%H%x1f%an <%ae>%x1f%at%x1f%s%x1e",
        ])?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if is_not_a_git_repo_stderr(&stderr) {
                return Err(GitError::NotAGitRepository(self.repo_root.clone()));
            }
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("does not have any commits yet")
                || lower.contains("bad default revision 'head'")
                || lower.contains("unknown revision")
            {
                return Ok(Vec::new());
            }
            return Err(GitError::CommandFailed {
                command: "git log".to_string(),
                code: out.status.code(),
                stderr,
            });
        }

        let raw = String::from_utf8_lossy(&out.stdout);
        Ok(parse_git_log_records(&raw))
    }

    fn list_branches(&self) -> Result<Vec<GitBranchEntry>, GitError> {
        let stdout = self.run_git_checked(&[
            "for-each-ref",
            "--format=%(HEAD)%1f%(refname)%1f%(refname:short)%1f%(upstream:short)%1f%(upstream:track,nobracket)%1f%(objectname:short)%1f%(subject)%1f%(symref)%1e",
            "refs/heads",
            "refs/remotes",
        ])?;
        let raw = String::from_utf8_lossy(&stdout);
        Ok(parse_for_each_ref_branches(&raw))
    }

    fn checkout(&self, target: &str) -> Result<(), GitError> {
        let trimmed = ops::validate_non_flag_arg("checkout target", target)?;
        self.run_git_checked(&["checkout", trimmed])?;
        Ok(())
    }

    fn create_branch(&self, name: &str, checkout: bool) -> Result<(), GitError> {
        let trimmed = ops::validate_non_flag_arg("branch name", name)?;
        if checkout {
            self.run_git_checked(&["checkout", "-b", trimmed])?;
        } else {
            self.run_git_checked(&["branch", "--", trimmed])?;
        }
        Ok(())
    }

    fn delete_branch(&self, name: &str, force: bool) -> Result<(), GitError> {
        let trimmed = ops::validate_non_flag_arg("branch name", name)?;
        let flag = if force { "-D" } else { "-d" };
        self.run_git_checked(&["branch", flag, "--", trimmed])?;
        Ok(())
    }

    fn list_tags(&self) -> Result<Vec<GitTagEntry>, GitError> {
        let stdout = self.run_git_checked(&[
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname:short)%1f%(objectname:short)%1f%(subject)%1e",
            "refs/tags",
        ])?;
        let raw = String::from_utf8_lossy(&stdout);
        Ok(parse_git_tags(&raw))
    }

    fn create_tag(&self, name: &str, message: Option<&str>) -> Result<(), GitError> {
        let trimmed = ops::validate_non_flag_arg("tag name", name)?;
        if let Some(msg) = message.map(str::trim).filter(|s| !s.is_empty()) {
            self.run_git_checked(&["tag", "-a", "-m", msg, "--", trimmed])?;
        } else {
            self.run_git_checked(&["tag", "--", trimmed])?;
        }
        Ok(())
    }

    fn delete_tag(&self, name: &str) -> Result<(), GitError> {
        let trimmed = ops::validate_non_flag_arg("tag name", name)?;
        self.run_git_checked(&["tag", "-d", "--", trimmed])?;
        Ok(())
    }

    fn stash_list(&self) -> Result<Vec<GitStashEntry>, GitError> {
        let stdout = self.run_git_checked(&["stash", "list", "--format=%gd%x1f%gs%x1e"])?;
        let raw = String::from_utf8_lossy(&stdout);
        Ok(parse_git_stash_list(&raw))
    }

    fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<(), GitError> {
        let mut args = vec!["stash", "push"];
        if include_untracked {
            args.push("-u");
        }
        let msg_trimmed = message.map(str::trim).filter(|s| !s.is_empty());
        if let Some(m) = msg_trimmed {
            args.push("-m");
            args.push(m);
        }
        self.run_git_checked(&args)?;
        Ok(())
    }

    fn stash_apply(&self, index: usize) -> Result<(), GitError> {
        let selector = format!("stash@{{{}}}", index);
        self.run_git_checked(&["stash", "apply", &selector])?;
        Ok(())
    }

    fn stash_pop(&self, index: usize) -> Result<(), GitError> {
        let selector = format!("stash@{{{}}}", index);
        self.run_git_checked(&["stash", "pop", &selector])?;
        Ok(())
    }

    fn stash_drop(&self, index: usize) -> Result<(), GitError> {
        let selector = format!("stash@{{{}}}", index);
        self.run_git_checked(&["stash", "drop", &selector])?;
        Ok(())
    }

    fn blame(&self, path: &Path) -> Result<Vec<BlameLine>, GitError> {
        let rel = self.to_repo_relative_path(path);
        let out = self.run_git(&["blame", "--porcelain", "--", &rel])?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if is_not_a_git_repo_stderr(&stderr) {
                return Err(GitError::NotAGitRepository(self.repo_root.clone()));
            }
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("no such path")
                || lower.contains("cannot stat path")
                || lower.contains("does not exist in")
                || lower.contains("bad revision")
                || lower.contains("has only 0 lines")
            {
                return Ok(Vec::new());
            }
            return Err(GitError::CommandFailed {
                command: format!("git blame --porcelain -- {}", rel),
                code: out.status.code(),
                stderr,
            });
        }
        let raw = String::from_utf8_lossy(&out.stdout);
        Ok(parse_git_blame_porcelain(&raw))
    }

    fn file_history(&self, path: &Path, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rel = self.to_repo_relative_path(path);
        let limit_str = limit.to_string();
        let out = self.run_git(&[
            "log",
            "--follow",
            "-n",
            &limit_str,
            "--format=%H%x1f%an <%ae>%x1f%at%x1f%s%x1e",
            "--",
            &rel,
        ])?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if is_not_a_git_repo_stderr(&stderr) {
                return Err(GitError::NotAGitRepository(self.repo_root.clone()));
            }
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("does not have any commits yet")
                || lower.contains("bad default revision 'head'")
                || lower.contains("unknown revision")
                || lower.contains("ambiguous argument")
            {
                return Ok(Vec::new());
            }
            return Err(GitError::CommandFailed {
                command: format!("git log --follow -- {}", rel),
                code: out.status.code(),
                stderr,
            });
        }
        let raw = String::from_utf8_lossy(&out.stdout);
        Ok(parse_git_log_records(&raw))
    }

    fn show_stage(&self, path: &Path, stage: u8) -> Result<Option<String>, GitError> {
        if stage > 3 {
            return Err(GitError::CommandFailed {
                command: format!("git show :{}:...", stage),
                code: Some(1),
                stderr: format!("invalid git index stage {} (expected 0..=3)", stage),
            });
        }
        let rel = self.to_repo_relative_path(path);
        let spec = format!(":{}:{}", stage, rel);
        let out = self.run_git(&["show", &spec])?;
        if out.status.success() {
            return Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()));
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if is_not_a_git_repo_stderr(&stderr) {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("does not exist")
            || lower.contains("is in the index, but not at stage")
            || lower.contains("exists on disk, but not in")
            || lower.contains("not in the index")
            || lower.contains("invalid object name")
            || lower.contains("path '")
        {
            return Ok(None);
        }
        Err(GitError::CommandFailed {
            command: format!("git show {}", spec),
            code: out.status.code(),
            stderr,
        })
    }

    fn show_at_revision(&self, rev: &str, path: &Path) -> Result<Option<String>, GitError> {
        let valid_rev = ops::validate_non_flag_arg("revision", rev)?;
        let rel = self.to_repo_relative_path(path);
        let spec = format!("{}:{}", valid_rev, rel);
        let out = self.run_git(&["show", &spec])?;
        if out.status.success() {
            return Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()));
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if is_not_a_git_repo_stderr(&stderr) {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }
        let lower = stderr.to_ascii_lowercase();
        if is_missing_head_object_stderr(&stderr)
            || lower.contains("does not exist")
            || lower.contains("invalid object name")
            || lower.contains("bad revision")
            || lower.contains("ambiguous argument")
        {
            return Ok(None);
        }
        Err(GitError::CommandFailed {
            command: format!("git show {}", spec),
            code: out.status.code(),
            stderr,
        })
    }

    fn list_remotes(&self) -> Result<Vec<GitRemote>, GitError> {
        GitCliBackend::list_remotes(self)
    }

    fn branch_remote(&self, branch: &str) -> Result<Option<String>, GitError> {
        GitCliBackend::branch_remote(self, branch)
    }

    fn add_remote(&self, name: &str, url: &str) -> Result<(), GitError> {
        GitCliBackend::add_remote(self, name, url)
    }

    fn remove_remote(&self, name: &str) -> Result<(), GitError> {
        GitCliBackend::remove_remote(self, name)
    }

    fn set_remote_url(&self, name: &str, url: &str, push: bool) -> Result<(), GitError> {
        GitCliBackend::set_remote_url(self, name, url, push)
    }

    fn push(&self, opts: &GitPushOptions) -> Result<String, GitError> {
        GitCliBackend::push(self, opts)
    }

    fn pull(&self, opts: &GitPullOptions) -> Result<String, GitError> {
        GitCliBackend::pull(self, opts)
    }

    fn fetch(&self, opts: &GitFetchOptions) -> Result<String, GitError> {
        GitCliBackend::fetch(self, opts)
    }

    fn sync(
        &self,
        rebase: bool,
        askpass: Option<&GitAskPassCredentials>,
    ) -> Result<(), GitError> {
        GitCliBackend::sync(self, rebase, askpass)
    }

    fn publish(
        &self,
        remote: Option<&str>,
        branch: Option<&str>,
        askpass: Option<&GitAskPassCredentials>,
    ) -> Result<String, GitError> {
        GitCliBackend::publish(self, remote, branch, askpass)
    }

    fn commit_with_options(
        &self,
        message: &str,
        options: &GitCommitOptions,
    ) -> Result<CommitInfo, GitError> {
        GitCliBackend::commit_with_options(self, message, options)
    }

    fn undo_last_commit(&self) -> Result<(), GitError> {
        GitCliBackend::undo_last_commit(self)
    }

    fn merge(&self, branch: &str, opts: &GitMergeOptions) -> Result<(), GitError> {
        GitCliBackend::merge(self, branch, opts)
    }

    fn merge_abort(&self) -> Result<(), GitError> {
        GitCliBackend::merge_abort(self)
    }

    fn merge_continue(&self) -> Result<(), GitError> {
        GitCliBackend::merge_continue(self)
    }

    fn rebase(&self, upstream: &str, opts: &GitRebaseOptions) -> Result<(), GitError> {
        GitCliBackend::rebase(self, upstream, opts)
    }

    fn rebase_abort(&self) -> Result<(), GitError> {
        GitCliBackend::rebase_abort(self)
    }

    fn rebase_continue(&self) -> Result<(), GitError> {
        GitCliBackend::rebase_continue(self)
    }

    fn rebase_skip(&self) -> Result<(), GitError> {
        GitCliBackend::rebase_skip(self)
    }

    fn cherry_pick(&self, commit: &str) -> Result<(), GitError> {
        GitCliBackend::cherry_pick(self, commit)
    }

    fn cherry_pick_abort(&self) -> Result<(), GitError> {
        GitCliBackend::cherry_pick_abort(self)
    }

    fn cherry_pick_continue(&self) -> Result<(), GitError> {
        GitCliBackend::cherry_pick_continue(self)
    }

    fn revert(&self, commit: &str, no_commit: bool) -> Result<(), GitError> {
        GitCliBackend::revert(self, commit, no_commit)
    }

    fn reset(&self, target: &str, mode: GitResetMode) -> Result<(), GitError> {
        GitCliBackend::reset(self, target, mode)
    }

    fn bisect_start(&self, bad: Option<&str>, good: &[&str]) -> Result<String, GitError> {
        GitCliBackend::bisect_start(self, bad, good)
    }

    fn bisect_good(&self, rev: Option<&str>) -> Result<String, GitError> {
        GitCliBackend::bisect_good(self, rev)
    }

    fn bisect_bad(&self, rev: Option<&str>) -> Result<String, GitError> {
        GitCliBackend::bisect_bad(self, rev)
    }

    fn bisect_reset(&self) -> Result<String, GitError> {
        GitCliBackend::bisect_reset(self)
    }

    fn bisect_log(&self) -> Result<String, GitError> {
        GitCliBackend::bisect_log(self)
    }

    fn diff_hunks(&self, path: &Path, staged: bool) -> Result<Vec<GitDiffHunk>, GitError> {
        GitCliBackend::diff_hunks(self, path, staged)
    }

    fn gutter_diff(&self, path: &Path) -> Result<Vec<GitGutterChange>, GitError> {
        GitCliBackend::gutter_diff(self, path)
    }

    fn stage_hunk(&self, path: &Path, hunk_index: usize) -> Result<(), GitError> {
        GitCliBackend::stage_hunk(self, path, hunk_index)
    }

    fn unstage_hunk(&self, path: &Path, hunk_index: usize) -> Result<(), GitError> {
        GitCliBackend::unstage_hunk(self, path, hunk_index)
    }

    fn stage_lines(&self, path: &Path, selected_lines: &[usize]) -> Result<(), GitError> {
        GitCliBackend::stage_lines(self, path, selected_lines)
    }

    fn stage_buffer_ranges(
        &self,
        path: &Path,
        buffer_text: &str,
        selected_ranges: &[(usize, usize)],
    ) -> Result<bool, GitError> {
        GitCliBackend::stage_buffer_ranges(self, path, buffer_text, selected_ranges)
    }

    fn unstage_lines(&self, path: &Path, selected_lines: &[usize]) -> Result<(), GitError> {
        GitCliBackend::unstage_lines(self, path, selected_lines)
    }

    fn discard_tracked(&self, path: &Path) -> Result<(), GitError> {
        GitCliBackend::discard_tracked(self, path)
    }

    fn discard_untracked(&self, path: &Path) -> Result<(), GitError> {
        GitCliBackend::discard_untracked(self, path)
    }

    fn list_submodules(&self) -> Result<Vec<GitSubmoduleEntry>, GitError> {
        GitCliBackend::list_submodules(self)
    }

    fn submodule_update(&self, init: bool, recursive: bool) -> Result<(), GitError> {
        GitCliBackend::submodule_update(self, init, recursive)
    }

    fn list_worktrees(&self) -> Result<Vec<GitWorktreeEntry>, GitError> {
        GitCliBackend::list_worktrees(self)
    }

    fn add_worktree(
        &self,
        path: &Path,
        branch_or_ref: &str,
        create_branch: bool,
    ) -> Result<(), GitError> {
        GitCliBackend::add_worktree(self, path, branch_or_ref, create_branch)
    }

    fn remove_worktree(&self, path: &Path, force: bool) -> Result<(), GitError> {
        GitCliBackend::remove_worktree(self, path, force)
    }

    fn ahead_behind(
        &self,
        local_rev: Option<&str>,
        remote_rev: Option<&str>,
    ) -> Result<GitAheadBehind, GitError> {
        GitCliBackend::ahead_behind(self, local_rev, remote_rev)
    }

    fn incoming_commits(&self, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        GitCliBackend::incoming_commits(self, limit)
    }

    fn outgoing_commits(&self, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        GitCliBackend::outgoing_commits(self, limit)
    }

    fn commit_graph(
        &self,
        limit: usize,
        all_refs: bool,
    ) -> Result<Vec<GitGraphCommit>, GitError> {
        GitCliBackend::commit_graph(self, limit, all_refs)
    }
}

fn normalize_git_toplevel_path(raw: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(raw.replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(raw)
    }
}

fn is_not_a_git_repo_stderr(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("not a git repository") || lower.contains("cannot change to")
}

fn is_missing_author_identity_error(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("please tell me who you are")
        || lower.contains("author identity unknown")
        || lower.contains("unable to auto-detect email address")
        || lower.contains("empty ident name")
}

fn is_missing_head_object_stderr(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("does not exist in 'head'")
        || lower.contains("exists on disk, but not in 'head'")
        || lower.contains("invalid object name 'head'")
        || lower.contains("bad revision 'head'")
        || lower.contains("ambiguous argument 'head'")
        || lower.contains("path '")
}

fn parse_git_log_records(raw: &str) -> Vec<CommitInfo> {
    let mut commits = Vec::new();
    for record in raw.split('\x1e') {
        let trimmed = record.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\x1f').collect();
        if parts.len() >= 4 {
            let hash = parts[0].trim().to_string();
            let author = parts[1].trim().to_string();
            let timestamp = parts[2].trim().parse::<u64>().unwrap_or(0);
            let message = parts[3].trim().to_string();
            commits.push(CommitInfo {
                hash,
                author,
                message,
                timestamp,
            });
        }
    }
    commits
}

/// Parses `git for-each-ref` branch output formatted with `%1f` and `%1e`.
pub fn parse_for_each_ref_branches(raw: &str) -> Vec<GitBranchEntry> {
    let mut branches = Vec::new();
    for record in raw.split('\x1e') {
        let trimmed = record.trim_matches(|c| c == '\r' || c == '\n');
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\x1f').collect();
        if parts.len() < 7 {
            continue;
        }
        let head_marker = parts[0].trim();
        let full_refname = parts[1].trim();
        let short_name = parts[2].trim();
        let upstream_raw = parts[3].trim();
        let track_raw = parts[4].trim();
        let commit_oid_raw = parts[5].trim();
        let subject_raw = parts[6].trim();
        let symref = parts.get(7).map(|s| s.trim()).unwrap_or("");

        let is_remote = full_refname.starts_with("refs/remotes/");
        if is_remote && (!symref.is_empty() || short_name.ends_with("/HEAD")) {
            continue;
        }
        if short_name.is_empty() {
            continue;
        }

        let (ahead, behind) = parse_upstream_track_counts(track_raw);
        branches.push(GitBranchEntry {
            name: short_name.to_string(),
            is_current: head_marker == "*",
            is_remote,
            upstream: (!upstream_raw.is_empty()).then(|| upstream_raw.to_string()),
            ahead,
            behind,
            commit_oid: (!commit_oid_raw.is_empty()).then(|| commit_oid_raw.to_string()),
            subject: (!subject_raw.is_empty()).then(|| subject_raw.to_string()),
        });
    }
    branches
}

fn parse_upstream_track_counts(track: &str) -> (u32, u32) {
    let mut ahead = 0u32;
    let mut behind = 0u32;
    for clause in track.split(',') {
        let c = clause.trim();
        if let Some(num) = c.strip_prefix("ahead ") {
            ahead = num.trim().parse::<u32>().unwrap_or(0);
        } else if let Some(num) = c.strip_prefix("behind ") {
            behind = num.trim().parse::<u32>().unwrap_or(0);
        }
    }
    (ahead, behind)
}

/// Parses `git for-each-ref refs/tags` output formatted with `%1f` and `%1e`.
pub fn parse_git_tags(raw: &str) -> Vec<GitTagEntry> {
    let mut tags = Vec::new();
    for record in raw.split('\x1e') {
        let trimmed = record.trim_matches(|c| c == '\r' || c == '\n');
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\x1f').collect();
        if parts.len() < 2 {
            continue;
        }
        let name = parts[0].trim();
        if name.is_empty() {
            continue;
        }
        let target_oid = parts[1].trim().to_string();
        let msg = parts
            .get(2)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        tags.push(GitTagEntry {
            name: name.to_string(),
            target_oid,
            message: msg,
        });
    }
    tags
}

/// Parses `git stash list --format=%gd%x1f%gs%x1e` output.
pub fn parse_git_stash_list(raw: &str) -> Vec<GitStashEntry> {
    let mut entries = Vec::new();
    for record in raw.split('\x1e') {
        let trimmed = record.trim_matches(|c| c == '\r' || c == '\n');
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.splitn(2, '\x1f').collect();
        if parts.len() < 2 {
            continue;
        }
        let selector = parts[0].trim().to_string();
        let raw_msg = parts[1].trim();
        let index = selector
            .strip_prefix("stash@{")
            .and_then(|s| s.strip_suffix('}'))
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(entries.len());

        let (branch, message) = if let Some(rest) = raw_msg.strip_prefix("WIP on ") {
            if let Some((br, msg)) = rest.split_once(':') {
                (Some(br.trim().to_string()), msg.trim().to_string())
            } else {
                (None, raw_msg.to_string())
            }
        } else if let Some(rest) = raw_msg.strip_prefix("On ") {
            if let Some((br, msg)) = rest.split_once(':') {
                (Some(br.trim().to_string()), msg.trim().to_string())
            } else {
                (None, raw_msg.to_string())
            }
        } else {
            (None, raw_msg.to_string())
        };

        entries.push(GitStashEntry {
            index,
            selector,
            branch,
            message,
        });
    }
    entries
}

/// Parses `git blame --porcelain` output into per-line `BlameLine` records.
pub fn parse_git_blame_porcelain(raw: &str) -> Vec<BlameLine> {
    #[derive(Clone, Default)]
    struct CommitMeta {
        author: String,
        author_time: u64,
        summary: String,
    }

    let mut result = Vec::new();
    let mut cache: HashMap<String, CommitMeta> = HashMap::new();
    let mut current_hash: Option<String> = None;
    let mut current_line: usize = 0;

    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with('\t') {
            if let Some(hash) = current_hash.take() {
                let is_uncommitted = !hash.is_empty() && hash.bytes().all(|b| b == b'0');
                let meta = cache.get(&hash).cloned().unwrap_or_default();
                let author = if is_uncommitted {
                    "Not Committed Yet".to_string()
                } else if meta.author.is_empty() {
                    "Unknown".to_string()
                } else {
                    meta.author
                };
                let summary = if is_uncommitted && meta.summary.is_empty() {
                    "Uncommitted changes".to_string()
                } else {
                    meta.summary
                };
                result.push(BlameLine {
                    line: current_line.max(1),
                    commit_hash: hash,
                    author,
                    author_time: meta.author_time,
                    summary,
                    is_uncommitted,
                });
            }
            continue;
        }

        if current_hash.is_none() {
            let mut parts = line.split_whitespace();
            if let (Some(hash), Some(_orig), Some(final_l)) =
                (parts.next(), parts.next(), parts.next())
            {
                if hash.len() >= 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    if let Ok(line_no) = final_l.parse::<usize>() {
                        current_hash = Some(hash.to_string());
                        current_line = line_no;
                        cache.entry(hash.to_string()).or_default();
                        continue;
                    }
                }
            }
        } else if let Some(ref hash) = current_hash {
            if let Some(author) = line.strip_prefix("author ") {
                cache.entry(hash.clone()).or_default().author = author.trim().to_string();
            } else if let Some(ts) = line.strip_prefix("author-time ") {
                if let Ok(val) = ts.trim().parse::<u64>() {
                    cache.entry(hash.clone()).or_default().author_time = val;
                }
            } else if let Some(summary) = line.strip_prefix("summary ") {
                cache.entry(hash.clone()).or_default().summary = summary.trim().to_string();
            }
        }
    }

    result
}

fn status_kind_from_porcelain_char(ch: char, is_unmerged: bool) -> Option<GitStatusKind> {
    if is_unmerged {
        return Some(GitStatusKind::Conflicted);
    }
    match ch {
        '.' => None,
        'M' | 'T' => Some(GitStatusKind::Modified),
        'A' | 'C' => Some(GitStatusKind::Added),
        'D' => Some(GitStatusKind::Deleted),
        'R' => Some(GitStatusKind::Renamed),
        'U' => Some(GitStatusKind::Conflicted),
        '?' => Some(GitStatusKind::Untracked),
        _ => Some(GitStatusKind::Modified),
    }
}

/// Parses `git status --porcelain=v2 -b -z` NUL-delimited byte output.
pub fn parse_porcelain_v2_z(bytes: &[u8]) -> Result<GitStatusSnapshot, GitError> {
    let records: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    parse_porcelain_v2_records(&records, true)
}

/// Parses newline-delimited `git status --porcelain=v2 -b` text output (supporting C-quoted paths).
pub fn parse_porcelain_v2(text: &str) -> Result<GitStatusSnapshot, GitError> {
    let records: Vec<String> = text
        .lines()
        .map(|l| l.trim_end_matches('\r').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    parse_porcelain_v2_records(&records, false)
}

fn parse_porcelain_v2_records(
    records: &[String],
    nul_delimited: bool,
) -> Result<GitStatusSnapshot, GitError> {
    let mut branch = BranchInfo {
        name: String::new(),
        is_current: true,
        upstream: None,
    };
    let mut head_oid: Option<String> = None;
    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;
    let mut staged = Vec::new();
    let mut changes = Vec::new();
    let mut untracked = Vec::new();

    let mut i = 0;
    while i < records.len() {
        let rec = &records[i];
        i += 1;

        if let Some(rest) = rec.strip_prefix("# ") {
            if let Some(oid) = rest.strip_prefix("branch.oid ") {
                let oid = oid.trim();
                head_oid = if oid == "(initial)" || oid.is_empty() {
                    None
                } else {
                    Some(oid.to_string())
                };
            } else if let Some(head) = rest.strip_prefix("branch.head ") {
                branch.name = head.trim().to_string();
            } else if let Some(upstream) = rest.strip_prefix("branch.upstream ") {
                let u = upstream.trim();
                branch.upstream = if u.is_empty() {
                    None
                } else {
                    Some(u.to_string())
                };
            } else if let Some(ab) = rest.strip_prefix("branch.ab ") {
                for tok in ab.split_whitespace() {
                    if let Some(a) = tok.strip_prefix('+') {
                        ahead = a.parse::<u32>().unwrap_or(0);
                    } else if let Some(b) = tok.strip_prefix('-') {
                        behind = b.parse::<u32>().unwrap_or(0);
                    }
                }
            }
            continue;
        }

        if let Some(raw_path) = rec.strip_prefix("? ") {
            let path = if nul_delimited {
                raw_path.to_string()
            } else {
                unquote_git_path(raw_path)
            };
            untracked.push(GitStatusEntry {
                path: PathBuf::from(path),
                status: GitStatusKind::Untracked,
                is_staged: false,
            });
            continue;
        }

        if rec.starts_with("! ") {
            continue;
        }

        if rec.starts_with("1 ") {
            let parts: Vec<&str> = rec.splitn(9, ' ').collect();
            if parts.len() < 9 {
                return Err(GitError::ParseError(format!(
                    "malformed porcelain v2 type-1 entry: {}",
                    rec
                )));
            }
            let xy = parts[1];
            let raw_path = parts[8];
            let path_str = if nul_delimited {
                raw_path.to_string()
            } else {
                unquote_git_path(raw_path)
            };
            let path = PathBuf::from(path_str);

            let mut xy_chars = xy.chars();
            let x = xy_chars.next().unwrap_or('.');
            let y = xy_chars.next().unwrap_or('.');

            if let Some(kind) = status_kind_from_porcelain_char(x, false) {
                staged.push(GitStatusEntry {
                    path: path.clone(),
                    status: kind,
                    is_staged: true,
                });
            }
            if let Some(kind) = status_kind_from_porcelain_char(y, false) {
                changes.push(GitStatusEntry {
                    path,
                    status: kind,
                    is_staged: false,
                });
            }
            continue;
        }

        if rec.starts_with("2 ") {
            let parts: Vec<&str> = rec.splitn(10, ' ').collect();
            if parts.len() < 10 {
                return Err(GitError::ParseError(format!(
                    "malformed porcelain v2 type-2 entry: {}",
                    rec
                )));
            }
            let xy = parts[1];
            let raw_path_field = parts[9];
            let path_str = if nul_delimited {
                if i < records.len() {
                    i += 1;
                }
                raw_path_field.to_string()
            } else {
                let new_part = raw_path_field
                    .split('\t')
                    .next()
                    .unwrap_or(raw_path_field);
                unquote_git_path(new_part)
            };
            let path = PathBuf::from(path_str);

            let mut xy_chars = xy.chars();
            let x = xy_chars.next().unwrap_or('.');
            let y = xy_chars.next().unwrap_or('.');

            if let Some(kind) = status_kind_from_porcelain_char(x, false) {
                staged.push(GitStatusEntry {
                    path: path.clone(),
                    status: kind,
                    is_staged: true,
                });
            }
            if let Some(kind) = status_kind_from_porcelain_char(y, false) {
                changes.push(GitStatusEntry {
                    path,
                    status: kind,
                    is_staged: false,
                });
            }
            continue;
        }

        if rec.starts_with("u ") {
            let parts: Vec<&str> = rec.splitn(11, ' ').collect();
            if parts.len() < 11 {
                return Err(GitError::ParseError(format!(
                    "malformed porcelain v2 unmerged entry: {}",
                    rec
                )));
            }
            let raw_path = parts[10];
            let path_str = if nul_delimited {
                raw_path.to_string()
            } else {
                unquote_git_path(raw_path)
            };
            changes.push(GitStatusEntry {
                path: PathBuf::from(path_str),
                status: GitStatusKind::Conflicted,
                is_staged: false,
            });
        }
    }

    Ok(GitStatusSnapshot {
        branch,
        head_oid,
        ahead,
        behind,
        staged,
        changes,
        untracked,
    })
}

fn unquote_git_path(raw: &str) -> String {
    if !(raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2) {
        return raw.to_string();
    }
    let inner = &raw[1..raw.len() - 1];
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0u8; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('n') => bytes.push(b'\n'),
            Some('r') => bytes.push(b'\r'),
            Some('t') => bytes.push(b'\t'),
            Some('b') => bytes.push(0x08),
            Some('f') => bytes.push(0x0c),
            Some('a') => bytes.push(0x07),
            Some('v') => bytes.push(0x0b),
            Some('\\') => bytes.push(b'\\'),
            Some('"') => bytes.push(b'"'),
            Some(d1 @ '0'..='7') => {
                let mut val = (d1 as u8) - b'0';
                for _ in 0..2 {
                    if let Some(&d @ '0'..='7') = chars.peek() {
                        chars.next();
                        val = val * 8 + ((d as u8) - b'0');
                    } else {
                        break;
                    }
                }
                bytes.push(val);
            }
            Some(other) => {
                let mut buf = [0u8; 4];
                bytes.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scm_repository_stage_unstage_commit() {
        let mut repo = ScmRepository::sample_repository();
        assert_eq!(repo.staged.len(), 1);
        assert_eq!(repo.changes.len(), 1);
        assert_eq!(repo.untracked.len(), 1);

        // Stage src/main.rs from changes
        assert!(repo.stage_file("src/main.rs"));
        assert_eq!(repo.staged.len(), 2);
        assert_eq!(repo.changes.len(), 0);

        // Stage README.md from untracked
        assert!(repo.stage_file("README.md"));
        assert_eq!(repo.staged.len(), 3);
        assert_eq!(repo.untracked.len(), 0);

        // Unstage README.md -> returns to untracked
        assert!(repo.unstage_file("README.md"));
        assert_eq!(repo.staged.len(), 2);
        assert_eq!(repo.untracked.len(), 1);
        assert_eq!(repo.untracked[0].status, GitStatusKind::Untracked);

        // Commit fails with empty message
        assert!(repo.commit("   ").is_err());

        // Commit succeeds with message
        let commit = repo.commit("feat: update Cargo.toml and src/main.rs").unwrap();
        assert_eq!(commit.message, "feat: update Cargo.toml and src/main.rs");
        assert!(repo.staged.is_empty());
        assert_eq!(repo.commits.len(), 1);
    }

    #[test]
    fn test_parse_porcelain_v2_z_branches_renames_spaces_unmerged() {
        let mut raw = Vec::new();
        for rec in [
            "# branch.oid (initial)",
            "# branch.head main",
            "# branch.upstream origin/main",
            "# branch.ab +3 -2",
            "1 .M N... 100644 100644 100644 a1 b2 src/file with spaces.rs",
            "1 MM N... 100644 100644 100644 a1 b2 src/both.rs",
            "2 R. N... 100644 100644 100644 a1 b2 R100 new dir/renamed file.rs",
            "old dir/original file.rs",
            "u UU N... 100644 100644 100644 100644 a1 b2 c3 conflict.txt",
            "? untracked with space.md",
            "! target/ignored.o",
        ] {
            raw.extend_from_slice(rec.as_bytes());
            raw.push(0);
        }

        let snap = parse_porcelain_v2_z(&raw).unwrap();
        assert_eq!(snap.branch.name, "main");
        assert_eq!(snap.branch.upstream.as_deref(), Some("origin/main"));
        assert_eq!(snap.head_oid, None);
        assert_eq!(snap.ahead, 3);
        assert_eq!(snap.behind, 2);

        assert_eq!(snap.staged.len(), 2);
        assert_eq!(snap.staged[0].path, PathBuf::from("src/both.rs"));
        assert_eq!(snap.staged[0].status, GitStatusKind::Modified);
        assert_eq!(
            snap.staged[1].path,
            PathBuf::from("new dir/renamed file.rs")
        );
        assert_eq!(snap.staged[1].status, GitStatusKind::Renamed);

        assert_eq!(snap.changes.len(), 3);
        assert_eq!(
            snap.changes[0].path,
            PathBuf::from("src/file with spaces.rs")
        );
        assert_eq!(snap.changes[0].status, GitStatusKind::Modified);
        assert_eq!(snap.changes[1].path, PathBuf::from("src/both.rs"));
        assert_eq!(snap.changes[2].path, PathBuf::from("conflict.txt"));
        assert_eq!(snap.changes[2].status, GitStatusKind::Conflicted);

        assert_eq!(snap.untracked.len(), 1);
        assert_eq!(
            snap.untracked[0].path,
            PathBuf::from("untracked with space.md")
        );
    }

    #[test]
    fn test_parse_porcelain_v2_quoted_paths() {
        let text = "\
# branch.oid 0123456789abcdef0123456789abcdef01234567\n\
# branch.head feature/test\n\
1 M. N... 100644 100644 100644 111 222 \"dir/file with \\\"quotes\\\".rs\"\n\
2 R. N... 100644 100644 100644 111 222 R100 \"new name.txt\"\t\"old name.txt\"\n";

        let snap = parse_porcelain_v2(text).unwrap();
        assert_eq!(snap.branch.name, "feature/test");
        assert_eq!(
            snap.head_oid.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(snap.staged.len(), 2);
        assert_eq!(
            snap.staged[0].path,
            PathBuf::from("dir/file with \"quotes\".rs")
        );
        assert_eq!(snap.staged[1].path, PathBuf::from("new name.txt"));
        assert_eq!(snap.staged[1].status, GitStatusKind::Renamed);
    }

    #[test]
    fn test_in_memory_git_backend_trait() {
        let backend = InMemoryGitBackend::new(ScmRepository::sample_repository());
        let dyn_backend: &dyn GitBackend = &backend;
        assert!(dyn_backend.is_git_repo());
        assert_eq!(dyn_backend.current_branch().unwrap().name, "main");
        assert_eq!(
            dyn_backend.show_head(Path::new("Cargo.toml")).unwrap().as_deref(),
            Some("[package]\nname = \"demo\"\nversion = \"0.1.0\"\n")
        );
        dyn_backend.stage_all().unwrap();
        let c = dyn_backend.commit("test commit").unwrap();
        assert_eq!(c.message, "test commit");
        assert_eq!(dyn_backend.log(5).unwrap().len(), 1);
    }

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let unique = format!(
                "{}_{}_{}",
                prefix,
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            );
            let dir = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn run_git_helper(dir: &Path, args: &[&str]) {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(dir).args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let out = cmd.output().expect("git binary must be available for test");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn test_git_cli_backend_real_temp_repo_lifecycle() {
        let temp = TempDirGuard::new("rustcode_git_cli_test");
        let dir = &temp.0;

        // 1. Non-git directory handling
        let backend = GitCliBackend::new(dir);
        assert!(!backend.is_git_repo());
        assert!(matches!(
            backend.status(),
            Err(GitError::NotAGitRepository(_))
        ));

        // 2. Missing git binary handling
        let missing_bin = GitCliBackend::with_git_binary(dir, "definitely-missing-git-binary-xyz");
        assert!(!missing_bin.is_git_repo());
        assert!(matches!(missing_bin.status(), Err(GitError::GitNotFound)));

        // 3. Init empty repo (unborn HEAD)
        run_git_helper(dir, &["init", "-b", "main"]);
        run_git_helper(dir, &["config", "user.name", "RustCode Test"]);
        run_git_helper(dir, &["config", "user.email", "test@rustcode.local"]);
        run_git_helper(dir, &["config", "commit.gpgsign", "false"]);

        assert!(backend.is_git_repo());
        let snap0 = backend.status().unwrap();
        assert_eq!(snap0.branch.name, "main");
        assert!(snap0.head_oid.is_none());
        assert!(snap0.staged.is_empty());
        assert!(snap0.changes.is_empty());
        assert!(snap0.untracked.is_empty());
        assert!(backend.log(10).unwrap().is_empty());
        assert_eq!(backend.show_head(Path::new("hello world.txt")).unwrap(), None);

        // 4. Untracked file with spaces -> stage -> unstage on unborn HEAD -> stage -> commit
        let file_rel = Path::new("hello world.txt");
        let file_abs = dir.join(file_rel);
        std::fs::write(&file_abs, "line 1\n").unwrap();

        let snap1 = backend.status().unwrap();
        assert_eq!(snap1.untracked.len(), 1);
        assert_eq!(snap1.untracked[0].path, PathBuf::from("hello world.txt"));

        backend.stage(file_rel).unwrap();
        let snap2 = backend.status().unwrap();
        assert_eq!(snap2.staged.len(), 1);
        assert_eq!(snap2.staged[0].status, GitStatusKind::Added);
        assert!(snap2.untracked.is_empty());

        // Unstage on unborn HEAD must work cleanly
        backend.unstage(file_rel).unwrap();
        let snap3 = backend.status().unwrap();
        assert!(snap3.staged.is_empty());
        assert_eq!(snap3.untracked.len(), 1);

        backend.stage_all().unwrap();
        let commit1 = backend.commit("initial commit").unwrap();
        assert_eq!(commit1.message, "initial commit");
        assert!(!commit1.hash.is_empty());

        // 5. Modify file -> diff & show HEAD -> stage -> unstage -> commit
        std::fs::write(&file_abs, "line 1\nline 2\n").unwrap();
        let snap4 = backend.status().unwrap();
        assert_eq!(snap4.changes.len(), 1);
        assert_eq!(snap4.changes[0].status, GitStatusKind::Modified);

        let unstaged_diff = backend.diff(file_rel, false).unwrap();
        assert!(unstaged_diff.contains("+line 2"));
        assert_eq!(
            backend.show_head(file_rel).unwrap().as_deref(),
            Some("line 1\n")
        );

        backend.stage(file_rel).unwrap();
        let staged_diff = backend.diff(file_rel, true).unwrap();
        assert!(staged_diff.contains("+line 2"));

        backend.unstage(file_rel).unwrap();
        assert_eq!(backend.status().unwrap().changes.len(), 1);

        backend.stage(file_rel).unwrap();
        let commit2 = backend.commit("second commit").unwrap();
        assert_eq!(commit2.message, "second commit");
        assert_eq!(backend.log(10).unwrap().len(), 2);

        // 6. Rename + Delete + ScmRepository::from_git_cli
        run_git_helper(dir, &["mv", "hello world.txt", "renamed file.txt"]);
        let snap_rename = backend.status().unwrap();
        assert_eq!(snap_rename.staged.len(), 1);
        assert_eq!(snap_rename.staged[0].status, GitStatusKind::Renamed);
        assert_eq!(
            snap_rename.staged[0].path,
            PathBuf::from("renamed file.txt")
        );
        backend.commit("rename file").unwrap();

        std::fs::remove_file(dir.join("renamed file.txt")).unwrap();
        let repo_model = ScmRepository::from_git_cli(dir).unwrap();
        assert_eq!(repo_model.current_branch.name, "main");
        assert_eq!(repo_model.changes.len(), 1);
        assert_eq!(repo_model.changes[0].status, GitStatusKind::Deleted);
        assert_eq!(repo_model.commits.len(), 3);

        // 7. Detached HEAD handling
        run_git_helper(dir, &["checkout", "--detach", "HEAD"]);
        let snap_detached = backend.status().unwrap();
        assert_eq!(snap_detached.branch.name, "(detached)");
    }

    fn git_on_path() -> bool {
        let mut cmd = Command::new("git");
        cmd.arg("--version");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.output().is_ok_and(|o| o.status.success())
    }

    #[test]
    fn test_pure_git_parsers_branches_tags_stash_blame_relative_time() {
        // 1. Branches parser (local + remote + ahead/behind + symref skipped)
        let raw_branches = concat!(
            "*\x1frefs/heads/main\x1fmain\x1forigin/main\x1fahead 2, behind 1\x1fabcd123\x1ffeat: root\x1f\x1e",
            " \x1frefs/heads/dev\x1fdev\x1f\x1f\x1f1122334\x1fwip\x1f\x1e",
            " \x1frefs/remotes/origin/HEAD\x1forigin/HEAD\x1f\x1f\x1fabcd123\x1f\x1frefs/remotes/origin/main\x1e",
            " \x1frefs/remotes/origin/feature\x1forigin/feature\x1f\x1f\x1f5566778\x1fremote work\x1f\x1e"
        );
        let branches = parse_for_each_ref_branches(raw_branches);
        assert_eq!(branches.len(), 3);
        assert_eq!(branches[0].name, "main");
        assert!(branches[0].is_current);
        assert!(!branches[0].is_remote);
        assert_eq!(branches[0].upstream.as_deref(), Some("origin/main"));
        assert_eq!(branches[0].ahead, 2);
        assert_eq!(branches[0].behind, 1);
        assert_eq!(branches[1].name, "dev");
        assert!(!branches[1].is_current);
        assert!(branches[2].is_remote);
        assert_eq!(branches[2].name, "origin/feature");

        // 2. Tags parser
        let raw_tags = "v1.0.0\x1fabcd123\x1fRelease 1.0\x1ev0.1.0\x1f0011223\x1f\x1e";
        let tags = parse_git_tags(raw_tags);
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].name, "v1.0.0");
        assert_eq!(tags[0].message.as_deref(), Some("Release 1.0"));
        assert_eq!(tags[1].name, "v0.1.0");
        assert_eq!(tags[1].message, None);

        // 3. Stash list parser
        let raw_stash = "stash@{0}\x1fOn main: save work\x1estash@{1}\x1fWIP on dev: abc1234 draft\x1e";
        let stashes = parse_git_stash_list(raw_stash);
        assert_eq!(stashes.len(), 2);
        assert_eq!(stashes[0].index, 0);
        assert_eq!(stashes[0].branch.as_deref(), Some("main"));
        assert_eq!(stashes[0].message, "save work");
        assert_eq!(stashes[1].index, 1);
        assert_eq!(stashes[1].branch.as_deref(), Some("dev"));
        assert_eq!(stashes[1].message, "abc1234 draft");

        // 4. Blame porcelain parser (commit cache + uncommitted lines)
        let sha_a = "1111111111111111111111111111111111111111";
        let sha_zero = "0000000000000000000000000000000000000000";
        let raw_blame = format!(
            "{sha_a} 1 1 2\n\
             author Alice\n\
             author-mail <alice@example.com>\n\
             author-time 1700000000\n\
             summary initial commit\n\
             filename src/main.rs\n\
             \tfn main() {{\n\
             {sha_a} 2 2\n\
             \t\tprintln!(\"hi\");\n\
             {sha_zero} 3 3 1\n\
             author Not Committed Yet\n\
             author-mail <not.committed.yet>\n\
             author-time 1700000500\n\
             summary Version of src/main.rs from working tree\n\
             filename src/main.rs\n\
             \t}}\n"
        );
        let blame = parse_git_blame_porcelain(&raw_blame);
        assert_eq!(blame.len(), 3);
        assert_eq!(blame[0].line, 1);
        assert_eq!(blame[0].author, "Alice");
        assert_eq!(blame[0].summary, "initial commit");
        assert!(!blame[0].is_uncommitted);
        assert_eq!(blame[1].line, 2);
        assert_eq!(blame[1].author, "Alice");
        assert_eq!(blame[2].line, 3);
        assert!(blame[2].is_uncommitted);
        assert_eq!(blame[2].author, "Not Committed Yet");

        // 5. Relative time formatting
        assert_eq!(format_relative_time(1000, 1020), "just now");
        assert_eq!(format_relative_time(1000, 1180), "3 minutes ago");
        assert_eq!(format_relative_time(1000, 8200), "2 hours ago");
        assert_eq!(format_relative_time(1000, 1000 + 86_400 * 5), "5 days ago");
    }

    #[test]
    fn test_git_cli_backend_branches_tags_stash_blame_timeline_stages() {
        if !git_on_path() {
            return;
        }
        let temp = TempDirGuard::new("rustcode_git_p11_m2");
        let dir = &temp.0;

        run_git_helper(dir, &["init", "-b", "main"]);
        run_git_helper(dir, &["config", "user.name", "Alice"]);
        run_git_helper(dir, &["config", "user.email", "alice@example.com"]);
        run_git_helper(dir, &["config", "commit.gpgsign", "false"]);

        let backend = GitCliBackend::new(dir);
        let file = dir.join("app.rs");
        std::fs::write(&file, "fn main() {\n    let a = 1;\n}\n").unwrap();
        backend.stage(Path::new("app.rs")).unwrap();
        let c1 = backend.commit("initial app").unwrap();

        std::fs::write(&file, "fn main() {\n    let a = 1;\n    let b = 2;\n}\n").unwrap();
        backend.stage(Path::new("app.rs")).unwrap();
        let _c2 = backend.commit("add b").unwrap();

        // Branches: create, list, checkout, delete
        backend.create_branch("feature/test", true).unwrap();
        let branches = backend.list_branches().unwrap();
        assert!(branches.iter().any(|b| b.name == "main" && !b.is_current));
        assert!(branches.iter().any(|b| b.name == "feature/test" && b.is_current));
        backend.checkout("main").unwrap();
        assert_eq!(backend.current_branch().unwrap().name, "main");
        backend.delete_branch("feature/test", false).unwrap();
        assert!(!backend.list_branches().unwrap().iter().any(|b| b.name == "feature/test"));

        // Tags: create, list, delete
        backend.create_tag("v0.1.0", Some("First release")).unwrap();
        let tags = backend.list_tags().unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "v0.1.0");
        backend.delete_tag("v0.1.0").unwrap();
        assert!(backend.list_tags().unwrap().is_empty());

        // Stash: push (including untracked), list, apply, drop, pop
        std::fs::write(&file, "fn main() {\n    let a = 99;\n    let b = 2;\n}\n").unwrap();
        std::fs::write(dir.join("notes.txt"), "scratch\n").unwrap();
        backend.stash_push(Some("wip work"), true).unwrap();
        assert!(!dir.join("notes.txt").exists());
        let stashes = backend.stash_list().unwrap();
        assert_eq!(stashes.len(), 1);
        assert!(stashes[0].message.contains("wip work"));
        backend.stash_pop(0).unwrap();
        assert!(dir.join("notes.txt").exists());
        assert!(backend.stash_list().unwrap().is_empty());
        let _ = std::fs::remove_file(dir.join("notes.txt"));

        // Blame: committed + uncommitted lines
        std::fs::write(&file, "fn main() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n}\n").unwrap();
        let blame = backend.blame(Path::new("app.rs")).unwrap();
        assert_eq!(blame.len(), 5);
        assert_eq!(blame[0].author, "Alice");
        assert!(!blame[0].is_uncommitted);
        assert!(blame[3].is_uncommitted);
        assert_eq!(blame[3].author, "Not Committed Yet");

        // Restore clean working tree and test file_history + show_at_revision
        backend.discard(Path::new("app.rs")).unwrap();
        let history = backend.file_history(Path::new("app.rs"), 10).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].message, "add b");
        assert_eq!(history[1].message, "initial app");
        let old_src = backend.show_at_revision(&c1.hash, Path::new("app.rs")).unwrap().unwrap();
        assert!(!old_src.contains("let b = 2;"));

        // Conflict stages (:1:, :2:, :3:)
        backend.create_branch("theirs", true).unwrap();
        std::fs::write(&file, "fn main() {\n    let val = \"theirs\";\n}\n").unwrap();
        backend.stage(Path::new("app.rs")).unwrap();
        backend.commit("theirs edit").unwrap();

        backend.checkout("main").unwrap();
        std::fs::write(&file, "fn main() {\n    let val = \"ours\";\n}\n").unwrap();
        backend.stage(Path::new("app.rs")).unwrap();
        backend.commit("ours edit").unwrap();

        let mut merge_cmd = Command::new("git");
        merge_cmd.arg("-C").arg(dir).args(["merge", "theirs"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            merge_cmd.creation_flags(0x0800_0000);
        }
        let merge_out = merge_cmd.output().unwrap();
        assert!(!merge_out.status.success());

        let base_s = backend.show_stage(Path::new("app.rs"), 1).unwrap().unwrap();
        let ours_s = backend.show_stage(Path::new("app.rs"), 2).unwrap().unwrap();
        let theirs_s = backend.show_stage(Path::new("app.rs"), 3).unwrap().unwrap();
        assert!(base_s.contains("let a = 1;"));
        assert!(ours_s.contains("\"ours\""));
        assert!(theirs_s.contains("\"theirs\""));
    }

    #[test]
    fn test_git_cli_discover_init_unborn_head_subdir_and_missing_identity() {
        if !git_on_path() {
            return;
        }
        let temp = TempDirGuard::new("rustcode_git_issue3");
        let dir = &temp.0;
        let sub = dir.join("packages").join("app");
        std::fs::create_dir_all(&sub).unwrap();
        let nested_file = sub.join("lib.rs");
        std::fs::write(&nested_file, "pub fn one() {}\n").unwrap();

        // 1. Non-git dir, non-existent path, and file path must NOT report as a git repo
        assert!(GitCliBackend::discover(dir).unwrap().is_none());
        assert!(GitCliBackend::discover(&sub).unwrap().is_none());
        assert!(GitCliBackend::discover(&nested_file).unwrap().is_none());
        assert!(GitCliBackend::discover(dir.join("does_not_exist")).unwrap().is_none());
        assert!(matches!(
            GitCliBackend::discover_with_git_binary(dir, "definitely-missing-git-binary-xyz"),
            Err(GitError::GitNotFound)
        ));
        assert!(matches!(
            GitCliBackend::init_repo_with_git_binary(dir, "definitely-missing-git-binary-xyz"),
            Err(GitError::GitNotFound)
        ));

        // 2. Bare repository must NOT be detected as a working tree
        let bare = TempDirGuard::new("rustcode_git_bare");
        run_git_helper(&bare.0, &["init", "--bare"]);
        assert!(GitCliBackend::discover(&bare.0).unwrap().is_none());
        assert!(!GitCliBackend::new(&bare.0).is_git_repo());

        // 3. Initialize repository via GitCliBackend::init_repo
        let backend = GitCliBackend::init_repo(dir).unwrap();
        assert!(backend.is_git_repo());
        assert!(dir.join(".git").exists());

        // Inside `.git` itself must NOT report as a working tree
        assert!(GitCliBackend::discover(dir.join(".git")).unwrap().is_none());

        // Subdirectory discovery must resolve to the repository toplevel
        let discovered_from_sub = GitCliBackend::discover(&sub).unwrap().unwrap();
        assert_eq!(
            std::fs::canonicalize(discovered_from_sub.root()).unwrap(),
            std::fs::canonicalize(dir).unwrap()
        );

        // 4. Unborn HEAD must list individual untracked files inside subdirectories (-uall)
        let snap0 = backend.status().unwrap();
        assert!(snap0.head_oid.is_none());
        assert!(!snap0.branch.name.is_empty());
        assert_eq!(snap0.untracked.len(), 1);
        assert_eq!(snap0.untracked[0].path, PathBuf::from("packages/app/lib.rs"));

        // 5. Commit with nothing staged on unborn HEAD -> NothingToCommit
        run_git_helper(dir, &["config", "user.name", "RustCode Test"]);
        run_git_helper(dir, &["config", "user.email", "test@rustcode.local"]);
        run_git_helper(dir, &["config", "commit.gpgsign", "false"]);
        assert!(matches!(
            backend.commit("initial"),
            Err(GitError::NothingToCommit)
        ));

        // 6. Stage file on unborn HEAD, modify on disk, verify show_stage(0) and unstage(-f)
        let rel = Path::new("packages/app/lib.rs");
        backend.stage(rel).unwrap();
        std::fs::write(&nested_file, "pub fn two() {}\n").unwrap();
        assert_eq!(
            backend.show_stage(rel, 0).unwrap().as_deref(),
            Some("pub fn one() {}\n")
        );
        // Unstage must succeed even when index != worktree on unborn HEAD, without losing disk edit
        backend.unstage(rel).unwrap();
        assert_eq!(
            std::fs::read_to_string(&nested_file).unwrap(),
            "pub fn two() {}\n"
        );
        let snap_after_unstage = backend.status().unwrap();
        assert!(snap_after_unstage.staged.is_empty());
        assert_eq!(snap_after_unstage.untracked.len(), 1);

        // 7. Missing author identity returns clear MissingAuthorIdentity error
        backend.stage(rel).unwrap();
        run_git_helper(dir, &["config", "user.name", ""]);
        run_git_helper(dir, &["config", "user.email", ""]);
        assert!(matches!(
            backend.commit("should fail without author"),
            Err(GitError::MissingAuthorIdentity)
        ));
        assert!(is_missing_author_identity_error(
            "Author identity unknown\n*** Please tell me who you are."
        ));

        // 8. Restore valid identity and commit cleanly on unborn HEAD
        run_git_helper(dir, &["config", "user.name", "RustCode Test"]);
        run_git_helper(dir, &["config", "user.email", "test@rustcode.local"]);
        let c = backend.commit("initial commit").unwrap();
        assert_eq!(c.message, "initial commit");
        let snap_clean = backend.status().unwrap();
        assert!(snap_clean.head_oid.is_some());
        assert!(snap_clean.staged.is_empty());
        assert!(snap_clean.changes.is_empty());
        assert!(snap_clean.untracked.is_empty());
    }

    #[test]
    fn stage_buffer_ranges_stages_unsaved_buffer_preserving_mode_and_crlf() {
        let temp = TempDirGuard::new("rustcode_git_stage_buf_ranges");
        let dir = &temp.0;
        let backend = GitCliBackend::init_repo(dir).unwrap();
        run_git_helper(dir, &["config", "user.name", "RustCode Test"]);
        run_git_helper(dir, &["config", "user.email", "test@rustcode.local"]);
        run_git_helper(dir, &["config", "commit.gpgsign", "false"]);
        run_git_helper(dir, &["config", "core.autocrlf", "false"]);

        // 1. Tracked LF file: stage selected unsaved edits without touching disk.
        let code_rel = Path::new("code.rs");
        let disk_content = "line1\nline2\nline3\nline4\n";
        std::fs::write(dir.join(code_rel), disk_content).unwrap();
        backend.stage(code_rel).unwrap();
        backend.commit("init").unwrap();

        let unsaved_buf = "line1_edit\nline2\nunsaved_insert\nline3\nline4_edit\n";
        // Selecting unchanged line 2 ("line2") returns Ok(false) and leaves index unchanged.
        assert!(!backend
            .stage_buffer_ranges(code_rel, unsaved_buf, &[(2, 2)])
            .unwrap());
        assert_eq!(
            backend.show_stage(code_rel, 0).unwrap().as_deref(),
            Some(disk_content)
        );

        // Stage ONLY the newly inserted unsaved line 3 ("unsaved_insert").
        assert!(backend
            .stage_buffer_ranges(code_rel, unsaved_buf, &[(3, 3)])
            .unwrap());
        assert_eq!(
            backend.show_stage(code_rel, 0).unwrap().as_deref(),
            Some("line1\nline2\nunsaved_insert\nline3\nline4\n")
        );
        // Disk remains untouched!
        assert_eq!(std::fs::read_to_string(dir.join(code_rel)).unwrap(), disk_content);

        // Stage line 5 ("line4_edit") on top of the updated index.
        assert!(backend
            .stage_buffer_ranges(code_rel, unsaved_buf, &[(5, 5)])
            .unwrap());
        assert_eq!(
            backend.show_stage(code_rel, 0).unwrap().as_deref(),
            Some("line1\nline2\nunsaved_insert\nline3\nline4_edit\n")
        );

        // 2. Executable file mode (100755) is preserved in the index.
        let script_rel = Path::new("run.sh");
        std::fs::write(dir.join(script_rel), "#!/bin/sh\necho one\necho two\n").unwrap();
        backend.stage(script_rel).unwrap();
        run_git_helper(dir, &["update-index", "--chmod=+x", "run.sh"]);
        backend.commit("add exec script").unwrap();

        assert!(backend
            .stage_buffer_ranges(script_rel, "#!/bin/sh\necho ONE\necho two\n", &[(2, 2)])
            .unwrap());
        assert_eq!(
            backend.show_stage(script_rel, 0).unwrap().as_deref(),
            Some("#!/bin/sh\necho ONE\necho two\n")
        );
        let stage_out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["ls-files", "--stage", "--", "run.sh"])
            .output()
            .unwrap();
        let stage_line = String::from_utf8_lossy(&stage_out.stdout);
        assert!(
            stage_line.starts_with("100755 "),
            "expected executable mode 100755 preserved, got: {stage_line}"
        );

        // 3. CRLF tracked file preserves CRLF line endings when staging partial lines from memory.
        let crlf_rel = Path::new("crlf.txt");
        std::fs::write(dir.join(crlf_rel), "a\r\nb\r\nc\r\n").unwrap();
        backend.stage(crlf_rel).unwrap();
        backend.commit("add crlf").unwrap();

        assert!(backend
            .stage_buffer_ranges(crlf_rel, "a\r\nNEW1\r\nNEW2\r\nb\r\nc\r\n", &[(2, 2)])
            .unwrap());
        assert_eq!(
            backend.show_stage(crlf_rel, 0).unwrap().as_deref(),
            Some("a\r\nNEW1\r\nb\r\nc\r\n")
        );

        // 4. Untracked file stages selected lines directly into the index.
        let new_rel = Path::new("untracked.txt");
        std::fs::write(dir.join(new_rel), "disk_old\n").unwrap();
        assert!(backend
            .stage_buffer_ranges(new_rel, "first\nsecond\n", &[(1, 1)])
            .unwrap());
        assert_eq!(
            backend.show_stage(new_rel, 0).unwrap().as_deref(),
            Some("first\n")
        );
    }

    #[test]
    fn stage_buffer_ranges_equal_length_modified_block_stages_only_selected_lines() {
        if !git_on_path() {
            return;
        }
        let temp = TempDirGuard::new("rustcode_git_equal_len_stage");
        let dir = &temp.0;
        let backend = GitCliBackend::init_repo(dir).unwrap();
        run_git_helper(dir, &["config", "user.name", "RustCode Test"]);
        run_git_helper(dir, &["config", "user.email", "test@rustcode.local"]);
        run_git_helper(dir, &["config", "commit.gpgsign", "false"]);
        run_git_helper(dir, &["config", "core.autocrlf", "false"]);

        let file_rel = Path::new("block.rs");
        let disk_content = "alpha\nbeta\ngamma\n";
        std::fs::write(dir.join(file_rel), disk_content).unwrap();
        backend.stage(file_rel).unwrap();
        backend.commit("initial three lines").unwrap();

        // Change all 3 consecutive lines in memory (disk untouched); cursor on middle line only.
        let unsaved_buf = "ALPHA\nBETA\nGAMMA\n";
        assert!(backend
            .stage_buffer_ranges(file_rel, unsaved_buf, &[(2, 2)])
            .unwrap());
        assert_eq!(
            backend.show_stage(file_rel, 0).unwrap().as_deref(),
            Some("alpha\nBETA\ngamma\n")
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(file_rel)).unwrap(),
            disk_content
        );

        // Multi-cursor staging lines 1 and 3 on a fresh 3-line equal-length modified block.
        let multi_rel = Path::new("multi.rs");
        std::fs::write(dir.join(multi_rel), "one\ntwo\nthree\n").unwrap();
        backend.stage(multi_rel).unwrap();
        backend.commit("add multi").unwrap();

        assert!(backend
            .stage_buffer_ranges(multi_rel, "ONE\nTWO\nTHREE\n", &[(1, 1), (3, 3)])
            .unwrap());
        assert_eq!(
            backend.show_stage(multi_rel, 0).unwrap().as_deref(),
            Some("ONE\ntwo\nTHREE\n")
        );
    }

    #[test]
    fn read_only_remote_detection_and_branch_remote_resolution() {
        if !git_on_path() {
            return;
        }
        let temp = TempDirGuard::new("rustcode_git_ro_remote");
        let bare_dir = temp.0.join("origin.git");
        let repo_dir = temp.0.join("work");
        std::fs::create_dir_all(&bare_dir).unwrap();
        std::fs::create_dir_all(&repo_dir).unwrap();

        run_git_helper(&bare_dir, &["init", "--bare", "-b", "main"]);
        run_git_helper(&repo_dir, &["init", "-b", "main"]);
        run_git_helper(&repo_dir, &["config", "user.name", "RustCode Test"]);
        run_git_helper(&repo_dir, &["config", "user.email", "test@rustcode.local"]);
        run_git_helper(&repo_dir, &["config", "commit.gpgsign", "false"]);

        let backend = GitCliBackend::new(&repo_dir);
        let bare_url = bare_dir.to_string_lossy().into_owned();
        backend.add_remote("origin", &bare_url).unwrap();
        std::fs::write(repo_dir.join("README.md"), "hello\n").unwrap();
        backend.stage_all().unwrap();
        backend.commit("initial").unwrap();
        backend.publish(Some("origin"), Some("main"), None).unwrap();

        // Initially writable remote.
        let remotes = backend.list_remotes().unwrap();
        assert_eq!(backend.branch_remote("main").unwrap().as_deref(), Some("origin"));
        let active_remote = resolve_upstream_remote(
            backend.branch_remote("main").unwrap().as_deref(),
            Some("origin/main"),
            &remotes,
        )
        .expect("origin remote");
        assert!(!active_remote.is_read_only());

        // Disable pushes via `git remote set-url --push origin no_push`.
        run_git_helper(&repo_dir, &["remote", "set-url", "--push", "origin", "no_push"]);
        let remotes_ro = backend.list_remotes().unwrap();
        let ro_origin = resolve_upstream_remote(
            backend.branch_remote("main").unwrap().as_deref(),
            Some("origin/main"),
            &remotes_ro,
        )
        .expect("origin remote");
        assert_eq!(ro_origin.push_url, "no_push");
        assert!(ro_origin.is_read_only());

        // `git://` remote defaults its push URL to its fetch URL, so it is NOT read-only
        // (matching VS Code `Remote.isReadOnly`: only missing/empty or exact `"no_push"`).
        backend
            .add_remote("mirror", "git://example.invalid/repo.git")
            .unwrap();
        let remotes_with_mirror = backend.list_remotes().unwrap();
        let mirror = remotes_with_mirror
            .iter()
            .find(|r| r.name == "mirror")
            .expect("mirror remote");
        assert_eq!(mirror.push_url, "git://example.invalid/repo.git");
        assert!(!mirror.is_read_only());

        // Branch with slashes resolves configured remote via `git config branch.<branch>.remote`.
        backend.create_branch("feature/sub/topic", true).unwrap();
        run_git_helper(
            &repo_dir,
            &["config", "branch.feature/sub/topic.remote", "origin"],
        );
        assert_eq!(
            backend.branch_remote("feature/sub/topic").unwrap().as_deref(),
            Some("origin")
        );
    }
}
