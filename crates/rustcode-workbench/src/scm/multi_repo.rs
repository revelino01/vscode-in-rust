//! Multi-repository SCM state built on `rustcode_protocols::git::discover_repos`,
//! tracking per-repository status, remotes, ahead/behind, submodules, worktrees,
//! and incoming/outgoing commit graphs.

use rustcode_protocols::git::{
    discover_repos, CommitInfo, GitAheadBehind, GitBackend, GitCliBackend, GitGraphCommit,
    GitRemote, GitSubmoduleEntry, GitWorktreeEntry, ScmRepository,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Snapshot and live backend handle for one repository in a multi-repo workspace.
pub struct ScmRepoEntry {
    pub root: PathBuf,
    pub name: String,
    pub repo: ScmRepository,
    pub backend: Arc<dyn GitBackend>,
    pub ahead_behind: GitAheadBehind,
    pub remotes: Vec<GitRemote>,
    pub submodules: Vec<GitSubmoduleEntry>,
    pub worktrees: Vec<GitWorktreeEntry>,
    pub incoming_commits: Vec<CommitInfo>,
    pub outgoing_commits: Vec<CommitInfo>,
    pub commit_graph: Vec<GitGraphCommit>,
    pub expanded: bool,
}

impl ScmRepoEntry {
    pub fn from_backend(backend: Arc<dyn GitBackend>) -> Self {
        let root = backend.root().to_path_buf();
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| root.display().to_string());
        let mut entry = Self {
            root: root.clone(),
            name,
            repo: ScmRepository::empty(root),
            backend,
            ahead_behind: GitAheadBehind::default(),
            remotes: Vec::new(),
            submodules: Vec::new(),
            worktrees: Vec::new(),
            incoming_commits: Vec::new(),
            outgoing_commits: Vec::new(),
            commit_graph: Vec::new(),
            expanded: true,
        };
        entry.refresh();
        entry
    }

    pub fn refresh(&mut self) {
        let mut refreshed = ScmRepository::empty(&self.root);
        if refreshed.refresh_from_backend(self.backend.as_ref()).is_ok() {
            self.repo = refreshed;
        }
        self.ahead_behind = self.backend.ahead_behind(None, None).unwrap_or_default();
        self.remotes = self.backend.list_remotes().unwrap_or_default();
        self.submodules = self.backend.list_submodules().unwrap_or_default();
        self.worktrees = self.backend.list_worktrees().unwrap_or_default();
        self.incoming_commits = self.backend.incoming_commits(20).unwrap_or_default();
        self.outgoing_commits = self.backend.outgoing_commits(20).unwrap_or_default();
        self.commit_graph = self.backend.commit_graph(40, true).unwrap_or_default();
    }

    pub fn change_count(&self) -> usize {
        self.repo.staged.len() + self.repo.changes.len() + self.repo.untracked.len()
    }
}

/// Multi-repository selector and registry for workspaces containing nested or sibling Git repos.
#[derive(Default)]
pub struct ScmMultiRepoState {
    pub repos: Vec<ScmRepoEntry>,
    pub active_index: usize,
    pub collapsed: bool,
}

impl ScmMultiRepoState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Discover all Git repositories under `workspace_roots` (up to `max_depth`) using
    /// `rustcode_protocols::git::discover_repos`.
    pub fn discover(&mut self, workspace_roots: &[&Path], max_depth: usize, git_binary: &str) -> usize {
        let root_bufs: Vec<PathBuf> = workspace_roots.iter().map(|p| p.to_path_buf()).collect();
        let mut discovered_paths = Vec::new();
        if let Ok(found) = discover_repos(&root_bufs, max_depth) {
            for repo_root in found {
                if !discovered_paths.contains(&repo_root) {
                    discovered_paths.push(repo_root);
                }
            }
        }
        self.repos.clear();
        for repo_root in discovered_paths {
            let backend: Arc<dyn GitBackend> =
                Arc::new(GitCliBackend::with_git_binary(&repo_root, git_binary));
            self.repos.push(ScmRepoEntry::from_backend(backend));
        }
        self.active_index = 0;
        self.repos.len()
    }

    /// Register or replace a repository backend explicitly (useful for tests & multi-root adds).
    pub fn register_backend(&mut self, backend: Arc<dyn GitBackend>) -> usize {
        let root = backend.root().to_path_buf();
        if let Some(pos) = self.repos.iter().position(|r| r.root == root) {
            self.repos[pos] = ScmRepoEntry::from_backend(backend);
            pos
        } else {
            self.repos.push(ScmRepoEntry::from_backend(backend));
            self.repos.len() - 1
        }
    }

    pub fn select(&mut self, index: usize) -> bool {
        if index < self.repos.len() {
            self.active_index = index;
            true
        } else {
            false
        }
    }

    pub fn active(&self) -> Option<&ScmRepoEntry> {
        self.repos.get(self.active_index)
    }

    pub fn active_mut(&mut self) -> Option<&mut ScmRepoEntry> {
        self.repos.get_mut(self.active_index)
    }

    pub fn refresh_all(&mut self) {
        for r in &mut self.repos {
            r.refresh();
        }
    }

    pub fn total_changes(&self) -> usize {
        self.repos.iter().map(ScmRepoEntry::change_count).sum()
    }
}
