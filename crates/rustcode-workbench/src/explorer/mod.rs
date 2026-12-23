//! File tree model, row projection, Explorer CRUD, Contributed TreeViews, Outline,
//! Local History Timeline, and GPUI FileExplorerView.

pub mod extras;
pub mod local_history;
pub mod outline;

pub use extras::{
    parse_welcome_markdown, AutoRevealMode, DiagnosticCounts, ExplorerExtendedAction,
    ExplorerFilterState, ExplorerSortOrder, IndentGuidesMode, PermanentDeleteFallback,
    TreeItemCheckboxState, WelcomeLine,
};
pub use local_history::{LocalHistoryEntry, LocalHistoryStore};
pub use outline::{
    symbol_kind_codicon, OutlineRow, OutlineSectionState, OutlineSortOrder, OutlineSymbolNode,
};

use crate::hover::{
    is_hovered, push_list_hover, push_toolbar_hover, toolbar_hover_rect, HoverTarget,
    TooltipPlacement,
};
use crate::text_input::{TextInputRenderStyle, TextInputState};
use parking_lot::RwLock;
use rustcode_base::context_key::ContextKeyService;
use rustcode_ext_host::manifest::{ViewContribution, ViewWelcomeContribution};
use rustcode_ext_host::provider::{TreeItem, TreeItemCheckbox, TreeItemCollapsibleState};
use rustcode_ext_host::TreeViewOptionsMeta;
use rustcode_platform::accessibility::{AccessibleNode, AccessibleRole};
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::fs::{
    extract_enabled_globs, path_matches_any_glob, permanent_delete, OsTrashBackend, TrashBackend,
};
#[cfg(test)]
use rustcode_platform::fs::MockTrashBackend;
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, CursorShape, Edges, EventResult, FileIcons,
    FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect, Rgba, Scene, View,
    WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use rustcode_protocols::git::{format_relative_time_now, CommitInfo, GitStatusKind};
use rustcode_protocols::lsp::LspCommand;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use rustcode_platform::workspace_fs;

/// Directory levels loaded eagerly for remote workspace folders.
const REMOTE_EAGER_DEPTH: usize = 2;

/// Whether an entry exists without following symlinks (local) or at all (remote).
fn entry_exists(path: &Path) -> bool {
    if workspace_fs::is_mounted_path(path) {
        workspace_fs::exists(path)
    } else {
        std::fs::symlink_metadata(path).is_ok()
    }
}

/// Join a child name onto a directory, using `/` for remote paths.
fn join_entry(dir: &Path, name: &str) -> PathBuf {
    workspace_fs::join(dir, name)
}

/// Deepest folder nesting followed when copying.
const MAX_COPY_DEPTH: usize = 64;

/// `name`, or VS Code's `name copy`, `name copy 2`, ... when it is taken in `dir`.
fn free_destination(dir: &Path, name: &str) -> PathBuf {
    let plain = join_entry(dir, name);
    if !workspace_fs::exists(&plain) {
        return plain;
    }
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    let mut number = 1usize;
    loop {
        let suffix = if number == 1 {
            " copy".to_string()
        } else {
            format!(" copy {number}")
        };
        let candidate = join_entry(dir, &format!("{stem}{suffix}{extension}"));
        if !workspace_fs::exists(&candidate) {
            return candidate;
        }
        number += 1;
    }
}

/// Copy a file or folder to `destination`, which must not exist. Symbolic links are skipped.
fn copy_tree(source: &Path, destination: &Path, depth: usize) -> std::io::Result<()> {
    let is_link = !workspace_fs::is_mounted_path(source)
        && std::fs::symlink_metadata(source).is_ok_and(|m| m.file_type().is_symlink());
    if is_link || depth > MAX_COPY_DEPTH {
        return Ok(());
    }
    if workspace_fs::is_dir(source) {
        workspace_fs::create_dir_all(destination)?;
        for entry in workspace_fs::read_dir(source)? {
            let target = join_entry(destination, &entry.name);
            copy_tree(&entry.path, &target, depth + 1)?;
        }
        Ok(())
    } else {
        workspace_fs::write(destination, workspace_fs::read(source)?)
    }
}

/// `explorer.fileNesting.patterns`: parent pattern and the child patterns nested under it.
pub type NestingPatterns = Vec<(String, Vec<String>)>;

/// The part of `name` matched by the single `*` of `pattern`; for a literal pattern, the name
/// without its extension.
fn nesting_capture<'a>(pattern: &str, name: &'a str) -> Option<&'a str> {
    match pattern.split_once('*') {
        Some((prefix, suffix)) => name.strip_prefix(prefix)?.strip_suffix(suffix),
        None => (pattern == name).then(|| name.rsplit_once('.').map_or(name, |(stem, _)| stem)),
    }
}

/// Files of one folder, each with the siblings nested under it.
fn nest_siblings<'a>(
    siblings: &'a [FileTreeNode],
    patterns: &NestingPatterns,
) -> Vec<(&'a FileTreeNode, Vec<&'a FileTreeNode>)> {
    let mut nested: Vec<Vec<&FileTreeNode>> = vec![Vec::new(); siblings.len()];
    let mut taken = vec![false; siblings.len()];
    for (parent_index, parent) in siblings.iter().enumerate() {
        if parent.is_dir || taken[parent_index] {
            continue;
        }
        for (parent_pattern, child_patterns) in patterns {
            let Some(capture) = nesting_capture(parent_pattern, &parent.name) else {
                continue;
            };
            for child_pattern in child_patterns {
                let expected = child_pattern.replace("${capture}", capture);
                for (index, child) in siblings.iter().enumerate() {
                    let matches = match expected.split_once('*') {
                        Some(_) => nesting_capture(&expected, &child.name).is_some(),
                        None => child.name == expected,
                    };
                    if matches
                        && index != parent_index
                        && !child.is_dir
                        && !taken[index]
                        && nested[index].is_empty()
                    {
                        taken[index] = true;
                        nested[parent_index].push(child);
                    }
                }
            }
        }
    }
    siblings
        .iter()
        .zip(nested)
        .zip(taken)
        .filter(|(_, taken)| !taken)
        .map(|(pair, _)| pair)
        .collect()
}

/// `paths_equivalent`, rejecting different names first. The full comparison allocates and
/// the tree is flattened on every pointer move.
fn same_entry(a: &Path, b: &Path) -> bool {
    if let (Some(x), Some(y)) = (a.file_name(), b.file_name()) {
        if !x.eq_ignore_ascii_case(y) {
            return false;
        }
    }
    rustcode_platform::paths_equivalent(a, b)
}

const ROW_HEIGHT: f32 = 22.0;
/// VS Code keeps pinned rows within this share of the tree.
const STICKY_MAX_VIEW_RATIO: f32 = 0.4;

/// The ancestor VS Code looks at next: the one of `row` directly below `previous`, or the
/// outermost one. `depths` lists the tree's rows in pre-order.
fn ancestor_below(depths: &[usize], row: usize, previous: Option<usize>) -> Option<usize> {
    let mut current = row;
    while let Some(parent) = (0..current).rev().find(|&i| depths[i] < depths[current]) {
        if Some(parent) == previous {
            return Some(current);
        }
        current = parent;
    }
    previous.is_none().then_some(current)
}

/// Folders kept at the top of a tree scrolled by `scroll`, as VS Code's tree sticky scroll
/// does: `(row index, top within the view)`. A top moves up, under the row above it, as the
/// folder's last entry scrolls past.
fn sticky_rows(depths: &[usize], scroll: f32, view_height: f32, max_items: usize) -> Vec<(usize, f32)> {
    let mut sticky: Vec<(usize, f32)> = Vec::new();
    if scroll <= 0.0 || view_height <= 0.0 {
        return sticky;
    }
    let row_at = |y: f32| {
        let index = ((scroll + y) / ROW_HEIGHT).floor() as usize;
        (index < depths.len()).then_some(index)
    };
    let mut height = 0.0;
    let mut below = row_at(0.0);
    while let Some(row) = below {
        let previous = sticky.last().map(|&(index, _)| index);
        let Some(node) = ancestor_below(depths, row, previous) else {
            break;
        };
        let is_parent = depths.get(node + 1).is_some_and(|&next| next > depths[node]);
        // Nothing to pin for a plain row, or a folder that has not scrolled past yet.
        if (node == row && !is_parent) || scroll + height <= node as f32 * ROW_HEIGHT {
            break;
        }
        let end = (node + 1..depths.len())
            .find(|&i| depths[i] <= depths[node])
            .unwrap_or(depths.len());
        let subtree_bottom = end as f32 * ROW_HEIGHT - scroll;
        let top = if height + ROW_HEIGHT > subtree_bottom && height <= subtree_bottom {
            subtree_bottom - ROW_HEIGHT
        } else {
            height
        };
        sticky.push((node, top));
        height += ROW_HEIGHT;
        if sticky.len() > max_items {
            break;
        }
        below = row_at(top + ROW_HEIGHT);
    }
    let max_height = view_height * STICKY_MAX_VIEW_RATIO;
    let kept = sticky
        .iter()
        .enumerate()
        .position(|(i, &(_, top))| i >= max_items || top + ROW_HEIGHT > max_height)
        .unwrap_or(sticky.len());
    sticky.truncate(kept);
    sticky
}

/// Theme-driven git decoration colour (`gitDecoration.*` tokens).
fn git_color(status: GitStatusKind, theme: &WorkbenchThemeStyles) -> Rgba {
    match status {
        GitStatusKind::Modified => theme.git.modified,
        GitStatusKind::Added => theme.git.added,
        GitStatusKind::Untracked => theme.git.untracked,
        GitStatusKind::Renamed => theme.git.renamed,
        GitStatusKind::Deleted => theme.git.deleted,
        GitStatusKind::Conflicted => theme.git.conflicting,
    }
}

/// Folders that usually hold packages or build output, often thousands of entries.
/// They are shown like any folder but listed one level at a time, when opened.
const LAZY_FOLDER_NAMES: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "bower_components",
    ".venv",
    "venv",
    "__pycache__",
    ".gradle",
];

/// Whether `path` is, or is inside, a folder that is listed only when opened.
fn lists_lazily(path: &Path, root: &Path) -> bool {
    rustcode_platform::path_strip_prefix(path, root).is_some_and(|relative| {
        relative
            .components()
            .any(|part| LAZY_FOLDER_NAMES.contains(&part.as_os_str().to_string_lossy().as_ref()))
    })
}

/// The `.gitignore` rules of `dir`, when the listing shows it has one.
fn gitignore_for_dir(dir: &Path, has_file: bool) -> Option<ignore::gitignore::Gitignore> {
    if !has_file {
        return None;
    }
    let mut builder = ignore::gitignore::GitignoreBuilder::new(dir);
    let _ = builder.add(dir.join(".gitignore"));
    builder.build().ok().filter(|gi| !gi.is_empty())
}

/// Whether the innermost rule that matches `path` ignores it, as git decides.
fn ignored_by(rules: &[ignore::gitignore::Gitignore], path: &Path, is_dir: bool) -> bool {
    for gi in rules.iter().rev() {
        let found = gi.matched(path, is_dir);
        if found.is_ignore() {
            return true;
        }
        if found.is_whitelist() {
            return false;
        }
    }
    false
}

/// Add to `out` every loaded entry under `node` that git ignores. An ignored folder is
/// added on its own; what it holds counts as ignored with it.
fn collect_git_ignored(
    node: &FileTreeNode,
    rules: &mut Vec<ignore::gitignore::Gitignore>,
    out: &mut HashSet<PathBuf>,
) {
    let Some(children) = &node.children else {
        return;
    };
    let has_gitignore = children
        .iter()
        .any(|child| !child.is_dir && child.name == ".gitignore");
    let pushed = gitignore_for_dir(&node.path, has_gitignore).map(|gi| rules.push(gi));
    for child in children {
        if child.name == ".git" {
            continue;
        }
        if ignored_by(rules, &child.path, child.is_dir) {
            out.insert(child.path.clone());
        } else if child.is_dir {
            collect_git_ignored(child, rules, out);
        }
    }
    if pushed.is_some() {
        rules.pop();
    }
}

#[derive(Debug, Clone)]
pub struct FileTreeNode {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub children: Option<Vec<FileTreeNode>>,
    pub is_expanded: bool,
    pub is_symlink: bool,
    pub is_broken_symlink: bool,
    pub modified_time: Option<SystemTime>,
}

fn node_display_name(path: &Path) -> String {
    let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
    cleaned
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cleaned.to_string_lossy().into_owned())
}

fn file_extension_lower(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn sort_tree_children(children: &mut [FileTreeNode], sort_order: ExplorerSortOrder) {
    children.sort_by(|a, b| match sort_order {
        ExplorerSortOrder::Default | ExplorerSortOrder::FoldersNestsFiles => {
            if a.is_dir != b.is_dir {
                if a.is_dir {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            } else {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
                    .then_with(|| a.name.cmp(&b.name))
            }
        }
        ExplorerSortOrder::Mixed => a
            .name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.name.cmp(&b.name)),
        ExplorerSortOrder::FilesFirst => {
            if a.is_dir != b.is_dir {
                if a.is_dir {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                }
            } else {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
                    .then_with(|| a.name.cmp(&b.name))
            }
        }
        ExplorerSortOrder::Type => {
            if a.is_dir != b.is_dir {
                if a.is_dir {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            } else if !a.is_dir {
                file_extension_lower(&a.name)
                    .cmp(&file_extension_lower(&b.name))
                    .then_with(|| {
                        a.name
                            .to_ascii_lowercase()
                            .cmp(&b.name.to_ascii_lowercase())
                    })
            } else {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            }
        }
        ExplorerSortOrder::Modified => {
            if a.is_dir != b.is_dir {
                if a.is_dir {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            } else {
                b.modified_time
                    .cmp(&a.modified_time)
                    .then_with(|| {
                        a.name
                            .to_ascii_lowercase()
                            .cmp(&b.name.to_ascii_lowercase())
                    })
            }
        }
    });
}

impl FileTreeNode {
    pub fn new_file(path: PathBuf) -> Self {
        let name = node_display_name(&path);
        let (is_symlink, is_broken_symlink, modified_time) = Self::probe_local_meta(&path);
        Self {
            path,
            name,
            is_dir: false,
            children: None,
            is_expanded: false,
            is_symlink,
            is_broken_symlink,
            modified_time,
        }
    }

    pub fn new_dir(path: PathBuf) -> Self {
        let name = node_display_name(&path);
        let (is_symlink, is_broken_symlink, modified_time) = Self::probe_local_meta(&path);
        Self {
            path,
            name,
            is_dir: true,
            children: Some(Vec::new()),
            is_expanded: false,
            is_symlink,
            is_broken_symlink,
            modified_time,
        }
    }

    fn probe_local_meta(path: &Path) -> (bool, bool, Option<SystemTime>) {
        if workspace_fs::is_mounted_path(path) {
            return (false, false, None);
        }
        match std::fs::symlink_metadata(path) {
            Ok(sym_meta) => {
                let is_symlink = sym_meta.file_type().is_symlink();
                if is_symlink {
                    match std::fs::metadata(path) {
                        Ok(target_meta) => (true, false, target_meta.modified().ok()),
                        Err(_) => (true, true, sym_meta.modified().ok()),
                    }
                } else {
                    (false, false, sym_meta.modified().ok())
                }
            }
            Err(_) => (false, false, None),
        }
    }

    pub fn from_path(path: PathBuf) -> Self {
        Self::from_path_with_depth(path, 0, 15)
    }

    pub fn from_path_with_depth(path: PathBuf, depth: usize, max_depth: usize) -> Self {
        let mut visited = HashSet::new();
        let root_clone = path.clone();
        Self::from_path_with_options(
            path,
            &root_clone,
            depth,
            max_depth,
            &[],
            ExplorerSortOrder::Default,
            &mut visited,
        )
    }

    pub fn from_path_with_options(
        path: PathBuf,
        root_path: &Path,
        depth: usize,
        max_depth: usize,
        exclude_patterns: &[String],
        sort_order: ExplorerSortOrder,
        visited_dirs: &mut HashSet<PathBuf>,
    ) -> Self {
        let max_depth = if workspace_fs::is_mounted_path(&path) {
            max_depth.min(depth + REMOTE_EAGER_DEPTH)
        } else {
            max_depth
        };
        let (is_symlink, is_broken_symlink, modified_time) = Self::probe_local_meta(&path);
        if is_broken_symlink {
            return Self {
                name: node_display_name(&path),
                path,
                is_dir: false,
                children: None,
                is_expanded: false,
                is_symlink: true,
                is_broken_symlink: true,
                modified_time,
            };
        }
        if workspace_fs::is_dir(&path) {
            let mut node = Self::new_dir(path.clone());
            node.is_symlink = is_symlink;
            node.is_broken_symlink = false;
            node.modified_time = modified_time;
            if depth >= max_depth {
                return node;
            }
            // Symlink loop guard using canonicalized directory paths on local filesystems.
            let canon_key = if !workspace_fs::is_mounted_path(&path) {
                std::fs::canonicalize(&path).ok()
            } else {
                None
            };
            if let Some(ref key) = canon_key {
                if !visited_dirs.insert(key.clone()) {
                    // Symlink cycle detected — stop recursing cleanly.
                    return node;
                }
            }
            if let Ok(entries) = workspace_fs::read_dir(&path) {
                let roots = [root_path];
                let mut children = Vec::new();
                for entry in entries {
                    let p = entry.path;
                    if !exclude_patterns.is_empty()
                        && path_matches_any_glob(&p, &roots, exclude_patterns)
                    {
                        continue;
                    }
                    let (child_sym, child_broken, _) = Self::probe_local_meta(&p);
                    if child_broken {
                        let mut broken = Self::new_file(p);
                        broken.is_symlink = true;
                        broken.is_broken_symlink = true;
                        children.push(broken);
                    } else if (entry.kind == workspace_fs::WorkspaceEntryKind::Directory
                        || (child_sym && workspace_fs::is_dir(&p)))
                        && lists_lazily(&p, root_path)
                    {
                        // Listed when opened; see `FileExplorer::load_lazy_children`.
                        children.push(Self::new_dir(p));
                    } else if entry.kind == workspace_fs::WorkspaceEntryKind::Directory
                        || (child_sym && workspace_fs::is_dir(&p))
                    {
                        children.push(Self::from_path_with_options(
                            p,
                            root_path,
                            depth + 1,
                            max_depth,
                            exclude_patterns,
                            sort_order,
                            visited_dirs,
                        ));
                    } else {
                        children.push(Self::new_file(p));
                    }
                }
                sort_tree_children(&mut children, sort_order);
                node.children = Some(children);
            }
            if let Some(ref key) = canon_key {
                visited_dirs.remove(key);
            }
            node
        } else {
            Self::new_file(path)
        }
    }

    /// Recursively re-sort already loaded children according to `sort_order`.
    pub fn sort_recursive(&mut self, sort_order: ExplorerSortOrder) {
        if let Some(children) = &mut self.children {
            sort_tree_children(children, sort_order);
            for child in children {
                child.sort_recursive(sort_order);
            }
        }
    }
}

/// List `folder` again, keeping the subtrees already loaded.
fn reload_children_with_options(
    folder: &mut FileTreeNode,
    root_path: &Path,
    exclude_patterns: &[String],
    sort_order: ExplorerSortOrder,
) {
    let mut previous: std::collections::HashMap<PathBuf, FileTreeNode> = folder
        .children
        .take()
        .unwrap_or_default()
        .into_iter()
        .map(|child| (child.path.clone(), child))
        .collect();
    let mut visited = HashSet::new();
    let listed = FileTreeNode::from_path_with_options(
        folder.path.clone(),
        root_path,
        0,
        1,
        exclude_patterns,
        sort_order,
        &mut visited,
    )
    .children
    .unwrap_or_default();
    let mut next_children: Vec<FileTreeNode> = listed
        .into_iter()
        .map(|child| match previous.remove(&child.path) {
            Some(kept) if kept.is_dir == child.is_dir => kept,
            _ if child.is_dir => {
                let mut v = HashSet::new();
                FileTreeNode::from_path_with_options(
                    child.path,
                    root_path,
                    0,
                    15,
                    exclude_patterns,
                    sort_order,
                    &mut v,
                )
            }
            _ => child,
        })
        .collect();
    sort_tree_children(&mut next_children, sort_order);
    folder.children = Some(next_children);
}

#[derive(Debug, Clone)]
pub struct FileExplorer {
    pub roots: Vec<FileTreeNode>,
    pub expanded_paths: HashSet<PathBuf>,
    pub selected_path: Option<PathBuf>,
    /// Multi-selected paths (`Ctrl+Click` / `Shift+Click`).
    pub selected_paths: Vec<PathBuf>,
    /// Anchor path for `Shift+Click` range selection.
    pub selection_anchor: Option<PathBuf>,
    /// Active `files.exclude` glob patterns applied during directory enumeration & refresh.
    pub exclude_patterns: Vec<String>,
    /// Active `explorer.sortOrder`.
    pub sort_order: ExplorerSortOrder,
    /// Loaded entries that git ignores, drawn dimmed. Entries inside an ignored folder
    /// are not listed; see [`FileExplorer::is_git_ignored`].
    pub git_ignored: HashSet<PathBuf>,
}

impl Default for FileExplorer {
    fn default() -> Self {
        Self::new()
    }
}

impl FileExplorer {
    pub fn new() -> Self {
        Self {
            roots: Vec::new(),
            expanded_paths: HashSet::new(),
            selected_path: None,
            selected_paths: Vec::new(),
            selection_anchor: None,
            exclude_patterns: Vec::new(),
            sort_order: ExplorerSortOrder::Default,
            git_ignored: HashSet::new(),
        }
    }

    pub fn set_roots(&mut self, roots: Vec<FileTreeNode>) {
        self.roots = roots;
        self.load_expanded_lazy_folders();
        self.refresh_git_ignored();
    }

    /// List the open folders that are listed only when opened, after a rescan dropped them.
    fn load_expanded_lazy_folders(&mut self) {
        for path in self.expanded_folder_paths() {
            self.load_lazy_children(&path);
        }
    }

    /// Whether git ignores `path`, or a folder that holds it.
    pub fn is_git_ignored(&self, path: &Path) -> bool {
        !self.git_ignored.is_empty()
            && self
                .git_ignored
                .iter()
                .any(|ignored| rustcode_platform::path_starts_with(path, ignored))
    }

    /// Work out again which loaded entries git ignores, from the `.gitignore` files of each
    /// root's repository and `.git/info/exclude`.
    pub fn refresh_git_ignored(&mut self) {
        let mut ignored = HashSet::new();
        for root in &self.roots {
            if workspace_fs::is_mounted_path(&root.path) {
                continue;
            }
            let Some(repo) = root.path.ancestors().find(|dir| dir.join(".git").exists()) else {
                continue;
            };
            let mut rules = Vec::new();
            let mut exclude = ignore::gitignore::GitignoreBuilder::new(repo);
            let _ = exclude.add(repo.join(".git").join("info").join("exclude"));
            if let Ok(gi) = exclude.build() {
                rules.push(gi);
            }
            // Folders between the repository and the root keep their own rules.
            let between: Vec<&Path> = root
                .path
                .ancestors()
                .skip(1)
                .take_while(|dir| rustcode_platform::path_starts_with(dir, repo))
                .collect();
            for dir in between.into_iter().rev() {
                let has_file = dir.join(".gitignore").is_file();
                if let Some(gi) = gitignore_for_dir(dir, has_file) {
                    rules.push(gi);
                }
            }
            collect_git_ignored(root, &mut rules, &mut ignored);
        }
        self.git_ignored = ignored;
    }

    pub fn add_root(&mut self, root: FileTreeNode) {
        if !self.roots.iter().any(|r| r.path == root.path) {
            self.roots.push(root);
        }
    }

    pub fn remove_root(&mut self, path: &Path) {
        self.roots.retain(|r| r.path != path);
    }

    pub fn set_exclude_patterns(&mut self, patterns: Vec<String>) {
        self.exclude_patterns = patterns;
        self.refresh_from_disk();
    }

    /// Extract enabled `files.exclude` glob patterns from `ConfigurationService` and refresh tree.
    pub fn apply_files_exclude_from_config(&mut self, config: &ConfigurationService) {
        let patterns = config
            .get_value("files.exclude")
            .map(|v| extract_enabled_globs(&v))
            .unwrap_or_default();
        self.set_exclude_patterns(patterns);
    }

    pub fn set_sort_order(&mut self, order: ExplorerSortOrder) {
        self.sort_order = order;
        for root in &mut self.roots {
            root.sort_recursive(order);
        }
    }

    pub fn select_single(&mut self, path: PathBuf) {
        self.selected_path = Some(path.clone());
        self.selected_paths = vec![path.clone()];
        self.selection_anchor = Some(path);
    }

    /// Toggle `path` in multi-selection (`Ctrl+Click` / `Cmd+Click`).
    pub fn toggle_selection(&mut self, path: PathBuf) {
        if let Some(prev) = self.selected_path.clone() {
            if !self
                .selected_paths
                .iter()
                .any(|p| p == &prev || same_entry(p, &prev))
            {
                self.selected_paths = vec![prev];
            }
        }
        if let Some(idx) = self
            .selected_paths
            .iter()
            .position(|p| rustcode_platform::paths_equivalent(p, &path))
        {
            self.selected_paths.remove(idx);
            if self.selected_paths.is_empty() {
                self.selected_path = None;
            } else if self
                .selected_path
                .as_ref()
                .is_some_and(|s| rustcode_platform::paths_equivalent(s, &path))
            {
                self.selected_path = self.selected_paths.last().cloned();
            }
        } else {
            self.selected_paths.push(path.clone());
            self.selected_path = Some(path.clone());
            self.selection_anchor = Some(path);
        }
    }

    /// Select all rows in `visible_paths` inclusively between `selection_anchor` and `target` (`Shift+Click`).
    pub fn select_range(&mut self, visible_paths: &[PathBuf], target: &Path) {
        let Some(target_idx) = visible_paths
            .iter()
            .position(|p| rustcode_platform::paths_equivalent(p, target))
        else {
            self.select_single(target.to_path_buf());
            return;
        };
        let anchor_idx = self
            .selection_anchor
            .as_ref()
            .or(self.selected_path.as_ref())
            .and_then(|a| {
                visible_paths
                    .iter()
                    .position(|p| rustcode_platform::paths_equivalent(p, a))
            })
            .unwrap_or(target_idx);
        let (lo, hi) = if anchor_idx <= target_idx {
            (anchor_idx, target_idx)
        } else {
            (target_idx, anchor_idx)
        };
        self.selected_paths = visible_paths[lo..=hi].to_vec();
        self.selected_path = Some(visible_paths[target_idx].clone());
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(visible_paths[anchor_idx].clone());
        }
    }

    pub fn is_selected(&self, path: &Path) -> bool {
        if let Some(sp) = &self.selected_path {
            if sp == path || same_entry(sp, path) {
                return true;
            }
            // Only honor `selected_paths` when `selected_path` is consistent with it
            // (so callers directly assigning `model.selected_path = Some(...)` replace stale multi-selection).
            if self.selected_paths.len() > 1
                && self
                    .selected_paths
                    .iter()
                    .any(|s| s == sp || same_entry(s, sp))
            {
                return self
                    .selected_paths
                    .iter()
                    .any(|s| s == path || same_entry(s, path));
            }
            return false;
        }
        self.selected_paths
            .iter()
            .any(|s| s == path || same_entry(s, path))
    }

    pub fn selected_paths_or_single(&self) -> Vec<PathBuf> {
        if let Some(sp) = &self.selected_path {
            if self
                .selected_paths
                .iter()
                .any(|s| s == sp || same_entry(s, sp))
            {
                return self.selected_paths.clone();
            }
            return vec![sp.clone()];
        }
        self.selected_paths.clone()
    }

    pub fn sync_from_workspace(&mut self, ws: &crate::workspace::Workspace) {
        let mut new_roots = Vec::new();
        for folder in ws.folders() {
            let mut visited = HashSet::new();
            new_roots.push(FileTreeNode::from_path_with_options(
                folder.path.clone(),
                &folder.path,
                0,
                15,
                &self.exclude_patterns,
                self.sort_order,
                &mut visited,
            ));
        }
        self.set_roots(new_roots);
    }

    pub fn refresh_from_disk(&mut self) {
        if !self.roots.is_empty() {
            let excludes = self.exclude_patterns.clone();
            let sort_order = self.sort_order;
            let new_roots: Vec<FileTreeNode> = self
                .roots
                .iter()
                .map(|r| {
                    if workspace_fs::exists(&r.path) {
                        let mut visited = HashSet::new();
                        FileTreeNode::from_path_with_options(
                            r.path.clone(),
                            &r.path,
                            0,
                            15,
                            &excludes,
                            sort_order,
                            &mut visited,
                        )
                    } else {
                        r.clone()
                    }
                })
                .collect();
            self.set_roots(new_roots);
        }
    }

    /// Bring the tree up to date with changes reported at `paths`, rescanning only the
    /// folders where an entry came or went. A full rescan of a large project takes seconds.
    pub fn sync_paths<'a>(&mut self, paths: impl IntoIterator<Item = &'a PathBuf>) {
        let mut stale: HashSet<PathBuf> = HashSet::new();
        let mut rules_changed = false;
        let root_refs: Vec<PathBuf> = self.roots.iter().map(|r| r.path.clone()).collect();
        for path in paths {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            if name == ".gitignore" {
                rules_changed = true;
            }
            let root_slices: Vec<&Path> = root_refs.iter().map(PathBuf::as_path).collect();
            let excluded = !self.exclude_patterns.is_empty()
                && path_matches_any_glob(path, &root_slices, &self.exclude_patterns);
            if excluded || stale.contains(parent) {
                continue;
            }
            let Some(folder) = self.find_dir_mut(parent) else {
                continue;
            };
            let listed = folder
                .children
                .as_ref()
                .is_some_and(|c| c.iter().any(|child| child.path.file_name() == Some(name)));
            if listed != workspace_fs::exists(path) {
                stale.insert(parent.to_path_buf());
            }
        }
        let excludes = self.exclude_patterns.clone();
        let sort_order = self.sort_order;
        for dir in stale {
            let root_path = self
                .roots
                .iter()
                .find(|r| rustcode_platform::path_starts_with(&dir, &r.path))
                .map(|r| r.path.clone())
                .unwrap_or_else(|| dir.clone());
            if let Some(folder) = self.find_dir_mut(&dir) {
                reload_children_with_options(folder, &root_path, &excludes, sort_order);
            }
            rules_changed = true;
        }
        if rules_changed {
            self.refresh_git_ignored();
        }
    }

    fn find_dir_mut(&mut self, dir: &Path) -> Option<&mut FileTreeNode> {
        fn find<'a>(node: &'a mut FileTreeNode, dir: &Path) -> Option<&'a mut FileTreeNode> {
            if !node.is_dir || !rustcode_platform::path_starts_with(dir, &node.path) {
                return None;
            }
            if rustcode_platform::paths_equivalent(&node.path, dir) {
                return Some(node);
            }
            node.children
                .as_mut()?
                .iter_mut()
                .find_map(|child| find(child, dir))
        }
        self.roots.iter_mut().find_map(|root| find(root, dir))
    }

    pub fn toggle_expanded(&mut self, path: &PathBuf) {
        if self.expanded_paths.contains(path) {
            self.expanded_paths.remove(path);
        } else {
            self.expanded_paths.insert(path.clone());
            self.load_lazy_children(path);
        }
    }

    /// Open folders, parents first, so a saved session can bring them back.
    pub fn expanded_folder_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self.expanded_paths.iter().cloned().collect();
        paths.sort();
        paths
    }

    /// Open the folders of a saved session that still exist on disk.
    pub fn restore_expanded_folders(&mut self, paths: &[PathBuf]) {
        let mut sorted = paths.to_vec();
        sorted.sort_by_key(|p| p.components().count());
        for path in sorted {
            if workspace_fs::is_dir(&path) && !self.expanded_paths.contains(&path) {
                self.expanded_paths.insert(path.clone());
                self.load_lazy_children(&path);
            }
        }
    }

    /// Load the children of a folder that was not listed up front: one beyond the eager
    /// depth of a remote folder, or a package or build folder (see [`LAZY_FOLDER_NAMES`]).
    fn load_lazy_children(&mut self, target: &Path) {
        struct Listing<'a> {
            root: &'a Path,
            excludes: &'a [String],
            sort_order: ExplorerSortOrder,
        }
        fn visit(node: &mut FileTreeNode, target: &Path, listing: &Listing<'_>) -> Option<bool> {
            if rustcode_platform::paths_equivalent(&node.path, target) {
                if !node.is_dir || !node.children.as_ref().is_some_and(|c| c.is_empty()) {
                    return Some(false);
                }
                let loaded = if workspace_fs::is_mounted_path(target) {
                    FileTreeNode::from_path_with_depth(node.path.clone(), 0, 15)
                } else {
                    FileTreeNode::from_path_with_options(
                        node.path.clone(),
                        listing.root,
                        0,
                        15,
                        listing.excludes,
                        listing.sort_order,
                        &mut HashSet::new(),
                    )
                };
                let found = loaded.children.as_ref().is_some_and(|c| !c.is_empty());
                node.children = loaded.children;
                return Some(found);
            }
            if !rustcode_platform::path_starts_with(target, &node.path) {
                return None;
            }
            node.children
                .as_mut()?
                .iter_mut()
                .find_map(|c| visit(c, target, listing))
        }
        let excludes = std::mem::take(&mut self.exclude_patterns);
        let sort_order = self.sort_order;
        let mut loaded = false;
        for root in &mut self.roots {
            let root_path = root.path.clone();
            let listing = Listing {
                root: &root_path,
                excludes: &excludes,
                sort_order,
            };
            if let Some(found) = visit(root, target, &listing) {
                loaded = found;
                break;
            }
        }
        self.exclude_patterns = excludes;
        if loaded {
            self.refresh_git_ignored();
        }
    }

    pub fn is_root_path(&self, target: &Path) -> bool {
        self.roots
            .iter()
            .any(|r| rustcode_platform::paths_equivalent(&r.path, target))
    }

    pub fn find_node(&self, target: &Path) -> Option<&FileTreeNode> {
        fn find_in_node<'a>(node: &'a FileTreeNode, target: &Path) -> Option<&'a FileTreeNode> {
            if rustcode_platform::paths_equivalent(&node.path, target) {
                return Some(node);
            }
            if let Some(children) = &node.children {
                for child in children {
                    if let Some(found) = find_in_node(child, target) {
                        return Some(found);
                    }
                }
            }
            None
        }

        for root in &self.roots {
            if let Some(found) = find_in_node(root, target) {
                return Some(found);
            }
        }
        None
    }

    fn update_paths_after_rename(&mut self, old_path: &Path, new_path: &Path) {
        let mut updated_expanded = HashSet::with_capacity(self.expanded_paths.len());
        for p in self.expanded_paths.drain() {
            if rustcode_platform::paths_equivalent(&p, old_path) {
                updated_expanded.insert(new_path.to_path_buf());
            } else if let Some(suffix) = rustcode_platform::path_strip_prefix(&p, old_path) {
                updated_expanded.insert(new_path.join(suffix));
            } else {
                updated_expanded.insert(p);
            }
        }
        self.expanded_paths = updated_expanded;
    }

    fn remove_deleted_paths(&mut self, deleted_path: &Path) {
        self.expanded_paths.retain(|p| {
            !rustcode_platform::paths_equivalent(p, deleted_path)
                && !rustcode_platform::path_starts_with(p, deleted_path)
        });
        self.selected_paths.retain(|p| {
            !rustcode_platform::paths_equivalent(p, deleted_path)
                && !rustcode_platform::path_starts_with(p, deleted_path)
        });
        if let Some(sel) = &self.selected_path {
            if rustcode_platform::paths_equivalent(sel, deleted_path)
                || rustcode_platform::path_starts_with(sel, deleted_path)
            {
                self.selected_path = deleted_path.parent().map(Path::to_path_buf);
            }
        }
        if let Some(anc) = &self.selection_anchor {
            if rustcode_platform::paths_equivalent(anc, deleted_path)
                || rustcode_platform::path_starts_with(anc, deleted_path)
            {
                self.selection_anchor = self.selected_path.clone();
            }
        }
    }
}

/// Cross-platform validation for a single file or folder name entered in Explorer CRUD.
pub fn validate_entry_name(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() {
        return Err("Name cannot be empty");
    }
    if name == "." || name == ".." {
        return Err("Invalid name '.' or '..'");
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Err("Name cannot end with a space or dot");
    }
    if name.len() > 255 {
        return Err("Name is too long");
    }
    if name.chars().any(|c| {
        matches!(
            c,
            '/' | '\\' | '\0' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
        ) || c.is_control()
    }) {
        return Err("Name contains invalid characters");
    }

    let stem = name.split('.').next().unwrap_or(name);
    if matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err("Reserved device name");
    }

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplorerInputMode {
    None,
    NewFile {
        target_dir: PathBuf,
        buffer: String,
        error: Option<String>,
    },
    NewFolder {
        target_dir: PathBuf,
        buffer: String,
        error: Option<String>,
    },
    Rename {
        target_path: PathBuf,
        buffer: String,
        select_all: bool,
        error: Option<String>,
    },
    ConfirmDelete {
        target_path: PathBuf,
        is_dir: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplorerRow {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
    pub is_expanded: bool,
    pub is_selected: bool,
    /// A file with other files nested under it.
    pub has_nested: bool,
    pub is_symlink: bool,
    pub is_broken_symlink: bool,
    pub is_filter_match: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExplorerAction {
    OpenFile(PathBuf),
    ToggleDir(PathBuf),
    CreateFile(PathBuf),
    CreateFolder(PathBuf),
    Renamed {
        old_path: PathBuf,
        new_path: PathBuf,
    },
    Moved {
        from: PathBuf,
        to: PathBuf,
    },
    Deleted(PathBuf),
    ExpandContributedItem {
        view_id: String,
        element_id: String,
    },
    ExecuteContributedCommand {
        command: String,
        arguments: Vec<Value>,
    },
    SelectTimelineCommit {
        file_path: PathBuf,
        commit: CommitInfo,
    },
    /// An entry of the Open Editors section was clicked.
    ActivateEditor(String),
    CloseEditor(String),
    /// The `...` button of the title was clicked; the menu opens at this point.
    ShowViewMenu(Point),
}

/// A row of the Open Editors section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenEditorEntry {
    pub uri: String,
    pub name: String,
    pub dirty: bool,
    pub active: bool,
}

/// VS Code's default for `explorer.openEditors.visible`.
const MAX_OPEN_EDITOR_ROWS: usize = 9;

/// X offset of a tree row. The workspace folder is the section header, its children start
/// just inside it, and each level adds VS Code's default `workbench.tree.indent` of 8 px.
fn row_indent(depth: usize) -> f32 {
    if depth == 0 {
        4.0
    } else {
        12.0 + (depth - 1) as f32 * 8.0
    }
}

/// Path of the layout-only row that holds the name box of a new file or folder. No real
/// path holds a NUL.
const NEW_ENTRY_ROW_PATH: &str = "\0explorer-new-entry";

const CONTRIB_CHEVRON_WIDTH: f32 = 16.0;
const CONTRIB_CHECKBOX_SIZE: f32 = 14.0;
const CONTRIB_CHECKBOX_GAP: f32 = 6.0;

struct ContribItemRowLayout {
    chevron_rect: Rect,
    checkbox_rect: Option<Rect>,
    checkbox_hit_rect: Option<Rect>,
    label_x: f32,
}

fn layout_contrib_item_row(
    item_rect: Rect,
    depth: usize,
    has_checkbox: bool,
) -> ContribItemRowLayout {
    let max_indent = (item_rect.width() - 48.0).max(0.0);
    let indent_x = (item_rect.min_x() + (8.0 + depth as f32 * 14.0).min(max_indent))
        .min(item_rect.max_x());
    let chevron_rect = Rect::from_xywh(
        indent_x,
        item_rect.min_y(),
        CONTRIB_CHEVRON_WIDTH.min((item_rect.max_x() - indent_x).max(0.0)),
        item_rect.height(),
    )
    .clamp_to_bounds(item_rect);
    let mut cursor_x = (indent_x + CONTRIB_CHEVRON_WIDTH).min(item_rect.max_x());
    let (checkbox_rect, checkbox_hit_rect) = if has_checkbox {
        let side = CONTRIB_CHECKBOX_SIZE
            .min((item_rect.height() - 4.0).max(0.0))
            .min((item_rect.max_x() - cursor_x).max(0.0));
        let cb_y = item_rect.min_y() + ((item_rect.height() - side) * 0.5).max(0.0);
        let box_rect = Rect::from_xywh(cursor_x, cb_y, side, side).clamp_to_bounds(item_rect);
        let hit_min_x = (cursor_x - 2.0).max(item_rect.min_x());
        let hit_w = (side + 4.0).min((item_rect.max_x() - hit_min_x).max(0.0));
        let hit_rect = Rect::from_xywh(hit_min_x, item_rect.min_y(), hit_w, item_rect.height())
            .clamp_to_bounds(item_rect);
        cursor_x = (cursor_x + side + CONTRIB_CHECKBOX_GAP).min(item_rect.max_x());
        (Some(box_rect), Some(hit_rect))
    } else {
        (None, None)
    };
    ContribItemRowLayout {
        chevron_rect,
        checkbox_rect,
        checkbox_hit_rect,
        label_x: cursor_x,
    }
}

pub const TIMELINE_BUILTIN_VIEW_ID: &str = "__builtin__.timeline";
pub const OUTLINE_BUILTIN_VIEW_ID: &str = "__builtin__.outline";

#[derive(Debug, Clone)]
pub struct TimelineSectionState {
    pub collapsed: bool,
    pub file_path: Option<PathBuf>,
    pub commits: Vec<CommitInfo>,
    pub selected_hash: Option<String>,
    pub local_history: Vec<LocalHistoryEntry>,
    pub selected_history_id: Option<String>,
    pub show_local_history: bool,
    pub show_git_history: bool,
    /// Set by Open Timeline: the file shown, and the active editor's URI at that moment.
    /// The Timeline follows the active editor again once that changes.
    pub opened_for: Option<(PathBuf, Option<String>)>,
}

impl Default for TimelineSectionState {
    fn default() -> Self {
        Self {
            collapsed: true,
            file_path: None,
            commits: Vec::new(),
            selected_hash: None,
            local_history: Vec::new(),
            selected_history_id: None,
            show_local_history: true,
            show_git_history: true,
            opened_for: None,
        }
    }
}

// --- Contributed TreeView Model ---

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributedViewDescriptor {
    pub id: String,
    pub name: String,
    pub when: Option<String>,
}

impl From<ViewContribution> for ContributedViewDescriptor {
    fn from(v: ViewContribution) -> Self {
        Self {
            id: v.id,
            name: v.name,
            when: v.when,
        }
    }
}

impl From<&ViewContribution> for ContributedViewDescriptor {
    fn from(v: &ViewContribution) -> Self {
        Self {
            id: v.id.clone(),
            name: v.name.clone(),
            when: v.when.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContributedTreeNode {
    pub node_id: String,
    pub rpc_element_id: String,
    pub label: String,
    pub description: Option<String>,
    pub tooltip: Option<String>,
    pub collapsible_state: TreeItemCollapsibleState,
    pub command: Option<LspCommand>,
    pub resource_uri: Option<String>,
    pub checkbox_state: Option<TreeItemCheckbox>,
}

/// Extract a clean basename from a `resourceUri` (supporting Windows `C:\...`, POSIX `/...`, and `file:///` URIs).
pub fn basename_from_resource_uri(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    let without_qf = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    if let Some(last) = without_qf
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
    {
        return last.replace("%20", " ");
    }
    without_qf.to_string()
}

pub fn tree_item_display_label(item: &TreeItem) -> String {
    if !item.label.trim().is_empty() {
        return item.label.clone();
    }
    if let Some(uri) = &item.resource_uri {
        let base = basename_from_resource_uri(uri);
        if !base.is_empty() {
            return base;
        }
    }
    if let Some(id) = &item.id {
        if !id.trim().is_empty() {
            return id.clone();
        }
    }
    "Item".to_string()
}

/// Safely evaluate a VS Code `when` clause against `ContextKeyService`.
/// Malformed `when` clauses evaluate to `false` without panicking.
pub fn evaluate_when_clause(context_keys: &ContextKeyService, when: Option<&str>) -> bool {
    let Some(raw) = when else {
        return true;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    context_keys.evaluate_expr(trimmed)
}

#[derive(Debug, Clone)]
pub struct ContributedViewState {
    pub descriptor: ContributedViewDescriptor,
    pub visible: bool,
    pub has_provider: bool,
    pub collapsed: bool,
    pub root_items: Vec<ContributedTreeNode>,
    pub children_by_parent: HashMap<String, Vec<ContributedTreeNode>>,
    pub expanded_ids: HashSet<String>,
    pub user_collapsed_ids: HashSet<String>,
    pub selected_item_id: Option<String>,
    pub root_loaded: bool,
    pub loading_root: bool,
    pub loaded_parents: HashSet<String>,
    pub loading_parents: HashSet<String>,
    pub welcome_views: Vec<ViewWelcomeContribution>,
    pub options_meta: Option<TreeViewOptionsMeta>,
}

impl ContributedViewState {
    pub fn new(descriptor: ContributedViewDescriptor) -> Self {
        Self {
            descriptor,
            visible: true,
            has_provider: false,
            collapsed: false,
            root_items: Vec::new(),
            children_by_parent: HashMap::new(),
            expanded_ids: HashSet::new(),
            user_collapsed_ids: HashSet::new(),
            selected_item_id: None,
            root_loaded: false,
            loading_root: false,
            loaded_parents: HashSet::new(),
            loading_parents: HashSet::new(),
            welcome_views: Vec::new(),
            options_meta: None,
        }
    }

    pub fn active_welcome_contents(&self, context_keys: &ContextKeyService) -> Vec<String> {
        self.welcome_views
            .iter()
            .filter(|w| evaluate_when_clause(context_keys, w.when.as_deref()))
            .map(|w| w.contents.clone())
            .collect()
    }

    pub fn toggle_node_checkbox(&mut self, node_id: &str) -> Option<u8> {
        for node in &mut self.root_items {
            if node.node_id == node_id {
                if let Some(cb) = &mut node.checkbox_state {
                    cb.state = if cb.state == 0 { 1 } else { 0 };
                    return Some(cb.state);
                }
            }
        }
        for list in self.children_by_parent.values_mut() {
            for node in list {
                if node.node_id == node_id {
                    if let Some(cb) = &mut node.checkbox_state {
                        cb.state = if cb.state == 0 { 1 } else { 0 };
                        return Some(cb.state);
                    }
                }
            }
        }
        None
    }

    fn convert_items(
        view_id: &str,
        parent_key: Option<&str>,
        items: Vec<TreeItem>,
    ) -> Vec<ContributedTreeNode> {
        items
            .into_iter()
            .enumerate()
            .map(|(idx, item)| {
                let label = tree_item_display_label(&item);
                let explicit_id = item.id.clone().filter(|s| !s.trim().is_empty());
                let node_id = explicit_id.clone().unwrap_or_else(|| {
                    format!(
                        "__fallback:{}:{}:{}:{}",
                        view_id,
                        parent_key.unwrap_or("root"),
                        idx,
                        label
                    )
                });
                let rpc_element_id = explicit_id.unwrap_or_else(|| node_id.clone());
                ContributedTreeNode {
                    node_id,
                    rpc_element_id,
                    label,
                    description: item.description,
                    tooltip: item.tooltip,
                    collapsible_state: item.collapsible_state,
                    command: item.command,
                    resource_uri: item.resource_uri,
                    checkbox_state: item.checkbox_state,
                }
            })
            .collect()
    }

    pub fn set_root_items(&mut self, items: Vec<TreeItem>) -> Vec<(String, String)> {
        let converted = Self::convert_items(&self.descriptor.id, None, items);
        let mut auto_fetch = Vec::new();
        for node in &converted {
            if node.collapsible_state == TreeItemCollapsibleState::Expanded
                && !self.user_collapsed_ids.contains(&node.node_id)
            {
                self.expanded_ids.insert(node.node_id.clone());
                if !self.loaded_parents.contains(&node.node_id)
                    && !self.loading_parents.contains(&node.node_id)
                {
                    auto_fetch.push((node.node_id.clone(), node.rpc_element_id.clone()));
                }
            }
        }
        self.root_items = converted;
        self.root_loaded = true;
        self.loading_root = false;
        auto_fetch
    }

    pub fn set_child_items(
        &mut self,
        parent_node_id: &str,
        items: Vec<TreeItem>,
    ) -> Vec<(String, String)> {
        let converted = Self::convert_items(&self.descriptor.id, Some(parent_node_id), items);
        let mut auto_fetch = Vec::new();
        for node in &converted {
            if node.collapsible_state == TreeItemCollapsibleState::Expanded
                && !self.user_collapsed_ids.contains(&node.node_id)
            {
                self.expanded_ids.insert(node.node_id.clone());
                if !self.loaded_parents.contains(&node.node_id)
                    && !self.loading_parents.contains(&node.node_id)
                {
                    auto_fetch.push((node.node_id.clone(), node.rpc_element_id.clone()));
                }
            }
        }
        self.children_by_parent
            .insert(parent_node_id.to_string(), converted);
        self.loaded_parents.insert(parent_node_id.to_string());
        self.loading_parents.remove(parent_node_id);
        auto_fetch
    }

    pub fn invalidate_all(&mut self) {
        self.root_loaded = false;
        self.loading_root = false;
        self.children_by_parent.clear();
        self.loaded_parents.clear();
        self.loading_parents.clear();
    }

    pub fn invalidate_elements(&mut self, element_ids: &[String]) {
        if element_ids.is_empty() {
            self.invalidate_all();
            return;
        }
        for eid in element_ids {
            self.loaded_parents.remove(eid);
            self.loading_parents.remove(eid);
            self.children_by_parent.remove(eid);
        }
    }

    pub fn flattened_items(&self) -> Vec<(ContributedTreeNode, usize, bool)> {
        let mut out = Vec::new();
        let mut stack: Vec<(ContributedTreeNode, usize)> = Vec::new();
        let mut visited = HashSet::new();

        for item in self.root_items.iter().rev() {
            stack.push((item.clone(), 0));
        }

        while let Some((node, depth)) = stack.pop() {
            if !visited.insert(node.node_id.clone()) {
                continue;
            }
            let is_expanded = node.collapsible_state != TreeItemCollapsibleState::None
                && self.expanded_ids.contains(&node.node_id);
            out.push((node.clone(), depth, is_expanded));
            if is_expanded {
                if let Some(children) = self.children_by_parent.get(&node.node_id) {
                    for child in children.iter().rev() {
                        stack.push((child.clone(), depth + 1));
                    }
                }
            }
        }

        out
    }
}

#[derive(Debug, Default)]
pub struct ContributedTreesState {
    pub order: Vec<String>,
    pub views: HashMap<String, ContributedViewState>,
}

impl ContributedTreesState {
    pub fn sync_descriptors(
        &mut self,
        descriptors: Vec<ContributedViewDescriptor>,
        context_keys: &ContextKeyService,
        has_provider: impl Fn(&str) -> bool,
    ) {
        let mut new_order = Vec::with_capacity(descriptors.len());
        let mut seen = HashSet::new();
        for desc in descriptors {
            if !seen.insert(desc.id.clone()) {
                continue;
            }
            new_order.push(desc.id.clone());
            let visible = evaluate_when_clause(context_keys, desc.when.as_deref());
            let provider_ok = has_provider(&desc.id);
            let entry = self
                .views
                .entry(desc.id.clone())
                .or_insert_with(|| ContributedViewState::new(desc.clone()));
            entry.descriptor = desc;
            entry.visible = visible;
            entry.has_provider = provider_ok;
        }
        self.views.retain(|id, _| seen.contains(id));
        self.order = new_order;
    }

    pub fn visible_views(&self) -> Vec<&ContributedViewState> {
        self.order
            .iter()
            .filter_map(|id| self.views.get(id))
            .filter(|v| v.visible)
            .collect()
    }
}

pub type SharedContributedTrees = Arc<RwLock<ContributedTreesState>>;

#[derive(Debug, Clone)]
struct ContributedSectionLayout {
    view_id: String,
    view_name: String,
    collapsed: bool,
    selected_item_id: Option<String>,
    section_rect: Rect,
    header_rect: Rect,
    items: Vec<(ContributedTreeNode, usize, bool, Rect)>,
    welcome_lines: Vec<(WelcomeLine, Rect)>,
}

#[derive(Debug, Clone)]
struct ExplorerLayout {
    header_rect: Rect,
    menu_rect: Rect,
    open_header_rect: Rect,
    open_rows: Vec<(OpenEditorEntry, Rect)>,
    new_file_rect: Rect,
    new_folder_rect: Rect,
    refresh_rect: Rect,
    collapse_rect: Rect,
    filter_bar_rect: Option<Rect>,
    filter_mode_btn_rect: Option<Rect>,
    filter_close_btn_rect: Option<Rect>,
    inline_input_rect: Option<Rect>,
    inline_error_rect: Option<Rect>,
    confirm_rect: Option<Rect>,
    confirm_delete_btn_rect: Option<Rect>,
    confirm_cancel_btn_rect: Option<Rect>,
    file_tree_rect: Rect,
    /// Visible rows with the part of each that can be clicked.
    file_rows: Vec<(ExplorerRow, Rect)>,
    /// Where each of `file_rows` is drawn from; above its clickable part when cut off.
    row_tops: Vec<f32>,
    /// Leading rows of `file_rows` that stand for the section header: a single workspace
    /// folder, which always stays.
    header_rows: usize,
    /// Leading rows of `file_rows` that do not scroll: the header and sticky folders.
    pinned_rows: usize,
    /// Area the other rows scroll in.
    scroll_rect: Rect,
    total_rows: usize,
    contrib_sections: Vec<ContributedSectionLayout>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExplorerDragState {
    pub source_path: PathBuf,
    pub is_dir: bool,
    pub start_pos: Point,
    pub current_pos: Point,
    pub active: bool,
    /// Pressed on a folder pinned by sticky scroll.
    pub sticky: bool,
}

/// Draw a Codicon centred in `rect`.
fn draw_icon(
    scene: &mut Scene,
    name: &str,
    rect: Rect,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    if rect.width() <= 2.0 || rect.height() <= 2.0 {
        return;
    }
    let size = font.font_size * 1.1;
    let origin = Point::new(
        rect.min_x() + ((rect.width() - size) * 0.5).max(0.0),
        rect.min_y() + ((rect.height() - font.line_height) * 0.5).max(0.0),
    );
    let _ = push_label_glyph_runs(
        scene,
        &format!("$({name})"),
        origin,
        rect,
        font,
        size,
        theme.sidebar_fg,
        false,
        false,
        false,
    );
}

pub struct FileExplorerView {
    pub model: FileExplorer,
    pub last_action: Option<ExplorerAction>,
    pub last_extended_action: Option<ExplorerExtendedAction>,
    pub input_mode: ExplorerInputMode,
    pub inline_input_state: TextInputState,
    pub scroll_top: f32,
    pub contributed_trees: SharedContributedTrees,
    pub timeline: TimelineSectionState,
    pub outline: OutlineSectionState,
    pub local_history_store: Option<LocalHistoryStore>,
    pub context_keys: ContextKeyService,
    pub drag_state: Option<ExplorerDragState>,
    pub hovered_drop_dir: Option<PathBuf>,
    pub localizer: Localizer,
    last_bounds: RwLock<Rect>,
    last_font: RwLock<FontMetrics>,
    pub file_icons: FileIcons,
    /// Git status of changed files, by absolute path.
    pub git_decorations: HashMap<PathBuf, GitStatusKind>,
    /// Diagnostic error/warning counts per file path (bubbled up to ancestor folders).
    pub diagnostic_decorations: HashMap<PathBuf, DiagnosticCounts>,
    /// `files.enableTrash`: route deletions through OS Trash / Recycle Bin.
    pub enable_trash: bool,
    trash_backend: Arc<dyn TrashBackend>,
    /// Pending fallback permanent-delete confirmation when OS Trash fails.
    pub pending_permanent_delete_fallback: Option<PermanentDeleteFallback>,
    /// Interactive Explorer tree filter (`Ctrl+F`).
    pub filter: ExplorerFilterState,
    /// `explorer.autoReveal` (`True` / `False` / `FocusNoScroll`).
    pub auto_reveal: AutoRevealMode,
    /// `workbench.tree.renderIndentGuides`.
    pub render_indent_guides: IndentGuidesMode,
    /// Whether the pointer is currently hovering the file tree (used by `IndentGuidesMode::OnHover`).
    pub tree_hovered: bool,
    /// Pointer position while it rests over the Explorer (row and toolbar hover).
    pub hover_pos: Option<Point>,
    /// `explorer.compactFolders`: show chains of single child folders as one row.
    pub compact_folders: bool,
    /// `workbench.tree.enableStickyScroll`: keep parent folders at the top while scrolling.
    pub sticky_scroll: bool,
    /// `workbench.tree.stickyScrollMaxItemCount`.
    pub sticky_scroll_max: usize,
    /// Empty unless `explorer.fileNesting.enabled`.
    pub file_nesting: NestingPatterns,
    /// Copied or cut entries; `true` means cut.
    clipboard: Option<(Vec<PathBuf>, bool)>,
    /// File chosen with "Select for Compare", waiting for "Compare with Selected".
    pub compare_source: Option<PathBuf>,
    /// Open editors, set while the workbench renders.
    pub open_editors: RwLock<Vec<OpenEditorEntry>>,
    pub show_open_editors: bool,
    pub open_editors_collapsed: bool,
    /// Whether keyboard focus is currently placed inside the Open Editors section (`Ctrl+K E`).
    pub open_editors_focused: bool,
    /// Selected row index inside the Open Editors section while `open_editors_focused` is active.
    pub selected_open_editor_index: Option<usize>,
    pub show_folders: bool,
    pub show_outline: bool,
    pub show_timeline: bool,
}

impl Default for FileExplorerView {
    fn default() -> Self {
        Self::new(FileExplorer::new())
    }
}

impl FileExplorerView {
    pub fn new(model: FileExplorer) -> Self {
        #[cfg(test)]
        let default_trash: Arc<dyn TrashBackend> = Arc::new(MockTrashBackend::new());
        #[cfg(not(test))]
        let default_trash: Arc<dyn TrashBackend> = Arc::new(OsTrashBackend);

        Self {
            model,
            last_action: None,
            last_extended_action: None,
            input_mode: ExplorerInputMode::None,
            inline_input_state: TextInputState::new(),
            scroll_top: 0.0,
            contributed_trees: Arc::new(RwLock::new(ContributedTreesState::default())),
            timeline: TimelineSectionState::default(),
            outline: OutlineSectionState::new(),
            local_history_store: None,
            context_keys: ContextKeyService::new(),
            drag_state: None,
            hovered_drop_dir: None,
            localizer: Localizer::default(),
            last_bounds: RwLock::new(Rect::zero()),
            last_font: RwLock::new(FontMetrics::default_monospace()),
            file_icons: FileIcons::default(),
            git_decorations: HashMap::new(),
            diagnostic_decorations: HashMap::new(),
            enable_trash: true,
            trash_backend: default_trash,
            pending_permanent_delete_fallback: None,
            filter: ExplorerFilterState::default(),
            auto_reveal: AutoRevealMode::True,
            render_indent_guides: IndentGuidesMode::Always,
            tree_hovered: false,
            hover_pos: None,
            compact_folders: false,
            sticky_scroll: true,
            sticky_scroll_max: 7,
            file_nesting: Vec::new(),
            clipboard: None,
            compare_source: None,
            open_editors: RwLock::new(Vec::new()),
            show_open_editors: false,
            open_editors_collapsed: false,
            open_editors_focused: false,
            selected_open_editor_index: None,
            show_folders: true,
            show_outline: true,
            show_timeline: true,
        }
    }

    pub fn take_extended_action(&mut self) -> Option<ExplorerExtendedAction> {
        self.last_extended_action.take()
    }

    /// Show, expand, and focus the Open Editors section (`workbench.files.action.focusOpenEditorsView`).
    pub fn focus_open_editors(&mut self) {
        self.show_open_editors = true;
        self.open_editors_collapsed = false;
        self.open_editors_focused = true;
        let entries = self.open_editors.read();
        if entries.is_empty() {
            self.selected_open_editor_index = None;
        } else {
            let active = entries.iter().position(|e| e.active).unwrap_or(0);
            self.selected_open_editor_index = Some(active);
        }
    }

    pub fn set_trash_backend(&mut self, backend: Arc<dyn TrashBackend>) {
        self.trash_backend = backend;
    }

    /// Ensure production OS Trash backend is active (e.g. explicitly overriding test mock).
    pub fn use_os_trash_backend(&mut self) {
        self.trash_backend = Arc::new(OsTrashBackend);
    }

    pub fn is_input_active(&self) -> bool {
        !matches!(self.input_mode, ExplorerInputMode::None) || self.filter.active
    }

    pub fn open_filter(&mut self) {
        self.filter.open();
    }

    pub fn close_filter(&mut self) {
        self.filter.close();
    }

    pub fn toggle_filter_mode(&mut self) {
        self.filter.toggle_mode();
    }

    pub fn set_file_diagnostics(&mut self, path: PathBuf, errors: usize, warnings: usize) {
        if errors == 0 && warnings == 0 {
            self.diagnostic_decorations
                .retain(|p, _| !rustcode_platform::paths_equivalent(p, &path));
        } else {
            self.diagnostic_decorations
                .retain(|p, _| !rustcode_platform::paths_equivalent(p, &path));
            self.diagnostic_decorations
                .insert(path, DiagnosticCounts { errors, warnings });
        }
    }

    pub fn clear_diagnostics(&mut self) {
        self.diagnostic_decorations.clear();
    }

    /// Return diagnostic error/warning counts for a file or aggregated across all descendants
    /// of a folder (bubbling errors/warnings up to every ancestor folder).
    pub fn diagnostic_counts_for(&self, path: &Path, is_dir: bool) -> DiagnosticCounts {
        if self.diagnostic_decorations.is_empty() {
            return DiagnosticCounts::default();
        }
        if is_dir {
            let mut total = DiagnosticCounts::default();
            for (diag_path, counts) in &self.diagnostic_decorations {
                if rustcode_platform::path_starts_with(diag_path, path) {
                    total.add(*counts);
                }
            }
            total
        } else {
            self.diagnostic_decorations
                .get(path)
                .copied()
                .or_else(|| {
                    self.diagnostic_decorations
                        .iter()
                        .find(|(p, _)| rustcode_platform::paths_equivalent(p, path))
                        .map(|(_, c)| *c)
                })
                .unwrap_or_default()
        }
    }

    /// Reveal `path` in the Explorer tree honoring `explorer.autoReveal` (`True`, `False`, `FocusNoScroll`).
    /// Expands all ancestor folders up to the containing workspace root, selects `path`, and
    /// adjusts `scroll_top` when `auto_reveal == AutoRevealMode::True`.
    pub fn reveal_path(&mut self, path: &Path, bounds: Option<Rect>) -> bool {
        if self.auto_reveal == AutoRevealMode::False {
            return false;
        }
        let containing_root = self
            .model
            .roots
            .iter()
            .filter(|r| rustcode_platform::path_starts_with(path, &r.path))
            .max_by_key(|r| r.path.as_os_str().len())
            .map(|r| r.path.clone());
        let Some(root_path) = containing_root else {
            return false;
        };

        // Expand root and every ancestor directory between root and target path.
        self.model.expanded_paths.insert(root_path.clone());
        if let Some(rel) = rustcode_platform::path_strip_prefix(path, &root_path) {
            let mut cur = root_path;
            let comps: Vec<_> = rel.components().collect();
            for comp in comps.iter().take(comps.len().saturating_sub(1)) {
                cur.push(comp.as_os_str());
                self.model.expanded_paths.insert(cur.clone());
                self.model.load_lazy_children(&cur);
            }
        }
        self.model.select_single(path.to_path_buf());

        if self.auto_reveal == AutoRevealMode::True {
            let rows = self.flattened_rows();
            if let Some(row_idx) = rows
                .iter()
                .position(|r| rustcode_platform::paths_equivalent(&r.path, path))
            {
                let view_h = bounds
                    .or_else(|| {
                        let b = *self.last_bounds.read();
                        b.is_finite_positive().then_some(b)
                    })
                    .map(|b| (b.height() - 60.0).max(ROW_HEIGHT))
                    .unwrap_or(300.0);
                let row_top = (row_idx as f32) * ROW_HEIGHT;
                let row_bottom = row_top + ROW_HEIGHT;
                if row_top < self.scroll_top || row_bottom > self.scroll_top + view_h {
                    self.scroll_top = (row_top - view_h * 0.4).max(0.0);
                }
            }
        }
        self.open_editors_focused = false;
        true
    }

    pub fn set_timeline(&mut self, file_path: Option<PathBuf>, commits: Vec<CommitInfo>) {
        self.timeline.file_path = file_path;
        self.timeline.commits = commits;
        if let Some(ref sel) = self.timeline.selected_hash {
            if !self.timeline.commits.iter().any(|c| &c.hash == sel) {
                self.timeline.selected_hash = None;
            }
        }
        self.refresh_local_history();
    }

    /// Record a Local History snapshot on save and refresh the Timeline Local History entries.
    pub fn record_local_history_snapshot(
        &mut self,
        file_path: &Path,
        content: &str,
        source: Option<&str>,
    ) -> Result<LocalHistoryEntry, String> {
        let store = self
            .local_history_store
            .as_ref()
            .ok_or_else(|| "LocalHistoryStore is not configured".to_string())?;
        let entry = store.record_snapshot(file_path, content, source)?;
        if self
            .timeline
            .file_path
            .as_deref()
            .is_some_and(|p| rustcode_platform::paths_equivalent(p, file_path))
        {
            self.refresh_local_history();
        }
        Ok(entry)
    }

    /// Reload Local History entries for the currently tracked Timeline file path.
    pub fn refresh_local_history(&mut self) {
        if let (Some(store), Some(fp)) = (&self.local_history_store, &self.timeline.file_path) {
            self.timeline.local_history = store.list_entries(fp);
        } else {
            self.timeline.local_history.clear();
        }
    }

    /// Restore a Local History snapshot back to disk and emit `ExplorerExtendedAction::LocalHistoryRestored`.
    pub fn restore_local_history_entry(
        &mut self,
        entry: &LocalHistoryEntry,
    ) -> Result<String, String> {
        let store = self
            .local_history_store
            .as_ref()
            .ok_or_else(|| "LocalHistoryStore is not configured".to_string())?;
        let content = store.restore_snapshot(entry)?;
        self.refresh_local_history();
        self.last_extended_action = Some(ExplorerExtendedAction::LocalHistoryRestored {
            file_path: entry.file_path.clone(),
            entry: entry.clone(),
            content: content.clone(),
        });
        Ok(content)
    }

    /// Toggle a contributed TreeView item checkbox and emit `ExplorerExtendedAction::ContributedCheckboxChanged`.
    pub fn toggle_contributed_checkbox(
        &mut self,
        view_id: &str,
        node_id: &str,
    ) -> Option<TreeItemCheckboxState> {
        let (rpc_id, new_state) = {
            let mut guard = self.contributed_trees.write();
            let view = guard.views.get_mut(view_id)?;
            let raw = view.toggle_node_checkbox(node_id)?;
            let rpc = view
                .root_items
                .iter()
                .chain(view.children_by_parent.values().flatten())
                .find(|n| n.node_id == node_id)
                .map(|n| n.rpc_element_id.clone())
                .unwrap_or_else(|| node_id.to_string());
            (rpc, TreeItemCheckboxState::from_u8(raw))
        };
        self.last_extended_action = Some(ExplorerExtendedAction::ContributedCheckboxChanged {
            view_id: view_id.to_string(),
            element_id: rpc_id,
            state: new_state,
        });
        Some(new_state)
    }

    /// Collapse every folder below the workspace folders.
    pub fn collapse_folders(&mut self) {
        let roots: Vec<PathBuf> = self.model.roots.iter().map(|r| r.path.clone()).collect();
        self.model
            .expanded_paths
            .retain(|path| roots.contains(path));
    }

    pub fn flattened_rows(&self) -> Vec<ExplorerRow> {
        let filter_active = self.filter.active && !self.filter.query.trim().is_empty();
        let mut rows = Vec::new();
        for root in &self.model.roots {
            Self::flatten_node(
                root,
                0,
                &self.model.expanded_paths,
                &self.model,
                self.compact_folders,
                &self.file_nesting,
                filter_active.then_some(&self.filter),
                &mut rows,
            );
        }
        rows
    }

    fn subtree_matches_filter(node: &FileTreeNode, filter: &ExplorerFilterState) -> bool {
        if filter.matches_name(&node.name) {
            return true;
        }
        node.children
            .as_ref()
            .is_some_and(|kids| kids.iter().any(|k| Self::subtree_matches_filter(k, filter)))
    }

    #[allow(clippy::too_many_arguments)]
    fn flatten_node(
        node: &FileTreeNode,
        depth: usize,
        expanded_paths: &HashSet<PathBuf>,
        model: &FileExplorer,
        compact: bool,
        nesting: &NestingPatterns,
        active_filter: Option<&ExplorerFilterState>,
        rows: &mut Vec<ExplorerRow>,
    ) {
        if let Some(filter) = active_filter {
            if filter.filter_only && depth > 0 && !Self::subtree_matches_filter(node, filter) {
                return;
            }
        }

        // Follow single-folder chains (never the workspace root) and act on the deepest one.
        let mut node = node;
        let mut name = node.name.clone();
        if compact && depth > 0 && node.is_dir && active_filter.is_none() {
            while let Some([only]) = node.children.as_deref() {
                if !only.is_dir {
                    break;
                }
                name = format!("{name}/{}", only.name);
                node = only;
            }
        }
        let force_expand_for_filter = active_filter.is_some_and(|f| {
            f.filter_only
                && node.is_dir
                && node
                    .children
                    .as_ref()
                    .is_some_and(|kids| kids.iter().any(|k| Self::subtree_matches_filter(k, f)))
        });
        let is_expanded = force_expand_for_filter
            || expanded_paths.contains(&node.path)
            || expanded_paths.iter().any(|p| same_entry(p, &node.path));
        let is_selected = model.is_selected(&node.path);
        let is_filter_match = active_filter.is_some_and(|f| f.matches_name(&name));

        rows.push(ExplorerRow {
            path: node.path.clone(),
            name,
            is_dir: node.is_dir,
            depth,
            is_expanded,
            is_selected,
            has_nested: false,
            is_symlink: node.is_symlink,
            is_broken_symlink: node.is_broken_symlink,
            is_filter_match,
        });

        if node.is_dir && is_expanded {
            if let Some(children) = &node.children {
                let mut paired = nest_siblings(children, nesting);
                if model.sort_order == ExplorerSortOrder::FoldersNestsFiles {
                    paired.sort_by(|(a, a_nested), (b, b_nested)| {
                        let rank = |n: &FileTreeNode, has_kids: bool| {
                            if n.is_dir {
                                0u8
                            } else if has_kids {
                                1u8
                            } else {
                                2u8
                            }
                        };
                        rank(a, !a_nested.is_empty())
                            .cmp(&rank(b, !b_nested.is_empty()))
                            .then_with(|| {
                                a.name
                                    .to_ascii_lowercase()
                                    .cmp(&b.name.to_ascii_lowercase())
                            })
                    });
                }
                for (child, nested) in paired {
                    let row = rows.len();
                    Self::flatten_node(
                        child,
                        depth + 1,
                        expanded_paths,
                        model,
                        compact,
                        nesting,
                        active_filter,
                        rows,
                    );
                    if nested.is_empty() || row >= rows.len() {
                        continue;
                    }
                    rows[row].has_nested = true;
                    if !rows[row].is_expanded {
                        continue;
                    }
                    for file in nested {
                        Self::flatten_node(
                            file,
                            depth + 2,
                            expanded_paths,
                            model,
                            compact,
                            nesting,
                            active_filter,
                            rows,
                        );
                    }
                }
            }
        }
    }

    /// Whether Cut or Copy left entries to paste.
    pub fn can_paste(&self) -> bool {
        self.clipboard.is_some()
    }

    /// The selected folder, or the folder of the selected file (the workspace root otherwise).
    pub(crate) fn resolve_target_dir(&self) -> Option<PathBuf> {
        if let Some(sel) = &self.model.selected_path {
            let is_dir = self
                .model
                .find_node(sel)
                .map(|n| n.is_dir)
                .unwrap_or_else(|| sel.is_dir());
            if is_dir {
                return Some(sel.clone());
            }
            if let Some(parent) = sel.parent().filter(|p| !p.as_os_str().is_empty()) {
                return Some(parent.to_path_buf());
            }
        }
        self.model.roots.first().map(|r| r.path.clone())
    }

    /// Remember the selected entry (or all multi-selected entries) for pasting (Ctrl+C / Ctrl+X).
    pub fn copy_selected(&mut self, cut: bool) -> bool {
        let sources: Vec<PathBuf> = self
            .model
            .selected_paths_or_single()
            .into_iter()
            .filter(|p| !self.model.is_root_path(p) && workspace_fs::exists(p))
            .collect();
        if sources.is_empty() {
            return false;
        }
        self.clipboard = Some((sources, cut));
        true
    }

    /// Paste copied or cut entries into the selected folder (Ctrl+V). Existing entries are never overwritten.
    pub fn paste_entry(&mut self) -> bool {
        let Some((sources, cut)) = self.clipboard.clone() else {
            return false;
        };
        let Some(target_dir) = self.resolve_target_dir() else {
            return false;
        };
        let mut last_dest = None;
        let mut any_ok = false;
        for source in sources {
            if cut {
                if let Ok(dest) = self.move_entry(&source, &target_dir) {
                    last_dest = Some(dest);
                    any_ok = true;
                }
                continue;
            }
            if rustcode_platform::path_starts_with(&target_dir, &source) {
                continue;
            }
            let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let destination = free_destination(&target_dir, &name);
            if copy_tree(&source, &destination, 0).is_ok() {
                last_dest = Some(destination);
                any_ok = true;
            }
        }
        if any_ok {
            if cut {
                self.clipboard = None;
            } else {
                self.model.expanded_paths.insert(target_dir);
                self.model.refresh_from_disk();
                if let Some(dest) = last_dest {
                    self.model.select_single(dest);
                }
            }
        }
        any_ok
    }

    /// Move all currently selected non-root entries into `target_dir`.
    pub fn move_selected_entries(&mut self, target_dir: &Path) -> Vec<PathBuf> {
        let sources: Vec<PathBuf> = self
            .model
            .selected_paths_or_single()
            .into_iter()
            .filter(|p| !self.model.is_root_path(p))
            .collect();
        let mut moved = Vec::new();
        for src in sources {
            if let Ok(dest) = self.move_entry(&src, target_dir) {
                moved.push(dest);
            }
        }
        moved
    }

    /// Status shown on a row: the file's own, or "modified" for a folder with changes inside.
    fn decoration_for(&self, path: &Path, is_dir: bool) -> Option<GitStatusKind> {
        if is_dir {
            return self
                .git_decorations
                .keys()
                .any(|changed| rustcode_platform::path_starts_with(changed, path))
                .then_some(GitStatusKind::Modified);
        }
        self.git_decorations.get(path).copied().or_else(|| {
            self.git_decorations
                .iter()
                .find(|(changed, _)| rustcode_platform::paths_equivalent(changed, path))
                .map(|(_, status)| *status)
        })
    }

    /// Where the row of a new file or folder goes in `rows`, with its depth. VS Code puts a
    /// new folder first among its folder's children and a new file first among the files.
    fn new_entry_row_index(&self, rows: &[ExplorerRow]) -> Option<(usize, usize)> {
        let (target_dir, is_folder) = match &self.input_mode {
            ExplorerInputMode::NewFile { target_dir, .. } => (target_dir, false),
            ExplorerInputMode::NewFolder { target_dir, .. } => (target_dir, true),
            _ => return None,
        };
        let dir_index = rows.iter().position(|row| {
            row.is_dir
                && row.is_expanded
                && rustcode_platform::paths_equivalent(&row.path, target_dir)
        })?;
        let depth = rows[dir_index].depth;
        let files_first = matches!(
            self.model.sort_order,
            ExplorerSortOrder::Mixed | ExplorerSortOrder::FilesFirst
        );
        let mut index = dir_index + 1;
        if !is_folder && !files_first {
            while rows
                .get(index)
                .is_some_and(|row| row.depth > depth && (row.depth > depth + 1 || row.is_dir))
            {
                index += 1;
            }
        }
        Some((index, depth + 1))
    }

    /// X offset of a row's label from the row's left edge: indent, twistie and file icon.
    fn row_label_offset(&self, depth: usize) -> f32 {
        let arrows = if self.file_icons.hides_explorer_arrows() {
            4.0
        } else {
            18.0
        };
        let icon = if self.file_icons.enabled() {
            rustcode_platform::render::FILE_ICON_ADVANCE
        } else {
            0.0
        };
        row_indent(depth) + arrows + icon
    }

    /// Scroll so the row being edited (`row_index` in [`Self::flattened_rows`]) shows.
    fn scroll_row_into_view(&mut self, row_index: usize) {
        let view_h = {
            let b = *self.last_bounds.read();
            if b.is_finite_positive() {
                (b.height() - 60.0).max(ROW_HEIGHT)
            } else {
                300.0
            }
        };
        let top = row_index as f32 * ROW_HEIGHT;
        if top < self.scroll_top {
            self.scroll_top = top;
        } else if top + ROW_HEIGHT > self.scroll_top + view_h {
            self.scroll_top = (top + ROW_HEIGHT - view_h).max(0.0);
        }
    }

    /// Expand the folder a new entry goes in and bring its row into view.
    fn reveal_new_entry_row(&mut self) {
        let (ExplorerInputMode::NewFile { target_dir, .. }
        | ExplorerInputMode::NewFolder { target_dir, .. }) = &self.input_mode
        else {
            return;
        };
        let target_dir = target_dir.clone();
        self.model.expanded_paths.insert(target_dir.clone());
        self.model.load_lazy_children(&target_dir);
        let rows = self.flattened_rows();
        if let Some((index, _)) = self.new_entry_row_index(&rows) {
            self.scroll_row_into_view(index);
        }
    }

    pub fn start_new_file(&mut self) -> bool {
        let Some(target_dir) = self.resolve_target_dir() else {
            return false;
        };
        self.inline_input_state.reset_to_end("");
        self.input_mode = ExplorerInputMode::NewFile {
            target_dir,
            buffer: String::new(),
            error: None,
        };
        self.reveal_new_entry_row();
        true
    }

    pub fn start_new_folder(&mut self) -> bool {
        let Some(target_dir) = self.resolve_target_dir() else {
            return false;
        };
        self.inline_input_state.reset_to_end("");
        self.input_mode = ExplorerInputMode::NewFolder {
            target_dir,
            buffer: String::new(),
            error: None,
        };
        self.reveal_new_entry_row();
        true
    }

    pub fn start_rename(&mut self) -> bool {
        let Some(target_path) = self.model.selected_path.clone() else {
            return false;
        };
        if self.model.is_root_path(&target_path) {
            return false;
        }
        let existing_name = node_display_name(&target_path);
        self.inline_input_state.reset_to_end(&existing_name);
        select_rename_stem(&mut self.inline_input_state, &existing_name, target_path.is_dir());
        self.input_mode = ExplorerInputMode::Rename {
            target_path,
            buffer: existing_name,
            select_all: true,
            error: None,
        };
        true
    }

    /// Live-validate the current inline CRUD filename (`NewFile` / `NewFolder` / `Rename`),
    /// catching invalid characters, empty names, reserved names, and duplicate names.
    pub fn validate_inline_input(&mut self) -> Option<String> {
        let err = match &self.input_mode {
            ExplorerInputMode::NewFile { target_dir, buffer, .. }
            | ExplorerInputMode::NewFolder { target_dir, buffer, .. } => {
                if let Err(msg) = validate_entry_name(buffer) {
                    Some(msg.to_string())
                } else {
                    let candidate = join_entry(target_dir, buffer);
                    if entry_exists(&candidate) {
                        Some("Already exists".to_string())
                    } else {
                        None
                    }
                }
            }
            ExplorerInputMode::Rename {
                target_path, buffer, ..
            } => {
                if let Err(msg) = validate_entry_name(buffer) {
                    Some(msg.to_string())
                } else if let Some(parent) = target_path.parent() {
                    let candidate = join_entry(parent, buffer);
                    if !rustcode_platform::paths_equivalent(target_path, &candidate)
                        && entry_exists(&candidate)
                    {
                        Some("Already exists".to_string())
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        match &mut self.input_mode {
            ExplorerInputMode::NewFile { error, .. }
            | ExplorerInputMode::NewFolder { error, .. }
            | ExplorerInputMode::Rename { error, .. } => {
                *error = err.clone();
            }
            _ => {}
        }
        err
    }

    pub fn start_delete(&mut self) -> bool {
        let Some(target_path) = self.model.selected_path.clone() else {
            return false;
        };
        if self.model.is_root_path(&target_path) {
            return false;
        }
        self.pending_permanent_delete_fallback = None;
        let is_dir = self
            .model
            .find_node(&target_path)
            .map(|n| n.is_dir)
            .unwrap_or_else(|| target_path.is_dir());
        self.input_mode = ExplorerInputMode::ConfirmDelete {
            target_path,
            is_dir,
        };
        true
    }

    fn delete_single_path(&self, path: &Path, is_dir: bool) -> Result<(), String> {
        if workspace_fs::is_mounted_path(path) {
            let res = if is_dir || workspace_fs::is_dir(path) {
                workspace_fs::remove_dir_all(path)
            } else {
                workspace_fs::remove_file(path)
            };
            return res.map_err(|e| e.to_string());
        }
        if self.enable_trash {
            self.trash_backend
                .move_to_trash(path)
                .map_err(|e| e.to_string())
        } else {
            permanent_delete(path).map_err(|e| e.to_string())
        }
    }

    fn execute_confirm_delete(&mut self) -> bool {
        let ExplorerInputMode::ConfirmDelete {
            target_path,
            is_dir,
        } = self.input_mode.clone()
        else {
            return false;
        };

        // Gather all multi-selected non-root targets (defaulting to `target_path`).
        let mut targets: Vec<PathBuf> = self
            .model
            .selected_paths_or_single()
            .into_iter()
            .filter(|p| !self.model.is_root_path(p))
            .collect();
        if !targets
            .iter()
            .any(|p| rustcode_platform::paths_equivalent(p, &target_path))
        {
            targets.push(target_path.clone());
        }

        // Deduplicate and prune descendants whose ancestor directory is also selected,
        // so deleting the parent first does not cause NotFound errors on children.
        let mut deduped: Vec<PathBuf> = Vec::with_capacity(targets.len());
        for p in targets {
            if !deduped
                .iter()
                .any(|existing| rustcode_platform::paths_equivalent(existing, &p))
            {
                deduped.push(p);
            }
        }
        let targets: Vec<PathBuf> = deduped
            .iter()
            .filter(|p| {
                !deduped.iter().any(|other| {
                    !rustcode_platform::paths_equivalent(p, other)
                        && rustcode_platform::path_starts_with(p, other)
                })
            })
            .cloned()
            .collect();

        let mut deleted = Vec::new();
        let mut trash_failed = Vec::new();
        let mut last_error = String::new();

        for path in targets {
            let path_is_dir = if rustcode_platform::paths_equivalent(&path, &target_path) {
                is_dir
            } else {
                self.model
                    .find_node(&path)
                    .map(|n| n.is_dir)
                    .unwrap_or_else(|| workspace_fs::is_dir(&path))
            };
            match self.delete_single_path(&path, path_is_dir) {
                Ok(()) => {
                    self.model.remove_deleted_paths(&path);
                    deleted.push(path);
                }
                Err(err) => {
                    last_error = err;
                    trash_failed.push(path);
                }
            }
        }

        self.input_mode = ExplorerInputMode::None;
        if !deleted.is_empty() {
            self.model.refresh_from_disk();
            self.last_action = Some(ExplorerAction::Deleted(deleted[0].clone()));
            if deleted.len() > 1 {
                self.last_extended_action = Some(ExplorerExtendedAction::BulkDeleted(deleted));
            }
        }

        if !trash_failed.is_empty() && self.enable_trash {
            self.pending_permanent_delete_fallback = Some(PermanentDeleteFallback {
                paths: trash_failed.clone(),
                error: last_error.clone(),
            });
            self.last_extended_action = Some(ExplorerExtendedAction::TrashDeleteFailed {
                paths: trash_failed,
                error: last_error,
            });
            return false;
        }

        !self.last_action.is_none()
    }

    /// Execute confirmed permanent deletion after OS Trash failed.
    pub fn confirm_permanent_delete_fallback(&mut self) -> bool {
        let Some(fallback) = self.pending_permanent_delete_fallback.take() else {
            return false;
        };
        let mut deleted = Vec::new();
        for path in fallback.paths {
            let res = if workspace_fs::is_mounted_path(&path) {
                if workspace_fs::is_dir(&path) {
                    workspace_fs::remove_dir_all(&path).map_err(|e| e.to_string())
                } else {
                    workspace_fs::remove_file(&path).map_err(|e| e.to_string())
                }
            } else {
                permanent_delete(&path).map_err(|e| e.to_string())
            };
            if res.is_ok() {
                self.model.remove_deleted_paths(&path);
                deleted.push(path);
            }
        }
        if !deleted.is_empty() {
            self.model.refresh_from_disk();
            self.last_action = Some(ExplorerAction::Deleted(deleted[0].clone()));
            if deleted.len() > 1 {
                self.last_extended_action = Some(ExplorerExtendedAction::BulkDeleted(deleted));
            }
            true
        } else {
            false
        }
    }

    pub fn cancel_permanent_delete_fallback(&mut self) {
        self.pending_permanent_delete_fallback = None;
    }

    /// The name box lost focus: create or rename with a valid name, otherwise cancel, as
    /// VS Code does. Returns whether something was created or renamed.
    pub fn blur_inline_input(&mut self) -> bool {
        let buffer = match &self.input_mode {
            ExplorerInputMode::NewFile { buffer, .. }
            | ExplorerInputMode::NewFolder { buffer, .. }
            | ExplorerInputMode::Rename { buffer, .. } => buffer.clone(),
            _ => {
                self.input_mode = ExplorerInputMode::None;
                return false;
            }
        };
        if !buffer.trim().is_empty() && self.validate_inline_input().is_none() {
            let before = self.last_action.clone();
            self.submit_inline_input();
            if matches!(self.input_mode, ExplorerInputMode::None) {
                return self.last_action != before;
            }
        }
        self.input_mode = ExplorerInputMode::None;
        false
    }

    fn submit_inline_input(&mut self) {
        let mode = self.input_mode.clone();
        match mode {
            ExplorerInputMode::NewFile {
                target_dir, buffer, ..
            } => {
                if let Err(msg) = validate_entry_name(&buffer) {
                    self.input_mode = ExplorerInputMode::NewFile {
                        target_dir,
                        buffer,
                        error: Some(msg.to_string()),
                    };
                    return;
                }
                let new_path = join_entry(&target_dir, &buffer);
                if entry_exists(&new_path) {
                    self.input_mode = ExplorerInputMode::NewFile {
                        target_dir,
                        buffer,
                        error: Some("Already exists".to_string()),
                    };
                    return;
                }
                if let Err(e) = workspace_fs::write(&new_path, "") {
                    self.input_mode = ExplorerInputMode::NewFile {
                        target_dir,
                        buffer,
                        error: Some(e.to_string()),
                    };
                    return;
                }
                self.model.expanded_paths.insert(target_dir);
                self.model.refresh_from_disk();
                self.model.selected_path = Some(new_path.clone());
                self.input_mode = ExplorerInputMode::None;
                self.last_action = Some(ExplorerAction::CreateFile(new_path));
            }
            ExplorerInputMode::NewFolder {
                target_dir, buffer, ..
            } => {
                if let Err(msg) = validate_entry_name(&buffer) {
                    self.input_mode = ExplorerInputMode::NewFolder {
                        target_dir,
                        buffer,
                        error: Some(msg.to_string()),
                    };
                    return;
                }
                let new_path = join_entry(&target_dir, &buffer);
                if entry_exists(&new_path) {
                    self.input_mode = ExplorerInputMode::NewFolder {
                        target_dir,
                        buffer,
                        error: Some("Already exists".to_string()),
                    };
                    return;
                }
                if let Err(e) = workspace_fs::create_dir_all(&new_path) {
                    self.input_mode = ExplorerInputMode::NewFolder {
                        target_dir,
                        buffer,
                        error: Some(e.to_string()),
                    };
                    return;
                }
                self.model.expanded_paths.insert(target_dir);
                self.model.expanded_paths.insert(new_path.clone());
                self.model.refresh_from_disk();
                self.model.selected_path = Some(new_path.clone());
                self.input_mode = ExplorerInputMode::None;
                self.last_action = Some(ExplorerAction::CreateFolder(new_path));
            }
            ExplorerInputMode::Rename {
                target_path,
                buffer,
                ..
            } => {
                if let Err(msg) = validate_entry_name(&buffer) {
                    self.input_mode = ExplorerInputMode::Rename {
                        target_path,
                        buffer,
                        select_all: false,
                        error: Some(msg.to_string()),
                    };
                    return;
                }
                let old_name = node_display_name(&target_path);
                if buffer == old_name {
                    self.input_mode = ExplorerInputMode::None;
                    return;
                }
                let Some(parent) = target_path.parent() else {
                    self.input_mode = ExplorerInputMode::None;
                    return;
                };
                let new_path = join_entry(parent, &buffer);
                if !rustcode_platform::paths_equivalent(&target_path, &new_path)
                    && entry_exists(&new_path)
                {
                    self.input_mode = ExplorerInputMode::Rename {
                        target_path,
                        buffer,
                        select_all: false,
                        error: Some("Already exists".to_string()),
                    };
                    return;
                }
                if let Err(e) = workspace_fs::rename(&target_path, &new_path) {
                    self.input_mode = ExplorerInputMode::Rename {
                        target_path,
                        buffer,
                        select_all: false,
                        error: Some(e.to_string()),
                    };
                    return;
                }
                self.model.update_paths_after_rename(&target_path, &new_path);
                self.model.refresh_from_disk();
                self.model.selected_path = Some(new_path.clone());
                self.input_mode = ExplorerInputMode::None;
                self.last_action = Some(ExplorerAction::Renamed {
                    old_path: target_path,
                    new_path,
                });
            }
            ExplorerInputMode::None | ExplorerInputMode::ConfirmDelete { .. } => {}
        }
    }

    /// A click on the row for `path`, `x` being its offset from the left of the tree.
    fn click_row(&mut self, path: &Path, x: f32, sticky: bool) {
        let mut rows = self.flattened_rows();
        let Some(index) = rows.iter().position(|row| row.path == path) else {
            return;
        };
        if sticky {
            // Bring the folder into view just below the folders pinned above it.
            let header_rows = usize::from(self.model.roots.len() == 1);
            let mut depth = rows[index].depth;
            let mut ancestors = 0;
            for row in rows[header_rows..index].iter().rev() {
                if row.depth < depth {
                    depth = row.depth;
                    ancestors += 1;
                }
            }
            let above = ancestors.min(self.sticky_scroll_max);
            self.scroll_top = index.saturating_sub(header_rows + above) as f32 * ROW_HEIGHT;
        }
        let row = rows.swap_remove(index);
        let on_chevron = (row.is_dir || row.has_nested)
            && x >= row_indent(row.depth)
            && x < row_indent(row.depth) + 18.0;
        // A pinned row only toggles by its chevron; a folder in the tree by any part.
        if sticky && !on_chevron {
            return;
        }
        if on_chevron || row.is_dir {
            self.model.toggle_expanded(&row.path);
            self.last_action = Some(ExplorerAction::ToggleDir(row.path));
        } else {
            self.last_action = Some(ExplorerAction::OpenFile(row.path));
        }
    }

    pub fn clear_drag(&mut self) {
        self.drag_state = None;
        self.hovered_drop_dir = None;
    }

    pub fn take_active_drag(&mut self) -> Option<ExplorerDragState> {
        self.hovered_drop_dir = None;
        match self.drag_state.take() {
            Some(d) if d.active => Some(d),
            _ => None,
        }
    }

    /// Move `src` (file or folder) into `target_dir`, guarding against cycles and collisions.
    pub fn move_entry(&mut self, src: &Path, target_dir: &Path) -> Result<PathBuf, String> {
        if !workspace_fs::exists(src) {
            return Err("Source path does not exist".to_string());
        }
        if !workspace_fs::is_dir(target_dir) {
            return Err("Target path is not a directory".to_string());
        }
        if rustcode_platform::paths_equivalent(src, target_dir)
            || rustcode_platform::path_starts_with(target_dir, src)
        {
            return Err("Cannot move a directory into itself or a descendant".to_string());
        }
        let Some(file_name) = src.file_name() else {
            return Err("Source path has no file name".to_string());
        };
        let dest = join_entry(target_dir, &file_name.to_string_lossy());
        if rustcode_platform::paths_equivalent(src, &dest) {
            return Err("Source is already in the target directory".to_string());
        }
        if workspace_fs::exists(&dest) {
            return Err("Target destination already exists".to_string());
        }
        workspace_fs::rename(src, &dest).map_err(|e| format!("Failed moving entry: {e}"))?;
        self.model.update_paths_after_rename(src, &dest);
        self.model.expanded_paths.insert(target_dir.to_path_buf());
        self.model.refresh_from_disk();
        self.model.selected_path = Some(dest.clone());
        self.last_action = Some(ExplorerAction::Moved {
            from: src.to_path_buf(),
            to: dest.clone(),
        });
        Ok(dest)
    }

    pub fn entry_path_at_point(&self, bounds: Rect, pos: Point) -> Option<PathBuf> {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return None;
        }
        let font = self.last_font.read().clone();
        let layout = self.compute_layout(bounds, &font);
        layout
            .file_rows
            .into_iter()
            .find(|(_, r)| r.contains(pos))
            .map(|(row, _)| row.path)
    }

    fn resolve_drop_dir_at(&self, layout: &ExplorerLayout, pos: Point) -> Option<PathBuf> {
        for (row, r) in &layout.file_rows {
            if r.contains(pos) {
                return if row.is_dir {
                    Some(row.path.clone())
                } else {
                    row.path.parent().map(Path::to_path_buf)
                };
            }
        }
        if layout.file_tree_rect.contains(pos) {
            return self.model.roots.first().map(|r| r.path.clone());
        }
        None
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return CursorShape::Default;
        }
        let font = self.last_font.read().clone();
        let layout = self.compute_layout(bounds, &font);
        if layout.inline_input_rect.is_some_and(|r| r.contains(pos))
            || layout.filter_bar_rect.is_some_and(|r| r.contains(pos))
        {
            if layout.filter_mode_btn_rect.is_some_and(|r| r.contains(pos))
                || layout.filter_close_btn_rect.is_some_and(|r| r.contains(pos))
            {
                return CursorShape::Pointer;
            }
            return CursorShape::Text;
        }
        if layout.new_file_rect.contains(pos)
            || layout.new_folder_rect.contains(pos)
            || layout.menu_rect.contains(pos)
            || layout.refresh_rect.contains(pos)
            || layout.collapse_rect.contains(pos)
            || layout.open_header_rect.contains(pos)
            || layout.open_rows.iter().any(|(_, r)| r.contains(pos))
            || layout.confirm_delete_btn_rect.is_some_and(|r| r.contains(pos))
            || layout.confirm_cancel_btn_rect.is_some_and(|r| r.contains(pos))
            || layout.file_rows.iter().any(|(_, r)| r.contains(pos))
            || layout.contrib_sections.iter().any(|sec| {
                sec.header_rect.contains(pos)
                    || sec.items.iter().any(|(_, _, _, r)| r.contains(pos))
                    || sec
                        .welcome_lines
                        .iter()
                        .any(|(w, r)| matches!(w, WelcomeLine::Button { .. }) && r.contains(pos))
            })
        {
            return CursorShape::Pointer;
        }
        CursorShape::Default
    }

    /// The row or toolbar button under `pos`, with its tooltip (a row shows its full path).
    pub fn hover_target_at(&self, pos: Point, bounds: Rect) -> Option<HoverTarget> {
        if !bounds.contains(pos) || self.drag_state.is_some() {
            return None;
        }
        let font = self.last_font.read().clone();
        let layout = self.compute_layout(bounds, &font);
        let below = TooltipPlacement::Below;
        for (rect, key, tip) in [
            (layout.menu_rect, "menu", "Views and More Actions..."),
            (layout.new_file_rect, "new-file", "New File..."),
            (layout.new_folder_rect, "new-folder", "New Folder..."),
            (layout.refresh_rect, "refresh", "Refresh Explorer"),
            (layout.collapse_rect, "collapse", "Collapse Folders in Explorer"),
        ] {
            if rect.is_finite_positive() && rect.contains(pos) {
                return Some(
                    HoverTarget::new(format!("explorer:tool:{key}"), toolbar_hover_rect(rect))
                        .with_tooltip(tip, below),
                );
            }
        }
        if let Some((entry, rect)) = layout.open_rows.iter().find(|(_, r)| r.contains(pos)) {
            let mut target = HoverTarget::new(format!("explorer:open:{}", entry.uri), *rect);
            let path = rustcode_platform::file_uri_to_path(&entry.uri);
            if path.is_absolute() {
                target = target.with_tooltip(path.display().to_string(), below);
            }
            return Some(target);
        }
        if !layout.file_tree_rect.contains(pos) {
            return None;
        }
        layout
            .file_rows
            .iter()
            .find(|(_, r)| r.contains(pos))
            .map(|(row, rect)| {
                HoverTarget::new(format!("explorer:row:{}", row.path.display()), *rect)
                    .with_tooltip(row.path.display().to_string(), below)
            })
    }

    fn compute_layout(&self, bounds: Rect, _font: &FontMetrics) -> ExplorerLayout {
        let safe_bounds = if bounds.is_finite_positive() {
            bounds
        } else {
            return ExplorerLayout {
                header_rect: Rect::zero(),
                menu_rect: Rect::zero(),
                open_header_rect: Rect::zero(),
                open_rows: Vec::new(),
                new_file_rect: Rect::zero(),
                new_folder_rect: Rect::zero(),
                refresh_rect: Rect::zero(),
                collapse_rect: Rect::zero(),
                filter_bar_rect: None,
                filter_mode_btn_rect: None,
                filter_close_btn_rect: None,
                inline_input_rect: None,
                inline_error_rect: None,
                confirm_rect: None,
                confirm_delete_btn_rect: None,
                confirm_cancel_btn_rect: None,
                file_tree_rect: Rect::zero(),
                file_rows: Vec::new(),
                row_tops: Vec::new(),
                header_rows: 0,
                pinned_rows: 0,
                scroll_rect: Rect::zero(),
                total_rows: 0,
                contrib_sections: Vec::new(),
            };
        };

        let header_h = 28.0f32.min(safe_bounds.height());
        let header_rect = Rect::from_xywh(
            safe_bounds.min_x(),
            safe_bounds.min_y(),
            safe_bounds.width(),
            header_h,
        )
        .clamp_to_bounds(safe_bounds);

        let btn_h = 20.0f32.min(header_h);
        let btn_y = header_rect.min_y() + ((header_h - btn_h) * 0.5).max(0.0);
        let menu_rect = Rect::from_xywh(
            (header_rect.max_x() - 26.0).max(header_rect.min_x()),
            btn_y,
            22.0,
            btn_h,
        )
        .clamp_to_bounds(header_rect);

        let mut cur_y = header_rect.max_y();
        let mut filter_bar_rect = None;
        let mut filter_mode_btn_rect = None;
        let mut filter_close_btn_rect = None;
        let mut inline_input_rect = None;
        let mut inline_error_rect = None;
        let mut confirm_rect = None;
        let mut confirm_delete_btn_rect = None;
        let mut confirm_cancel_btn_rect = None;

        if self.filter.active && cur_y < safe_bounds.max_y() {
            let fh = 26.0f32.min((safe_bounds.max_y() - cur_y).max(0.0));
            let fr = Rect::from_xywh(safe_bounds.min_x(), cur_y, safe_bounds.width(), fh)
                .clamp_to_bounds(safe_bounds);
            let close_r = Rect::from_xywh((fr.max_x() - 22.0).max(fr.min_x()), fr.min_y() + 2.0, 20.0, (fh - 4.0).max(0.0))
                .clamp_to_bounds(fr);
            let mode_r = Rect::from_xywh((close_r.min_x() - 24.0).max(fr.min_x()), fr.min_y() + 2.0, 22.0, (fh - 4.0).max(0.0))
                .clamp_to_bounds(fr);
            filter_bar_rect = Some(fr);
            filter_mode_btn_rect = Some(mode_r);
            filter_close_btn_rect = Some(close_r);
            cur_y = fr.max_y();
        }

        match &self.input_mode {
            // New File, New Folder and Rename edit on the tree row itself; see below.
            ExplorerInputMode::NewFile { .. }
            | ExplorerInputMode::NewFolder { .. }
            | ExplorerInputMode::Rename { .. } => {}
            ExplorerInputMode::ConfirmDelete { .. } => {
                let ch = 44.0f32.min((safe_bounds.max_y() - cur_y).max(0.0));
                let cr = Rect::from_xywh(safe_bounds.min_x(), cur_y, safe_bounds.width(), ch)
                    .clamp_to_bounds(safe_bounds);
                let btn_row_h = 20.0f32.min((ch * 0.5).max(0.0));
                let btn_row_y = cr.min_y() + (ch - btn_row_h - 2.0).max(0.0);
                let bw = ((cr.width() - 18.0) * 0.5).clamp(0.0, 72.0);
                let del_r = Rect::from_xywh(cr.min_x() + 6.0, btn_row_y, bw, btn_row_h)
                    .clamp_to_bounds(cr);
                let cancel_r = Rect::from_xywh(del_r.max_x() + 6.0, btn_row_y, bw, btn_row_h)
                    .clamp_to_bounds(cr);
                confirm_rect = Some(cr);
                confirm_delete_btn_rect = Some(del_r);
                confirm_cancel_btn_rect = Some(cancel_r);
                cur_y = cr.max_y();
            }
            ExplorerInputMode::None if self.pending_permanent_delete_fallback.is_some() => {
                let ch = 50.0f32.min((safe_bounds.max_y() - cur_y).max(0.0));
                let cr = Rect::from_xywh(safe_bounds.min_x(), cur_y, safe_bounds.width(), ch)
                    .clamp_to_bounds(safe_bounds);
                let btn_row_h = 20.0f32.min((ch * 0.5).max(0.0));
                let btn_row_y = cr.min_y() + (ch - btn_row_h - 2.0).max(0.0);
                let bw = ((cr.width() - 18.0) * 0.5).clamp(0.0, 110.0);
                let del_r = Rect::from_xywh(cr.min_x() + 6.0, btn_row_y, bw, btn_row_h)
                    .clamp_to_bounds(cr);
                let cancel_r = Rect::from_xywh(del_r.max_x() + 6.0, btn_row_y, bw, btn_row_h)
                    .clamp_to_bounds(cr);
                confirm_rect = Some(cr);
                confirm_delete_btn_rect = Some(del_r);
                confirm_cancel_btn_rect = Some(cancel_r);
                cur_y = cr.max_y();
            }
            ExplorerInputMode::None => {}
        }

        let mut open_header_rect = Rect::zero();
        let mut open_rows = Vec::new();
        let entries = self.open_editors.read().clone();
        if self.show_open_editors && !entries.is_empty() {
            let section_row = |y: &mut f32| {
                let rect = Rect::from_xywh(safe_bounds.min_x(), *y, safe_bounds.width(), 22.0)
                    .clamp_to_bounds(safe_bounds);
                *y = rect.max_y();
                rect
            };
            open_header_rect = section_row(&mut cur_y);
            if !self.open_editors_collapsed {
                for entry in entries.into_iter().take(MAX_OPEN_EDITOR_ROWS) {
                    open_rows.push((entry, section_row(&mut cur_y)));
                }
            }
        }

        let body_rect = Rect::from_xywh(
            safe_bounds.min_x(),
            cur_y,
            safe_bounds.width(),
            (safe_bounds.max_y() - cur_y).max(0.0),
        )
        .clamp_to_bounds(safe_bounds);

        let mut all_file_rows = if self.show_folders {
            self.flattened_rows()
        } else {
            Vec::new()
        };
        // A new file or folder gets a row of its own under its folder, as in VS Code.
        let new_entry_index = self.new_entry_row_index(&all_file_rows);
        if let Some((index, depth)) = new_entry_index {
            all_file_rows.insert(
                index,
                ExplorerRow {
                    path: PathBuf::from(NEW_ENTRY_ROW_PATH),
                    name: String::new(),
                    is_dir: matches!(self.input_mode, ExplorerInputMode::NewFolder { .. }),
                    depth,
                    is_expanded: false,
                    is_selected: false,
                    has_nested: false,
                    is_symlink: false,
                    is_broken_symlink: false,
                    is_filter_match: false,
                },
            );
        }
        let row_h = ROW_HEIGHT;

        type ContribSnapshot = (
            String,
            String,
            bool,
            Option<String>,
            Vec<(ContributedTreeNode, usize, bool)>,
            Vec<WelcomeLine>,
        );
        let mut contrib_snapshots: Vec<ContribSnapshot> = {
            let guard = self.contributed_trees.read();
            guard
                .visible_views()
                .into_iter()
                .map(|v| {
                    let items = if v.collapsed {
                        Vec::new()
                    } else {
                        v.flattened_items()
                    };
                    let welcome = if !v.collapsed && items.is_empty() {
                        v.active_welcome_contents(&self.context_keys)
                            .iter()
                            .flat_map(|md| parse_welcome_markdown(md))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    (
                        v.descriptor.id.clone(),
                        v.descriptor.name.clone(),
                        v.collapsed,
                        v.selected_item_id.clone(),
                        items,
                        welcome,
                    )
                })
                .collect()
        };

        if self.show_outline {
            let flat_outline = if self.outline.collapsed {
                Vec::new()
            } else {
                // Only materialize rows that can fit inside `body_rect` (+ small slack so desired
                // height still triggers overflow splitting identically for large files).
                let max_visible_outline = ((body_rect.height().max(0.0) / row_h).ceil() as usize)
                    .saturating_add(4)
                    .max(16);
                let rows = self.outline.flattened_rows_limited(max_visible_outline);
                if rows.is_empty() {
                    vec![(
                        ContributedTreeNode {
                            node_id: "__outline_empty__".to_string(),
                            rpc_element_id: "__outline_empty__".to_string(),
                            label: "No symbols found".to_string(),
                            description: None,
                            tooltip: None,
                            collapsible_state: TreeItemCollapsibleState::None,
                            command: None,
                            resource_uri: None,
                            checkbox_state: None,
                        },
                        0usize,
                        false,
                    )]
                } else {
                    rows.into_iter()
                        .map(|r| {
                            let icon = symbol_kind_codicon(r.kind);
                            (
                                ContributedTreeNode {
                                    node_id: r.id.clone(),
                                    rpc_element_id: r.id,
                                    label: format!("$({icon}) {}", r.name),
                                    description: r.detail,
                                    tooltip: None,
                                    collapsible_state: if r.has_children {
                                        if r.is_expanded {
                                            TreeItemCollapsibleState::Expanded
                                        } else {
                                            TreeItemCollapsibleState::Collapsed
                                        }
                                    } else {
                                        TreeItemCollapsibleState::None
                                    },
                                    command: None,
                                    resource_uri: None,
                                    checkbox_state: None,
                                },
                                r.depth,
                                r.is_expanded,
                            )
                        })
                        .collect()
                }
            };
            contrib_snapshots.push((
                OUTLINE_BUILTIN_VIEW_ID.to_string(),
                "OUTLINE".to_string(),
                self.outline.collapsed,
                self.outline.selected_id.clone(),
                flat_outline,
                Vec::new(),
            ));
        }

        // Like Outline, the Timeline pane stays in place when the active editor has no file
        // (e.g. Settings), so the side bar layout does not jump.
        if self.show_timeline {
            let flat_items = if self.timeline.collapsed {
                Vec::new()
            } else {
                let mut entries: Vec<(ContributedTreeNode, usize, bool)> = Vec::new();
                if self.timeline.show_local_history {
                    for hist in &self.timeline.local_history {
                        let rel = format_relative_time_now(hist.timestamp_secs);
                        entries.push((
                            ContributedTreeNode {
                                node_id: format!("local_history:{}", hist.id),
                                rpc_element_id: hist.id.clone(),
                                label: format!("$(history) {}  •  Local History, {}", hist.label, rel),
                                description: Some(format!("Local History • {rel}")),
                                tooltip: Some(format!(
                                    "{} ({} bytes)",
                                    hist.label, hist.size_bytes
                                )),
                                collapsible_state: TreeItemCollapsibleState::None,
                                command: None,
                                resource_uri: None,
                                checkbox_state: None,
                            },
                            0usize,
                            false,
                        ));
                    }
                }
                if self.timeline.show_git_history {
                    for c in &self.timeline.commits {
                        let rel = format_relative_time_now(c.timestamp);
                        let short_msg = c.message.lines().next().unwrap_or(&c.message);
                        entries.push((
                            ContributedTreeNode {
                                node_id: c.hash.clone(),
                                rpc_element_id: c.hash.clone(),
                                label: format!("{}  •  {}, {}", short_msg, c.author, rel),
                                description: Some(format!("{} • {}", c.author, rel)),
                                tooltip: Some(format!("{}\n{}", c.hash, c.message)),
                                collapsible_state: TreeItemCollapsibleState::None,
                                command: None,
                                resource_uri: None,
                                checkbox_state: None,
                            },
                            0usize,
                            false,
                        ));
                    }
                }
                if entries.is_empty() {
                    let label = if self.timeline.file_path.is_some() {
                        "No commits yet"
                    } else {
                        "The active editor cannot provide timeline information."
                    };
                    entries.push((
                        ContributedTreeNode {
                            node_id: "__empty__".to_string(),
                            rpc_element_id: "__empty__".to_string(),
                            label: label.to_string(),
                            description: None,
                            tooltip: None,
                            collapsible_state: TreeItemCollapsibleState::None,
                            command: None,
                            resource_uri: None,
                            checkbox_state: None,
                        },
                        0usize,
                        false,
                    ));
                }
                entries
            };
            let selected_tl = self
                .timeline
                .selected_history_id
                .as_ref()
                .map(|id| format!("local_history:{id}"))
                .or_else(|| self.timeline.selected_hash.clone());
            contrib_snapshots.push((
                TIMELINE_BUILTIN_VIEW_ID.to_string(),
                "TIMELINE".to_string(),
                self.timeline.collapsed,
                selected_tl,
                flat_items,
                Vec::new(),
            ));
        }

        const COLLAPSED_SECTION_H: f32 = 24.0;
        let (file_tree_rect, contrib_rects) = if contrib_snapshots.is_empty() {
            (body_rect, Vec::new())
        } else {
            let file_desired = if self.show_folders {
                (all_file_rows.len().max(1) as f32) * row_h
            } else {
                0.0
            };
            let contrib_desired: Vec<(bool, f32)> = contrib_snapshots
                .iter()
                .map(|(_, _, collapsed, _, items, welcome)| {
                    if *collapsed {
                        (true, COLLAPSED_SECTION_H)
                    } else {
                        let rows = items.len().max(welcome.len()).max(1);
                        (false, COLLAPSED_SECTION_H + (rows as f32) * row_h + 6.0)
                    }
                })
                .collect();
            let collapsed_sum: f32 = contrib_desired
                .iter()
                .filter(|(collapsed, _)| *collapsed)
                .map(|(_, h)| *h)
                .sum();
            let expanded_count = contrib_desired
                .iter()
                .filter(|(collapsed, _)| !*collapsed)
                .count();
            let expanded_sum: f32 = contrib_desired
                .iter()
                .filter(|(collapsed, _)| !*collapsed)
                .map(|(_, h)| *h)
                .sum();
            let contrib_sum = collapsed_sum + expanded_sum;
            let total_h = body_rect.height();

            let (file_h, sec_heights): (f32, Vec<f32>) = if expanded_count == 0 {
                let fh = if self.show_folders {
                    (total_h - collapsed_sum).max(0.0)
                } else {
                    0.0
                };
                let heights = contrib_desired.iter().map(|(_, h)| *h).collect();
                (fh, heights)
            } else if file_desired + contrib_sum <= total_h {
                let heights = contrib_desired.iter().map(|(_, h)| *h).collect();
                (file_desired, heights)
            } else {
                let avail = (total_h - collapsed_sum).max(0.0);
                let fh = if self.show_folders {
                    let min_file_h = (avail * 0.25).min(avail);
                    let exp_alloc = expanded_sum.min(avail * 0.55);
                    (avail - exp_alloc)
                        .min(file_desired)
                        .max(min_file_h.min(file_desired))
                } else {
                    0.0
                };
                let rem_exp = (avail - fh).max(0.0);
                let per_exp = rem_exp / expanded_count as f32;
                let heights = contrib_desired
                    .iter()
                    .map(|(collapsed, h)| if *collapsed { *h } else { per_exp })
                    .collect();
                (fh, heights)
            };

            let ft_rect = Rect::from_xywh(
                body_rect.min_x(),
                body_rect.min_y(),
                body_rect.width(),
                file_h,
            )
            .clamp_to_bounds(body_rect);
            let mut sec_y = ft_rect.max_y();
            let mut rects = Vec::with_capacity(sec_heights.len());
            for sh in sec_heights {
                let sr = Rect::from_xywh(
                    body_rect.min_x(),
                    sec_y,
                    body_rect.width(),
                    sh.min((body_rect.max_y() - sec_y).max(0.0)),
                )
                .clamp_to_bounds(body_rect);
                sec_y = sr.max_y();
                rects.push(sr);
            }
            (ft_rect, rects)
        };

        let total_rows = all_file_rows.len();
        // Folders can collapse under a scrolled view, so the offset is limited here too.
        let max_scroll = (total_rows as f32 * row_h - file_tree_rect.height()).max(0.0);
        let scroll = self.scroll_top.clamp(0.0, max_scroll);
        // A single workspace folder is the section header; VS Code never scrolls it.
        let header_rows = usize::from(self.model.roots.len() == 1 && total_rows > 0);
        let view_top = (file_tree_rect.min_y() + header_rows as f32 * row_h)
            .min(file_tree_rect.max_y());
        let view_height = (file_tree_rect.max_y() - view_top).max(0.0);
        let sticky = if self.sticky_scroll {
            let depths: Vec<usize> = all_file_rows[header_rows..]
                .iter()
                .map(|row| row.depth)
                .collect();
            sticky_rows(&depths, scroll, view_height, self.sticky_scroll_max)
        } else {
            Vec::new()
        };

        let mut file_rows = Vec::new();
        let mut row_tops = Vec::new();
        let band = |from: f32, to: f32| {
            Rect::from_xywh(
                file_tree_rect.min_x(),
                from,
                file_tree_rect.width(),
                (to.min(file_tree_rect.max_y()) - from).max(0.0),
            )
        };
        if header_rows > 0 {
            let top = file_tree_rect.min_y();
            file_rows.push((all_file_rows[0].clone(), band(top, top + row_h)));
            row_tops.push(top);
        }
        let mut sticky_bottom = view_top;
        for (index, offset) in &sticky {
            let top = view_top + offset;
            // A row pushed up shows only below the row above it.
            let visible = band(top.max(sticky_bottom), top + row_h);
            sticky_bottom = sticky_bottom.max(visible.max_y());
            file_rows.push((all_file_rows[header_rows + index].clone(), visible));
            row_tops.push(top);
        }
        let pinned_rows = file_rows.len();
        let scroll_rect = band(
            sticky_bottom.min(file_tree_rect.max_y()),
            file_tree_rect.max_y(),
        );

        for (idx, row) in all_file_rows.into_iter().enumerate().skip(header_rows) {
            let row_y = file_tree_rect.min_y() - scroll + idx as f32 * row_h;
            if row_y + row_h <= scroll_rect.min_y() {
                continue;
            }
            if row_y >= file_tree_rect.max_y() {
                break;
            }
            file_rows.push((row, band(row_y.max(scroll_rect.min_y()), row_y + row_h)));
            row_tops.push(row_y);
        }

        // The edited row: the placeholder for a new entry, or the row being renamed.
        let edited_row = match &self.input_mode {
            ExplorerInputMode::NewFile { .. } | ExplorerInputMode::NewFolder { .. } => file_rows
                .iter()
                .position(|(row, _)| row.path.as_os_str() == NEW_ENTRY_ROW_PATH),
            ExplorerInputMode::Rename { target_path, .. } => file_rows
                .iter()
                .position(|(row, _)| rustcode_platform::paths_equivalent(&row.path, target_path)),
            _ => None,
        };
        if !matches!(
            self.input_mode,
            ExplorerInputMode::None | ExplorerInputMode::ConfirmDelete { .. }
        ) {
            let (row_x, row_top, depth) = match edited_row {
                Some(i) => (file_rows[i].1.min_x(), row_tops[i], file_rows[i].0.depth),
                // Not on screen (a filter hides it): edit over the top of the tree instead.
                None => (scroll_rect.min_x(), scroll_rect.min_y(), 1),
            };
            let input_x = (row_x + self.row_label_offset(depth) - 3.0)
                .min(file_tree_rect.max_x())
                .max(file_tree_rect.min_x());
            let input = Rect::from_xywh(
                input_x,
                row_top,
                (file_tree_rect.max_x() - 4.0 - input_x).max(0.0),
                row_h,
            );
            inline_input_rect = Some(input);
            let has_error = matches!(
                &self.input_mode,
                ExplorerInputMode::NewFile { error: Some(_), .. }
                    | ExplorerInputMode::NewFolder { error: Some(_), .. }
                    | ExplorerInputMode::Rename { error: Some(_), .. }
            );
            if has_error {
                // The message hangs under the box, over the rows below it.
                inline_error_rect = Some(Rect::from_xywh(
                    input.min_x(),
                    input.max_y(),
                    input.width(),
                    20.0,
                ));
            }
        }
        if let Some(i) = edited_row.filter(|_| new_entry_index.is_some()) {
            file_rows.remove(i);
            row_tops.remove(i);
        }

        let mut contrib_sections = Vec::with_capacity(contrib_snapshots.len());
        for (
            (view_id, view_name, collapsed, selected_item_id, flat_items, welcome_src),
            section_rect,
        ) in contrib_snapshots.into_iter().zip(contrib_rects)
        {
            let sec_header_h = 24.0f32.min(section_rect.height());
            let sec_header_rect = Rect::from_xywh(
                section_rect.min_x(),
                section_rect.min_y(),
                section_rect.width(),
                sec_header_h,
            )
            .clamp_to_bounds(section_rect);
            let sec_body_rect = Rect::from_xywh(
                section_rect.min_x(),
                sec_header_rect.max_y(),
                section_rect.width(),
                (section_rect.max_y() - sec_header_rect.max_y()).max(0.0),
            )
            .clamp_to_bounds(section_rect);

            let mut item_layouts = Vec::new();
            for (idx, (node, depth, is_expanded)) in flat_items.into_iter().enumerate() {
                let iy = sec_body_rect.min_y() + idx as f32 * row_h;
                if iy >= sec_body_rect.max_y() {
                    break;
                }
                let ir = Rect::from_xywh(
                    sec_body_rect.min_x(),
                    iy,
                    sec_body_rect.width(),
                    row_h.min((sec_body_rect.max_y() - iy).max(0.0)),
                )
                .clamp_to_bounds(sec_body_rect);
                item_layouts.push((node, depth, is_expanded, ir));
            }

            let mut welcome_lines = Vec::new();
            if item_layouts.is_empty() && !collapsed {
                let mut wy = sec_body_rect.min_y() + 4.0;
                for wline in welcome_src {
                    let lh: f32 = match &wline {
                        WelcomeLine::Button { .. } => 24.0,
                        WelcomeLine::Text(_) => 20.0,
                    };
                    if wy >= sec_body_rect.max_y() {
                        break;
                    }
                    let wr = Rect::from_xywh(
                        sec_body_rect.min_x() + 10.0,
                        wy,
                        (sec_body_rect.width() - 20.0).max(0.0),
                        lh.min((sec_body_rect.max_y() - wy).max(0.0)),
                    )
                    .clamp_to_bounds(sec_body_rect);
                    welcome_lines.push((wline, wr));
                    wy += lh + 4.0;
                }
            }

            contrib_sections.push(ContributedSectionLayout {
                view_id,
                view_name,
                collapsed,
                selected_item_id,
                section_rect,
                header_rect: sec_header_rect,
                items: item_layouts,
                welcome_lines,
            });
        }

        // New File, New Folder, Refresh and Collapse sit on the workspace folder's row.
        let root_row = file_rows
            .iter()
            .find(|(row, _)| row.depth == 0)
            .map(|(_, rect)| *rect);
        let button = |slot: f32| {
            root_row.map_or_else(Rect::zero, |row| {
                Rect::from_xywh(
                    row.max_x() - 6.0 - 22.0 * slot,
                    row.min_y() + 1.0,
                    20.0,
                    (row.height() - 2.0).max(0.0),
                )
                .clamp_to_bounds(row)
            })
        };
        let new_file_rect = button(4.0);
        let new_folder_rect = button(3.0);
        let refresh_rect = button(2.0);
        let collapse_rect = button(1.0);

        ExplorerLayout {
            header_rect,
            menu_rect,
            open_header_rect,
            open_rows,
            new_file_rect,
            new_folder_rect,
            refresh_rect,
            collapse_rect,
            filter_bar_rect,
            filter_mode_btn_rect,
            filter_close_btn_rect,
            inline_input_rect,
            inline_error_rect,
            confirm_rect,
            confirm_delete_btn_rect,
            confirm_cancel_btn_rect,
            file_tree_rect,
            file_rows,
            row_tops,
            header_rows,
            pinned_rows,
            scroll_rect,
            total_rows,
            contrib_sections,
        }
    }

    pub fn accessibility_nodes(&self, bounds: Rect, font: &FontMetrics) -> Vec<AccessibleNode> {
        let layout = self.compute_layout(bounds, font);
        let mut nodes = Vec::new();

        nodes.push(
            AccessibleNode::new(
                "explorer.newFile",
                AccessibleRole::Button,
                "New File",
                layout.new_file_rect,
            )
            .with_action("press"),
        );
        nodes.push(
            AccessibleNode::new(
                "explorer.newFolder",
                AccessibleRole::Button,
                "New Folder",
                layout.new_folder_rect,
            )
            .with_action("press"),
        );

        match &self.input_mode {
            ExplorerInputMode::NewFile { buffer, error, .. }
            | ExplorerInputMode::NewFolder { buffer, error, .. }
            | ExplorerInputMode::Rename { buffer, error, .. } => {
                let label = match &self.input_mode {
                    ExplorerInputMode::NewFile { .. } => "New File Name",
                    ExplorerInputMode::NewFolder { .. } => "New Folder Name",
                    ExplorerInputMode::Rename { .. } => "Rename File or Folder",
                    _ => "Input",
                };
                if let Some(ir) = layout.inline_input_rect {
                    nodes.push(
                        AccessibleNode::new(
                            "explorer.inlineInput",
                            AccessibleRole::TextInput,
                            label,
                            ir,
                        )
                        .with_value(buffer.clone())
                        .with_focused(true)
                        .with_action("input"),
                    );
                }
                if let (Some(err), Some(er)) = (error, layout.inline_error_rect) {
                    nodes.push(AccessibleNode::new(
                        "explorer.inlineError",
                        AccessibleRole::StaticText,
                        err.clone(),
                        er,
                    ));
                }
            }
            ExplorerInputMode::ConfirmDelete { target_path, .. } => {
                if let Some(cr) = layout.confirm_rect {
                    let name = node_display_name(target_path);
                    let mut dlg = AccessibleNode::new(
                        "explorer.confirmDelete",
                        AccessibleRole::Dialog,
                        delete_prompt_text(&name, self.enable_trash),
                        cr,
                    );
                    if let Some(dr) = layout.confirm_delete_btn_rect {
                        dlg.add_child(
                            AccessibleNode::new(
                                "explorer.confirmDelete.confirm",
                                AccessibleRole::Button,
                                "Confirm Delete",
                                dr,
                            )
                            .with_action("press"),
                        );
                    }
                    if let Some(cancel_r) = layout.confirm_cancel_btn_rect {
                        dlg.add_child(
                            AccessibleNode::new(
                                "explorer.confirmDelete.cancel",
                                AccessibleRole::Button,
                                "Cancel",
                                cancel_r,
                            )
                            .with_action("press"),
                        );
                    }
                    nodes.push(dlg);
                }
            }
            ExplorerInputMode::None => {}
        }

        let mut tree = AccessibleNode::new(
            "workbench.sidebar.explorer.tree",
            AccessibleRole::Tree,
            "Explorer",
            layout.file_tree_rect,
        );
        for (idx, (row, row_rect)) in layout.file_rows.into_iter().enumerate() {
            let mut item = AccessibleNode::new(
                format!("explorer.row.{}", idx),
                AccessibleRole::TreeItem,
                row.name,
                row_rect,
            )
            .with_selected(row.is_selected);
            if row.is_dir {
                item = item.with_expanded(row.is_expanded);
            }
            tree.add_child(item);
        }
        nodes.push(tree);

        for sec in layout.contrib_sections {
            let mut contrib_tree = AccessibleNode::new(
                format!("workbench.sidebar.explorer.contributed.{}", sec.view_id),
                AccessibleRole::Tree,
                sec.view_name,
                sec.section_rect,
            )
            .with_expanded(!sec.collapsed);

            for (node, _depth, is_expanded, item_rect) in sec.items {
                let mut item_node = AccessibleNode::new(
                    format!("explorer.contrib.{}.{}", sec.view_id, node.node_id),
                    AccessibleRole::TreeItem,
                    node.label,
                    item_rect,
                )
                .with_selected(sec.selected_item_id.as_deref() == Some(node.node_id.as_str()));
                if node.collapsible_state != TreeItemCollapsibleState::None {
                    item_node = item_node.with_expanded(is_expanded);
                }
                if let Some(desc) = node.description {
                    item_node = item_node.with_description(desc);
                }
                contrib_tree.add_child(item_node);
            }
            nodes.push(contrib_tree);
        }

        nodes
    }
}

impl FileExplorerView {
    /// The name box of New File, New Folder and Rename, on the edited row, with any
    /// validation message under it.
    fn render_inline_name_box(
        &self,
        input_rect: Option<Rect>,
        error_rect: Option<Rect>,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let (buffer, error) = match &self.input_mode {
            ExplorerInputMode::NewFile { buffer, error, .. }
            | ExplorerInputMode::NewFolder { buffer, error, .. }
            | ExplorerInputMode::Rename { buffer, error, .. } => (buffer, error),
            _ => return,
        };
        let Some(ir) = input_rect.filter(|r| r.width() > 0.0 && r.height() > 0.0) else {
            return;
        };
        // A new entry's row shows the icon its name will get, as VS Code does.
        if let ExplorerInputMode::NewFile { .. } | ExplorerInputMode::NewFolder { .. } =
            &self.input_mode
        {
            if self.file_icons.enabled() {
                let icon_x = ir.min_x() + 3.0 - rustcode_platform::render::FILE_ICON_ADVANCE;
                let origin = Point::new(icon_x, ir.min_y());
                if matches!(self.input_mode, ExplorerInputMode::NewFolder { .. }) {
                    self.file_icons.push_folder(
                        scene,
                        buffer,
                        false,
                        false,
                        origin,
                        ir.height(),
                        font.font_size,
                        theme.sidebar_fg,
                    );
                } else {
                    self.file_icons.push(
                        scene,
                        buffer,
                        origin,
                        ir.height(),
                        font.font_size,
                        theme.sidebar_fg,
                    );
                }
            }
        }
        let border_col = if error.is_some() {
            theme.editor_error_foreground
        } else {
            theme.focus_border
        };
        scene.push_finite_quad(
            Quad::new(ir)
                .with_background(theme.command_palette_bg)
                .with_border(border_col, 1.0),
        );
        let field_rect = Rect::from_xywh(
            ir.min_x() + 3.0,
            ir.min_y() + 1.0,
            (ir.width() - 6.0).max(0.0),
            (ir.height() - 2.0).max(0.0),
        );
        let style = TextInputRenderStyle {
            placeholder: "",
            font_size: font.font_size,
            text_color: theme.sidebar_fg,
            placeholder_color: theme.breadcrumb_fg,
            selection_bg: theme.list_active_selection_bg,
            selection_fg: theme.sidebar_fg,
            caret_color: theme.sidebar_fg,
            focused: true,
            caret_visible: true,
        };
        if buffer.contains('\0') {
            let display = buffer.replace('\0', "\u{2400}");
            self.inline_input_state
                .render(&display, field_rect, font, &style, scene);
        } else {
            self.inline_input_state
                .render(buffer, field_rect, font, &style, scene);
        }

        if let (Some(err), Some(er)) = (error, error_rect) {
            if er.width() > 0.0 && er.height() > 0.0 {
                scene.push_finite_quad(
                    Quad::new(er)
                        .with_background(theme.command_palette_bg)
                        .with_border(theme.editor_error_foreground, 1.0),
                );
                let ex = (er.min_x() + 4.0).min(er.max_x());
                let ey = er.min_y() + ((er.height() - font.line_height) * 0.5).max(0.0);
                let clamped = Rect::from_xywh(
                    ex,
                    ey,
                    (er.max_x() - ex - 4.0).max(0.0),
                    font.line_height.min(er.height()),
                )
                .clamp_to_bounds(er);
                scene.push_finite_text(
                    GlyphRun::new(
                        err.clone(),
                        Point::new(ex, ey),
                        clamped,
                        theme.sidebar_fg,
                        font.font_size * 0.9,
                    )
                    .with_font_metrics(font),
                );
            }
        }
    }
}

impl View for FileExplorerView {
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
        *self.last_font.write() = font.clone();

        scene.push_finite_quad(
            Quad::new(bounds)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.sidebar_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );

        let layout = self.compute_layout(bounds, font);

        // Header ("Explorer" + "+F" + "+D")
        if layout.header_rect.width() > 0.0 && layout.header_rect.height() > 0.0 {
            let title_x = (layout.header_rect.min_x() + 12.0).min(layout.header_rect.max_x());
            let title_y = layout.header_rect.min_y()
                + ((layout.header_rect.height() - font.line_height) * 0.5).max(0.0);
            let title_w = (layout.menu_rect.min_x() - title_x - 4.0).max(0.0);
            if title_w > 0.0 {
                let tr = Rect::from_xywh(
                    title_x,
                    title_y,
                    title_w,
                    font.line_height.min(layout.header_rect.height()),
                )
                .clamp_to_bounds(layout.header_rect);
                scene.push_finite_text(
                    GlyphRun::new(
                        self.localizer.t("explorer.title", "Explorer"),
                        Point::new(title_x, title_y),
                        tr,
                        theme.sidebar_header_fg,
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
            }

            if is_hovered(self.hover_pos, layout.menu_rect) {
                push_toolbar_hover(scene, toolbar_hover_rect(layout.menu_rect), theme);
            }
            draw_icon(scene, "ellipsis", layout.menu_rect, theme, font);
        }

        // Open Editors section
        if layout.open_header_rect.height() > 0.0 {
            let chevron = if self.open_editors_collapsed {
                "chevron-right"
            } else {
                "chevron-down"
            };
            let header = layout.open_header_rect;
            let open_editors_title = self
                .localizer
                .t("explorer.openEditors", "Open Editors")
                .to_uppercase();
            let _ = push_label_glyph_runs(
                scene,
                &format!("$({chevron}) {open_editors_title}"),
                Point::new(header.min_x() + 4.0, header.min_y() + 2.0),
                header,
                font,
                font.font_size * 0.9,
                theme.sidebar_header_fg,
                true,
                false,
                false,
            );
        }
        for (row_idx, (entry, rect)) in layout.open_rows.iter().enumerate() {
            let is_focused_row = self.open_editors_focused
                && self.selected_open_editor_index == Some(row_idx);
            if entry.active || is_focused_row {
                let mut q = Quad::new(*rect).with_background(if is_focused_row {
                    theme.list_active_selection_bg
                } else {
                    theme.list_hover_bg
                });
                if is_focused_row {
                    q = q.with_border_edges(theme.activity_bar_active_border, Edges::all(1.0));
                }
                scene.push_finite_quad(q);
            } else if is_hovered(self.hover_pos, *rect) {
                push_list_hover(scene, *rect, theme);
            }
            let mark = if entry.dirty {
                "circle-filled"
            } else {
                "close"
            };
            let mark_rect = Rect::from_xywh(rect.min_x() + 8.0, rect.min_y(), 18.0, rect.height());
            draw_icon(scene, mark, mark_rect, theme, font);
            let icon_x = rect.min_x() + 28.0;
            let advance = self.file_icons.push(
                scene,
                &entry.name,
                Point::new(icon_x, rect.min_y()),
                rect.height(),
                font.font_size,
                theme.sidebar_fg,
            );
            let _ = push_label_glyph_runs(
                scene,
                &entry.name,
                Point::new(icon_x + advance, rect.min_y() + 2.0),
                *rect,
                font,
                font.font_size,
                theme.sidebar_fg,
                false,
                false,
                false,
            );
        }

        // Interactive Explorer filter bar (`Ctrl+F`)
        if let Some(fr) = layout.filter_bar_rect {
            if fr.width() > 0.0 && fr.height() > 0.0 {
                scene.push_finite_quad(
                    Quad::new(fr)
                        .with_background(theme.widgets.input_bg)
                        .with_border(theme.activity_bar_active_border, 1.0),
                );
                let input_max_x = layout
                    .filter_mode_btn_rect
                    .map(|r| r.min_x() - 4.0)
                    .unwrap_or(fr.max_x() - 4.0);
                let text_rect = Rect::from_xywh(
                    fr.min_x() + 6.0,
                    fr.min_y() + 2.0,
                    (input_max_x - (fr.min_x() + 6.0)).max(0.0),
                    (fr.height() - 4.0).max(0.0),
                );
                let style = TextInputRenderStyle {
                    placeholder: "Filter files...",
                    font_size: font.font_size * 0.9,
                    text_color: theme.sidebar_fg,
                    placeholder_color: theme.breadcrumb_fg,
                    selection_bg: theme.list_active_selection_bg,
                    selection_fg: theme.sidebar_fg,
                    caret_color: theme.sidebar_fg,
                    focused: true,
                    caret_visible: true,
                };
                self.filter
                    .input_state
                    .render(&self.filter.query, text_rect, font, &style, scene);
                if let Some(mr) = layout.filter_mode_btn_rect {
                    if self.filter.filter_only {
                        scene.push_finite_quad(
                            Quad::new(mr)
                                .with_background(theme.list_active_selection_bg)
                                .with_corner_radius(3.0),
                        );
                    }
                    draw_icon(scene, "filter", mr, theme, font);
                }
                if let Some(cr) = layout.filter_close_btn_rect {
                    draw_icon(scene, "close", cr, theme, font);
                }
            }
        }

        // ConfirmDelete / Trash Fallback banner
        match &self.input_mode {
            // Drawn over the tree rows, below.
            ExplorerInputMode::NewFile { .. }
            | ExplorerInputMode::NewFolder { .. }
            | ExplorerInputMode::Rename { .. } => {}
            ExplorerInputMode::None if self.pending_permanent_delete_fallback.is_some() => {
                if let (Some(fb), Some(cr)) =
                    (&self.pending_permanent_delete_fallback, layout.confirm_rect)
                {
                    if cr.width() > 0.0 && cr.height() > 0.0 {
                        scene.push_finite_quad(
                            Quad::new(cr)
                                .with_background(theme.command_palette_bg)
                                .with_border(theme.editor_error_foreground, 1.0),
                        );
                        let prompt = format!(
                            "Trash failed ({}). Permanently delete {} item(s)?",
                            fb.error,
                            fb.paths.len()
                        );
                        let px = (cr.min_x() + 6.0).min(cr.max_x());
                        let py = cr.min_y() + 2.0;
                        let pr = Rect::from_xywh(
                            px,
                            py,
                            (cr.max_x() - px - 4.0).max(0.0),
                            font.line_height.min(cr.height()),
                        )
                        .clamp_to_bounds(cr);
                        scene.push_finite_text(
                            GlyphRun::new(
                                prompt,
                                Point::new(px, py),
                                pr,
                                theme.editor_warning_foreground,
                                font.font_size * 0.82,
                            )
                            .with_font_metrics(font),
                        );
                        if let Some(dr) = layout.confirm_delete_btn_rect {
                            scene.push_finite_quad(
                                Quad::new(dr)
                                    .with_background(theme.editor_error_foreground)
                                    .with_corner_radius(3.0),
                            );
                            scene.push_finite_text(
                                GlyphRun::new(
                                    "Delete Permanently".to_string(),
                                    Point::new(dr.min_x() + 4.0, dr.min_y() + 2.0),
                                    dr,
                                    theme.activity_bar_fg,
                                    font.font_size * 0.8,
                                )
                                .with_font_metrics(font),
                            );
                        }
                        if let Some(cancel_r) = layout.confirm_cancel_btn_rect {
                            scene.push_finite_quad(
                                Quad::new(cancel_r)
                                    .with_background(theme.tab_inactive_bg)
                                    .with_corner_radius(3.0),
                            );
                            scene.push_finite_text(
                                GlyphRun::new(
                                    "Cancel".to_string(),
                                    Point::new(cancel_r.min_x() + 4.0, cancel_r.min_y() + 2.0),
                                    cancel_r,
                                    theme.sidebar_fg,
                                    font.font_size * 0.8,
                                )
                                .with_font_metrics(font),
                            );
                        }
                    }
                }
            }
            ExplorerInputMode::ConfirmDelete { target_path, .. } => {
                if let Some(cr) = layout.confirm_rect {
                    if cr.width() > 0.0 && cr.height() > 0.0 {
                        scene.push_finite_quad(
                            Quad::new(cr)
                                .with_background(theme.command_palette_bg)
                                .with_border(theme.editor_error_foreground, 1.0),
                        );
                        let name = node_display_name(target_path);
                        let prompt = delete_prompt_text(&name, self.enable_trash);
                        let px = (cr.min_x() + 6.0).min(cr.max_x());
                        let py = cr.min_y() + 2.0;
                        let pr = Rect::from_xywh(
                            px,
                            py,
                            (cr.max_x() - px - 4.0).max(0.0),
                            font.line_height.min(cr.height()),
                        )
                        .clamp_to_bounds(cr);
                        scene.push_finite_text(
                            GlyphRun::new(
                                prompt,
                                Point::new(px, py),
                                pr,
                                theme.sidebar_fg,
                                font.font_size * 0.85,
                            )
                            .with_font_metrics(font),
                        );
                        if let Some(dr) = layout.confirm_delete_btn_rect {
                            if dr.width() > 2.0 && dr.height() > 2.0 {
                                scene.push_finite_quad(
                                    Quad::new(dr)
                                        .with_background(theme.editor_error_foreground)
                                        .with_corner_radius(3.0),
                                );
                                let lx = (dr.min_x() + 4.0).min(dr.max_x());
                                let ly = dr.min_y()
                                    + ((dr.height() - font.line_height) * 0.5).max(0.0);
                                let lr = Rect::from_xywh(
                                    lx,
                                    ly,
                                    (dr.max_x() - lx).max(0.0),
                                    font.line_height.min(dr.height()),
                                )
                                .clamp_to_bounds(dr);
                                scene.push_finite_text(
                                    GlyphRun::new(
                                        "Delete".to_string(),
                                        Point::new(lx, ly),
                                        lr,
                                        theme.activity_bar_fg,
                                        font.font_size * 0.85,
                                    )
                                    .with_font_metrics(font),
                                );
                            }
                        }
                        if let Some(cancel_r) = layout.confirm_cancel_btn_rect {
                            if cancel_r.width() > 2.0 && cancel_r.height() > 2.0 {
                                scene.push_finite_quad(
                                    Quad::new(cancel_r)
                                        .with_background(theme.tab_inactive_bg)
                                        .with_corner_radius(3.0),
                                );
                                let lx = (cancel_r.min_x() + 4.0).min(cancel_r.max_x());
                                let ly = cancel_r.min_y()
                                    + ((cancel_r.height() - font.line_height) * 0.5).max(0.0);
                                let lr = Rect::from_xywh(
                                    lx,
                                    ly,
                                    (cancel_r.max_x() - lx).max(0.0),
                                    font.line_height.min(cancel_r.height()),
                                )
                                .clamp_to_bounds(cancel_r);
                                scene.push_finite_text(
                                    GlyphRun::new(
                                        "Cancel".to_string(),
                                        Point::new(lx, ly),
                                        lr,
                                        theme.sidebar_fg,
                                        font.font_size * 0.85,
                                    )
                                    .with_font_metrics(font),
                                );
                            }
                        }
                    }
                }
            }
            ExplorerInputMode::None => {}
        }

        // Workspace file rows
        let rows = layout.file_rows.into_iter().zip(layout.row_tops);
        let mut scrolling = false;
        for (index, ((row, visible), top)) in rows.enumerate() {
            // A cut off row keeps its own position and is clipped, never squeezed.
            if index == layout.pinned_rows {
                scene.push_clip(layout.scroll_rect);
                scrolling = true;
            }
            if visible.width() <= 0.0 || visible.height() <= 0.0 {
                continue;
            }
            let sticky = index >= layout.header_rows && index < layout.pinned_rows;
            if sticky {
                scene.push_clip(visible);
                scene.push_finite_quad(Quad::new(visible).with_background(theme.sidebar_bg));
            }
            let row_rect = Rect::from_xywh(visible.min_x(), top, visible.width(), ROW_HEIGHT);
            if row.is_selected {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(theme.list_active_selection_bg),
                );
            } else if self.drag_state.is_none() && is_hovered(self.hover_pos, visible) {
                push_list_hover(scene, row_rect, theme);
            }
            if self
                .hovered_drop_dir
                .as_ref()
                .is_some_and(|d| row.is_dir && rustcode_platform::paths_equivalent(&row.path, d))
            {
                scene.push_finite_quad(
                    Quad::new(row_rect)
                        .with_background(theme.list_hover_bg)
                        .with_border_edges(theme.activity_bar_active_border, Edges::all(1.0)),
                );
            }

            // Text, chevrons and badges share one line box centred on the row.
            let text_y = row_rect.min_y() + (row_rect.height() - font.line_height) * 0.5;
            let max_indent = (row_rect.width() - 48.0).max(0.0);
            let indent_offset = row_indent(row.depth).min(max_indent);
            let indent_x = (row_rect.min_x() + indent_offset).min(row_rect.max_x());

            // Subtle vertical tree indent guides rendered per nesting depth
            let show_indent_guides = match self.render_indent_guides {
                IndentGuidesMode::Always => true,
                IndentGuidesMode::OnHover => self.tree_hovered,
                IndentGuidesMode::None => false,
            };
            if show_indent_guides && row.depth >= 1 {
                for guide_depth in 1..=row.depth {
                    let gx = row_rect.min_x() + row_indent(guide_depth) + 6.0;
                    if gx < row_rect.max_x() && gx.is_finite() {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(gx, row_rect.min_y(), 1.0, row_rect.height()))
                                .with_background(theme.interactive.tree_indent_guides_stroke),
                        );
                    }
                }
            }
            if row.is_filter_match && !self.filter.filter_only && !row.is_selected {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(theme.list_hover_bg),
                );
            }

            let hide_arrows = self.file_icons.hides_explorer_arrows();
            let name_x = if hide_arrows && !row.has_nested {
                indent_x + 4.0
            } else {
                indent_x + 18.0
            };
            if row.has_nested {
                let chevron = if row.is_expanded {
                    "$(chevron-down)"
                } else {
                    "$(chevron-right)"
                };
                let _ = push_label_glyph_runs(
                    scene,
                    chevron,
                    Point::new(indent_x, text_y),
                    row_rect,
                    font,
                    font.font_size,
                    theme.sidebar_fg,
                    false,
                    false,
                    false,
                );
            }
            let icon_advance = if row.is_dir {
                if !hide_arrows {
                    let chevron = if row.is_expanded {
                        "$(chevron-down)"
                    } else {
                        "$(chevron-right)"
                    };
                    let _ = push_label_glyph_runs(
                        scene,
                        chevron,
                        Point::new(indent_x, text_y),
                        row_rect,
                        font,
                        font.font_size,
                        theme.sidebar_fg,
                        false,
                        false,
                        false,
                    );
                }
                self.file_icons.push_folder(
                    scene,
                    &row.name,
                    row.is_expanded,
                    row.depth == 0,
                    Point::new(name_x, row_rect.min_y()),
                    row_rect.height(),
                    font.font_size,
                    theme.sidebar_fg,
                )
            } else {
                self.file_icons.push(
                    scene,
                    &row.name,
                    Point::new(name_x, row_rect.min_y()),
                    row_rect.height(),
                    font.font_size,
                    theme.sidebar_fg,
                )
            };
            let label_x = name_x + icon_advance;
            let decoration = self.decoration_for(&row.path, row.is_dir);
            let diag = self.diagnostic_counts_for(&row.path, row.is_dir);
            let label_color = if row.is_broken_symlink || diag.errors > 0 {
                theme.editor_error_foreground
            } else if diag.warnings > 0 {
                theme.editor_warning_foreground
            } else if let Some(status) = decoration {
                git_color(status, theme)
            } else if self.model.is_git_ignored(&row.path) {
                theme.git.ignored
            } else {
                theme.sidebar_fg
            };
            let mut right_badge_x = row_rect.max_x() - 18.0;
            if let Some(status) = decoration {
                let badge = if row.is_dir { "\u{2022}" } else { status.badge_str() };
                let badge_x = right_badge_x.max(label_x);
                scene.push_finite_text(
                    GlyphRun::new(
                        badge.to_string(),
                        Point::new(badge_x, text_y),
                        Rect::from_xywh(badge_x, row_rect.min_y(), 14.0, row_rect.height()),
                        git_color(status, theme),
                        font.font_size * 0.9,
                    )
                    .with_font_metrics(font),
                );
                right_badge_x -= 16.0;
            }
            if !diag.is_empty() {
                let count = if diag.errors > 0 {
                    diag.errors
                } else {
                    diag.warnings
                };
                let diag_color = if diag.errors > 0 {
                    theme.editor_error_foreground
                } else {
                    theme.editor_warning_foreground
                };
                let count_str = if count > 9 {
                    "9+".to_string()
                } else {
                    count.to_string()
                };
                let dx = right_badge_x.max(label_x);
                scene.push_finite_text(
                    GlyphRun::new(
                        count_str,
                        Point::new(dx, text_y),
                        Rect::from_xywh(dx, row_rect.min_y(), 18.0, row_rect.height()),
                        diag_color,
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
                right_badge_x -= 18.0;
            }
            if row.is_symlink {
                let sym_marker = if row.is_broken_symlink { "↪!" } else { "↪" };
                let sx = right_badge_x.max(label_x);
                scene.push_finite_text(
                    GlyphRun::new(
                        sym_marker.to_string(),
                        Point::new(sx, text_y),
                        Rect::from_xywh(sx, row_rect.min_y(), 18.0, row_rect.height()),
                        if row.is_broken_symlink {
                            theme.editor_error_foreground
                        } else {
                            theme.breadcrumb_fg
                        },
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
            }
            let is_section_header = row.depth == 0;
            let display_name = if is_section_header {
                row.name.to_uppercase()
            } else {
                row.name.clone()
            };
            let label_w = font
                .measure_styled_text(
                    &display_name,
                    &font.font_family,
                    font.font_size,
                    is_section_header,
                    false,
                )
                .min((row_rect.max_x() - label_x).max(0.0));
            let text_rect = Rect::from_xywh(
                label_x,
                text_y,
                label_w,
                font.line_height.min(row_rect.height()),
            )
            .clamp_to_bounds(row_rect);
            scene.push_finite_text(
                GlyphRun::new(
                    display_name,
                    Point::new(label_x, text_y),
                    text_rect,
                    label_color,
                    font.font_size,
                )
                .with_font_metrics(font)
                // The workspace folder is a section header.
                .with_style(is_section_header, false, false),
            );
            if sticky {
                scene.pop_clip();
            }
        }
        if scrolling {
            scene.pop_clip();
        }
        self.render_inline_name_box(
            layout.inline_input_rect,
            layout.inline_error_rect,
            theme,
            font,
            scene,
        );
        // The edge of the pinned folders.
        if layout.pinned_rows > layout.header_rows {
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(
                    layout.scroll_rect.min_x(),
                    layout.scroll_rect.min_y(),
                    layout.scroll_rect.width(),
                    1.0,
                ))
                .with_background(theme.sidebar_border),
            );
        }
        for (rect, name) in [
            (layout.new_file_rect, "new-file"),
            (layout.new_folder_rect, "new-folder"),
            (layout.refresh_rect, "refresh"),
            (layout.collapse_rect, "collapse-all"),
        ] {
            if is_hovered(self.hover_pos, rect) {
                push_toolbar_hover(scene, toolbar_hover_rect(rect), theme);
            }
            draw_icon(scene, name, rect, theme, font);
        }

        // Overlay scrollbar thumb when the file tree overflows
        let total_h = layout.total_rows as f32 * 22.0;
        theme.push_scrollbar(scene, layout.file_tree_rect, total_h, self.scroll_top);

        // Contributed TreeView sections
        for sec in layout.contrib_sections {
            if sec.section_rect.width() <= 0.0 || sec.section_rect.height() <= 0.0 {
                continue;
            }
            if sec.header_rect.width() > 0.0 && sec.header_rect.height() > 0.0 {
                scene.push_finite_quad(
                    Quad::new(sec.header_rect)
                        .with_background(theme.tab_inactive_bg)
                        .with_border_edges(theme.sidebar_border, Edges::new(1.0, 0.0, 1.0, 0.0)),
                );
                let chevron = if sec.collapsed {
                    "chevron-right"
                } else {
                    "chevron-down"
                };
                let header_label = format!("$({chevron}) {}", sec.view_name.to_uppercase());
                let hx = (sec.header_rect.min_x() + 4.0).min(sec.header_rect.max_x());
                let hy = sec.header_rect.min_y()
                    + ((sec.header_rect.height() - font.line_height) * 0.5).max(0.0);
                let hr = Rect::from_xywh(
                    hx,
                    sec.header_rect.min_y(),
                    (sec.header_rect.max_x() - hx - 4.0).max(0.0),
                    sec.header_rect.height(),
                )
                .clamp_to_bounds(sec.header_rect);
                let _ = push_label_glyph_runs(
                    scene,
                    &header_label,
                    Point::new(hx, hy),
                    hr,
                    font,
                    font.font_size * 0.85,
                    theme.sidebar_header_fg,
                    true,
                    false,
                    false,
                );
            }

            if sec.collapsed {
                continue;
            }
            for (node, depth, is_expanded, item_rect) in sec.items {
                if item_rect.width() <= 0.0 || item_rect.height() <= 0.0 {
                    continue;
                }
                if sec.selected_item_id.as_deref() == Some(node.node_id.as_str()) {
                    scene.push_finite_quad(
                        Quad::new(item_rect).with_background(theme.list_active_selection_bg),
                    );
                }
                let row_layout =
                    layout_contrib_item_row(item_rect, depth, node.checkbox_state.is_some());
                let text_y =
                    item_rect.min_y() + ((item_rect.height() - font.line_height) * 0.5).max(0.0);
                if node.collapsible_state != TreeItemCollapsibleState::None
                    && row_layout.chevron_rect.width() > 0.0
                {
                    let chevron = if is_expanded {
                        "$(chevron-down)"
                    } else {
                        "$(chevron-right)"
                    };
                    let _ = push_label_glyph_runs(
                        scene,
                        chevron,
                        Point::new(row_layout.chevron_rect.min_x(), text_y),
                        row_layout.chevron_rect,
                        font,
                        font.font_size,
                        theme.sidebar_fg,
                        false,
                        false,
                        false,
                    );
                }
                if let (Some(cb), Some(box_rect)) = (&node.checkbox_state, row_layout.checkbox_rect)
                {
                    if box_rect.width() > 2.0 && box_rect.height() > 2.0 {
                        scene.push_finite_quad(
                            Quad::new(box_rect)
                                .with_background(theme.chrome.checkbox_bg)
                                .with_border(theme.chrome.checkbox_border, 1.0)
                                .with_corner_radius(3.0),
                        );
                        if cb.state != 0 {
                            let check_size = (box_rect.height() - 2.0).max(8.0);
                            let check_w = measure_label_width("$(check)", font, check_size);
                            let check_x =
                                box_rect.min_x() + ((box_rect.width() - check_w) * 0.5).max(0.0);
                            let check_clip = Rect::from_xywh(
                                box_rect.min_x(),
                                item_rect.min_y(),
                                box_rect.width(),
                                item_rect.height(),
                            )
                            .clamp_to_bounds(item_rect);
                            let _ = push_label_glyph_runs(
                                scene,
                                "$(check)",
                                Point::new(check_x, text_y),
                                check_clip,
                                font,
                                check_size,
                                theme.sidebar_fg,
                                false,
                                false,
                                false,
                            );
                        }
                    }
                }
                let lw = measure_label_width(&node.label, font, font.font_size)
                    .min((item_rect.max_x() - row_layout.label_x).max(0.0));
                if lw > 0.0 {
                    let lr = Rect::from_xywh(
                        row_layout.label_x,
                        item_rect.min_y(),
                        lw,
                        item_rect.height(),
                    )
                    .clamp_to_bounds(item_rect);
                    let _ = push_label_glyph_runs(
                        scene,
                        &node.label,
                        Point::new(row_layout.label_x, text_y),
                        lr,
                        font,
                        font.font_size,
                        theme.sidebar_fg,
                        false,
                        false,
                        false,
                    );
                }
            }
            // Render viewsWelcome Markdown text & clickable action buttons when tree is empty
            for (wline, wrect) in sec.welcome_lines {
                if !wrect.is_finite_positive() {
                    continue;
                }
                match wline {
                    WelcomeLine::Text(text) => {
                        let ty = wrect.min_y()
                            + ((wrect.height() - font.line_height) * 0.5).max(0.0);
                        scene.push_finite_text(
                            GlyphRun::new(
                                text,
                                Point::new(wrect.min_x(), ty),
                                wrect,
                                theme.breadcrumb_fg,
                                font.font_size * 0.9,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    WelcomeLine::Button { label, .. } => {
                        scene.push_finite_quad(
                            Quad::new(wrect)
                                .with_background(theme.activity_bar_active_border)
                                .with_corner_radius(3.0),
                        );
                        let lw = font.text_width_sized(&label, font.font_size * 0.9);
                        let lx = wrect.min_x() + ((wrect.width() - lw) * 0.5).max(6.0);
                        let ly = wrect.min_y()
                            + ((wrect.height() - font.line_height) * 0.5).max(0.0);
                        scene.push_finite_text(
                            GlyphRun::new(
                                label,
                                Point::new(lx, ly),
                                wrect,
                                theme.activity_bar_fg,
                                font.font_size * 0.9,
                            )
                            .with_font_metrics(font),
                        );
                    }
                }
            }
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let font = self.last_font.read().clone();
        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let layout = self.compute_layout(bounds, &font);

                if layout.menu_rect.contains(mouse.position) {
                    self.last_action = Some(ExplorerAction::ShowViewMenu(Point::new(
                        layout.menu_rect.min_x(),
                        layout.menu_rect.max_y(),
                    )));
                    return EventResult::Consumed;
                }
                if layout.open_header_rect.contains(mouse.position) {
                    self.open_editors_collapsed = !self.open_editors_collapsed;
                    if self.open_editors_collapsed {
                        self.open_editors_focused = false;
                    }
                    return EventResult::Consumed;
                }
                if let Some((row_idx, (entry, rect))) = layout
                    .open_rows
                    .iter()
                    .enumerate()
                    .find(|(_, (_, r))| r.contains(mouse.position))
                {
                    let uri = entry.uri.clone();
                    self.open_editors_focused = true;
                    self.selected_open_editor_index = Some(row_idx);
                    self.last_action = Some(if mouse.position.x < rect.min_x() + 26.0 {
                        ExplorerAction::CloseEditor(uri)
                    } else {
                        ExplorerAction::ActivateEditor(uri)
                    });
                    return EventResult::Consumed;
                }
                self.open_editors_focused = false;
                if layout.refresh_rect.contains(mouse.position) {
                    self.last_action = None;
                    self.model.refresh_from_disk();
                    return EventResult::Consumed;
                }
                if layout.collapse_rect.contains(mouse.position) {
                    self.last_action = None;
                    self.collapse_folders();
                    return EventResult::Consumed;
                }

                if layout.new_file_rect.contains(mouse.position) {
                    self.last_action = None;
                    self.start_new_file();
                    return EventResult::Consumed;
                }
                if layout.new_folder_rect.contains(mouse.position) {
                    self.last_action = None;
                    self.start_new_folder();
                    return EventResult::Consumed;
                }

                if layout.filter_mode_btn_rect.is_some_and(|r| r.contains(mouse.position)) {
                    self.toggle_filter_mode();
                    return EventResult::Consumed;
                }
                if layout.filter_close_btn_rect.is_some_and(|r| r.contains(mouse.position)) {
                    self.close_filter();
                    return EventResult::Consumed;
                }
                if layout.filter_bar_rect.is_some_and(|r| r.contains(mouse.position)) {
                    return EventResult::Consumed;
                }

                if matches!(self.input_mode, ExplorerInputMode::ConfirmDelete { .. }) {
                    if layout
                        .confirm_delete_btn_rect
                        .is_some_and(|r| r.contains(mouse.position))
                    {
                        self.execute_confirm_delete();
                        return EventResult::Consumed;
                    }
                    if layout
                        .confirm_cancel_btn_rect
                        .is_some_and(|r| r.contains(mouse.position))
                    {
                        self.input_mode = ExplorerInputMode::None;
                        return EventResult::Consumed;
                    }
                    if layout
                        .confirm_rect
                        .is_some_and(|r| r.contains(mouse.position))
                    {
                        return EventResult::Consumed;
                    }
                } else if self.pending_permanent_delete_fallback.is_some() {
                    if layout
                        .confirm_delete_btn_rect
                        .is_some_and(|r| r.contains(mouse.position))
                    {
                        self.confirm_permanent_delete_fallback();
                        return EventResult::Consumed;
                    }
                    if layout
                        .confirm_cancel_btn_rect
                        .is_some_and(|r| r.contains(mouse.position))
                    {
                        self.cancel_permanent_delete_fallback();
                        return EventResult::Consumed;
                    }
                    if layout
                        .confirm_rect
                        .is_some_and(|r| r.contains(mouse.position))
                    {
                        return EventResult::Consumed;
                    }
                }

                if !matches!(self.input_mode, ExplorerInputMode::None) {
                    if layout
                        .inline_input_rect
                        .is_some_and(|r| r.contains(mouse.position))
                    {
                        return EventResult::Consumed;
                    }
                    // Clicking away keeps a valid name, as VS Code does on blur.
                    if self.blur_inline_input() {
                        return EventResult::Consumed;
                    }
                }

                // Contributed TreeView, Outline & Timeline sections
                for sec in &layout.contrib_sections {
                    if sec.view_id == OUTLINE_BUILTIN_VIEW_ID {
                        if sec.header_rect.contains(mouse.position) {
                            self.outline.collapsed = !self.outline.collapsed;
                            return EventResult::Consumed;
                        }
                        for (node, _depth, _expanded, item_rect) in &sec.items {
                            if item_rect.contains(mouse.position) {
                                if node.collapsible_state != TreeItemCollapsibleState::None {
                                    self.outline.toggle_expanded(&node.node_id);
                                }
                                self.outline.selected_id = Some(node.node_id.clone());
                                if let Some(sym) = self.outline.find_symbol(&node.node_id).cloned() {
                                    self.last_extended_action =
                                        Some(ExplorerExtendedAction::OutlineSelectSymbol {
                                            name: sym.name,
                                            range: sym.range,
                                            selection_range: sym.selection_range,
                                        });
                                }
                                return EventResult::Consumed;
                            }
                        }
                        continue;
                    }
                    if sec.view_id == TIMELINE_BUILTIN_VIEW_ID {
                        if sec.header_rect.contains(mouse.position) {
                            self.timeline.collapsed = !self.timeline.collapsed;
                            return EventResult::Consumed;
                        }
                        for (node, _depth, _expanded, item_rect) in &sec.items {
                            if item_rect.contains(mouse.position) {
                                if let Some(hist_id) = node.node_id.strip_prefix("local_history:") {
                                    if let Some(entry) = self
                                        .timeline
                                        .local_history
                                        .iter()
                                        .find(|e| e.id == hist_id)
                                        .cloned()
                                    {
                                        self.timeline.selected_history_id = Some(entry.id.clone());
                                        self.timeline.selected_hash = None;
                                        self.last_extended_action =
                                            Some(ExplorerExtendedAction::LocalHistoryOpenDiff {
                                                file_path: entry.file_path.clone(),
                                                entry,
                                            });
                                    }
                                    return EventResult::Consumed;
                                }
                                if let Some(commit) = self
                                    .timeline
                                    .commits
                                    .iter()
                                    .find(|c| c.hash == node.node_id)
                                    .cloned()
                                {
                                    if let Some(fp) = self.timeline.file_path.clone() {
                                        self.timeline.selected_hash = Some(commit.hash.clone());
                                        self.timeline.selected_history_id = None;
                                        self.last_action =
                                            Some(ExplorerAction::SelectTimelineCommit {
                                                file_path: fp,
                                                commit,
                                            });
                                    }
                                }
                                return EventResult::Consumed;
                            }
                        }
                        continue;
                    }
                    if sec.header_rect.contains(mouse.position) {
                        let mut guard = self.contributed_trees.write();
                        if let Some(view) = guard.views.get_mut(&sec.view_id) {
                            view.collapsed = !view.collapsed;
                        }
                        return EventResult::Consumed;
                    }
                    // Clickable viewsWelcome action buttons
                    for (wline, wrect) in &sec.welcome_lines {
                        if let WelcomeLine::Button {
                            command, arguments, ..
                        } = wline
                        {
                            if wrect.contains(mouse.position) {
                                self.last_action =
                                    Some(ExplorerAction::ExecuteContributedCommand {
                                        command: command.clone(),
                                        arguments: arguments.clone(),
                                    });
                                self.last_extended_action =
                                    Some(ExplorerExtendedAction::WelcomeActionClicked {
                                        view_id: sec.view_id.clone(),
                                        command: command.clone(),
                                        arguments: arguments.clone(),
                                    });
                                return EventResult::Consumed;
                            }
                        }
                    }
                    for (node, depth, _expanded, item_rect) in &sec.items {
                        if item_rect.contains(mouse.position) {
                            // Hit-test contributed TreeView checkbox hitbox first
                            if node.checkbox_state.is_some() {
                                let row_layout = layout_contrib_item_row(*item_rect, *depth, true);
                                if row_layout
                                    .checkbox_hit_rect
                                    .is_some_and(|r| r.contains(mouse.position))
                                {
                                    {
                                        let mut guard = self.contributed_trees.write();
                                        if let Some(view) = guard.views.get_mut(&sec.view_id) {
                                            view.selected_item_id = Some(node.node_id.clone());
                                        }
                                    }
                                    self.toggle_contributed_checkbox(&sec.view_id, &node.node_id);
                                    return EventResult::Consumed;
                                }
                            }
                            let mut pending_expand = None;
                            {
                                let mut guard = self.contributed_trees.write();
                                if let Some(view) = guard.views.get_mut(&sec.view_id) {
                                    view.selected_item_id = Some(node.node_id.clone());
                                    if node.collapsible_state != TreeItemCollapsibleState::None {
                                        if view.expanded_ids.contains(&node.node_id) {
                                            view.expanded_ids.remove(&node.node_id);
                                            view.user_collapsed_ids.insert(node.node_id.clone());
                                        } else {
                                            view.expanded_ids.insert(node.node_id.clone());
                                            view.user_collapsed_ids.remove(&node.node_id);
                                            if !view.loaded_parents.contains(&node.node_id)
                                                && !view.loading_parents.contains(&node.node_id)
                                            {
                                                pending_expand = Some((
                                                    sec.view_id.clone(),
                                                    node.rpc_element_id.clone(),
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(cmd) = &node.command {
                                self.last_action = Some(ExplorerAction::ExecuteContributedCommand {
                                    command: cmd.command.clone(),
                                    arguments: cmd.arguments.clone().unwrap_or_default(),
                                });
                            } else if let Some((view_id, element_id)) = pending_expand {
                                self.last_action = Some(ExplorerAction::ExpandContributedItem {
                                    view_id,
                                    element_id,
                                });
                            }
                            return EventResult::Consumed;
                        }
                    }
                }

                // Workspace file tree rows. Pressing selects (with Ctrl/Shift multi-select support):
                // plain clicks open/toggle on release so dragging does neither.
                for (index, (row, row_rect)) in layout.file_rows.iter().enumerate() {
                    if row_rect.contains(mouse.position) {
                        *self.last_bounds.write() = bounds;
                        let is_toggle_mod = mouse.modifiers.ctrl || mouse.modifiers.meta;
                        if mouse.button == MouseButton::Left && mouse.modifiers.shift {
                            let visible_paths: Vec<PathBuf> =
                                self.flattened_rows().into_iter().map(|r| r.path).collect();
                            self.model.select_range(&visible_paths, &row.path);
                            return EventResult::Consumed;
                        } else if mouse.button == MouseButton::Left && is_toggle_mod {
                            self.model.toggle_selection(row.path.clone());
                            return EventResult::Consumed;
                        } else {
                            self.model.select_single(row.path.clone());
                        }
                        if mouse.button == MouseButton::Left {
                            self.drag_state = Some(ExplorerDragState {
                                source_path: row.path.clone(),
                                is_dir: row.is_dir,
                                start_pos: mouse.position,
                                current_pos: mouse.position,
                                active: false,
                                sticky: index >= layout.header_rows && index < layout.pinned_rows,
                            });
                        }
                        return EventResult::Consumed;
                    }
                }

                EventResult::Ignored
            }
            InputEvent::MouseMove(mm) => {
                let layout = self.compute_layout(bounds, &font);
                self.tree_hovered =
                    bounds.contains(mm.position) && layout.file_tree_rect.contains(mm.position);
                if let Some(drag) = &mut self.drag_state {
                    drag.current_pos = mm.position;
                    let dx = mm.position.x - drag.start_pos.x;
                    let dy = mm.position.y - drag.start_pos.y;
                    if !drag.active && (dx * dx + dy * dy).sqrt() >= 6.0 {
                        drag.active = true;
                    }
                    if drag.active {
                        self.hovered_drop_dir = self.resolve_drop_dir_at(&layout, mm.position);
                        return EventResult::Consumed;
                    }
                }
                EventResult::Ignored
            }
            InputEvent::MouseUp(mouse) => {
                if let Some(drag) = self.drag_state.take() {
                    self.hovered_drop_dir = None;
                    if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                        return EventResult::Ignored;
                    }
                    if drag.active {
                        let layout = self.compute_layout(bounds, &font);
                        if let Some(target_dir) = self.resolve_drop_dir_at(&layout, mouse.position) {
                            let _ = self.move_entry(&drag.source_path, &target_dir);
                        }
                    } else {
                        let x = drag.start_pos.x - bounds.min_x();
                        self.click_row(&drag.source_path, x, drag.sticky);
                    }
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::KeyDown(key) => {
                // ConfirmDelete modal prompt keys
                if matches!(self.input_mode, ExplorerInputMode::ConfirmDelete { .. }) {
                    match key.key {
                        KeyCode::Enter => {
                            self.execute_confirm_delete();
                        }
                        KeyCode::Escape => {
                            self.input_mode = ExplorerInputMode::None;
                        }
                        _ => {}
                    }
                    return EventResult::Consumed;
                }

                // Permanent-delete fallback confirmation after OS Trash failure
                if self.pending_permanent_delete_fallback.is_some() {
                    match key.key {
                        KeyCode::Enter => {
                            self.confirm_permanent_delete_fallback();
                        }
                        KeyCode::Escape => {
                            self.cancel_permanent_delete_fallback();
                        }
                        _ => {}
                    }
                    return EventResult::Consumed;
                }

                // Inline input keys (NewFile / NewFolder / Rename) powered by TextInputState
                if !matches!(self.input_mode, ExplorerInputMode::None) {
                    match key.key {
                        KeyCode::Escape => {
                            self.input_mode = ExplorerInputMode::None;
                        }
                        KeyCode::Enter => {
                            self.submit_inline_input();
                        }
                        _ => {
                            let primary = key.modifiers.ctrl || key.modifiers.meta;
                            let nul_chunk: Option<String> = if !primary && !key.modifiers.alt {
                                if let Some(ref t) = key.text {
                                    if t.contains('\0') {
                                        Some(
                                            t.chars()
                                                .filter(|&c| c == '\0' || !c.is_control())
                                                .collect(),
                                        )
                                    } else {
                                        None
                                    }
                                } else if matches!(key.key, KeyCode::Char('\0')) {
                                    Some("\0".to_string())
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            let mut changed = false;
                            match &mut self.input_mode {
                                ExplorerInputMode::NewFile { buffer, error, .. }
                                | ExplorerInputMode::NewFolder { buffer, error, .. } => {
                                    if let Some(chunk) = nul_chunk {
                                        if !chunk.is_empty() {
                                            insert_inline_chunk_preserving_nul(
                                                &mut self.inline_input_state,
                                                buffer,
                                                &chunk,
                                            );
                                            changed = true;
                                            *error = None;
                                        }
                                    } else {
                                        let out = self
                                            .inline_input_state
                                            .handle_key_down(buffer, key, None);
                                        changed = out.changed;
                                        if changed {
                                            *error = None;
                                        }
                                    }
                                }
                                ExplorerInputMode::Rename {
                                    buffer,
                                    select_all,
                                    error,
                                    ..
                                } => {
                                    if *select_all {
                                        select_rename_stem(
                                            &mut self.inline_input_state,
                                            buffer,
                                            false,
                                        );
                                        *select_all = false;
                                    }
                                    if let Some(chunk) = nul_chunk {
                                        if !chunk.is_empty() {
                                            insert_inline_chunk_preserving_nul(
                                                &mut self.inline_input_state,
                                                buffer,
                                                &chunk,
                                            );
                                            changed = true;
                                            *error = None;
                                        }
                                    } else {
                                        let out = self
                                            .inline_input_state
                                            .handle_key_down(buffer, key, None);
                                        changed = out.changed;
                                        if changed {
                                            *error = None;
                                        }
                                    }
                                }
                                _ => {}
                            }
                            if changed {
                                let _ = self.validate_inline_input();
                            }
                        }
                    }
                    return EventResult::Consumed;
                }

                // Interactive tree filter (`Ctrl+F` opens; when active routes to filter TextInputState)
                if matches!(key.key, KeyCode::Char('f') | KeyCode::Char('F'))
                    && (key.modifiers.ctrl || key.modifiers.meta)
                    && !key.modifiers.alt
                {
                    self.open_filter();
                    return EventResult::Consumed;
                }
                if self.filter.active {
                    match key.key {
                        KeyCode::Escape => {
                            self.close_filter();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown | KeyCode::ArrowUp | KeyCode::Enter => {
                            // Allow tree navigation while filter bar stays visible
                        }
                        _ => {
                            let out = self.filter.input_state.handle_key_down(
                                &mut self.filter.query,
                                key,
                                None,
                            );
                            if out.consumed {
                                return EventResult::Consumed;
                            }
                        }
                    }
                }

                // Space toggles checkbox on the selected contributed TreeView item if it has one
                if key.key == KeyCode::Space
                    && !key.modifiers.ctrl
                    && !key.modifiers.alt
                    && !key.modifiers.meta
                {
                    let target = {
                        let guard = self.contributed_trees.read();
                        guard.visible_views().into_iter().find_map(|v| {
                            let sel_id = v.selected_item_id.as_ref()?;
                            let has_cb = v
                                .root_items
                                .iter()
                                .chain(v.children_by_parent.values().flatten())
                                .any(|n| &n.node_id == sel_id && n.checkbox_state.is_some());
                            has_cb.then(|| (v.descriptor.id.clone(), sel_id.clone()))
                        })
                    };
                    if let Some((view_id, node_id)) = target {
                        self.toggle_contributed_checkbox(&view_id, &node_id);
                        return EventResult::Consumed;
                    }
                }

                // Open Editors section keyboard navigation (`Ctrl+K E` focus)
                if self.open_editors_focused && self.show_open_editors && !self.open_editors_collapsed
                {
                    let entries = self.open_editors.read().clone();
                    match key.key {
                        KeyCode::Escape => {
                            self.open_editors_focused = false;
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown if !entries.is_empty() => {
                            let next = self
                                .selected_open_editor_index
                                .map_or(0, |i| (i + 1).min(entries.len() - 1));
                            self.selected_open_editor_index = Some(next);
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowUp if !entries.is_empty() => {
                            let prev = self
                                .selected_open_editor_index
                                .map_or(0, |i| i.saturating_sub(1));
                            self.selected_open_editor_index = Some(prev);
                            return EventResult::Consumed;
                        }
                        KeyCode::Home if !entries.is_empty() => {
                            self.selected_open_editor_index = Some(0);
                            return EventResult::Consumed;
                        }
                        KeyCode::End if !entries.is_empty() => {
                            self.selected_open_editor_index = Some(entries.len() - 1);
                            return EventResult::Consumed;
                        }
                        KeyCode::Enter if !entries.is_empty() => {
                            let idx = self
                                .selected_open_editor_index
                                .unwrap_or(0)
                                .min(entries.len() - 1);
                            self.last_action = Some(ExplorerAction::ActivateEditor(
                                entries[idx].uri.clone(),
                            ));
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }

                // Normal mode Explorer keyboard shortcuts & navigation
                match key.key {
                    KeyCode::Char(c @ ('c' | 'x' | 'v'))
                        if (key.modifiers.ctrl || key.modifiers.meta)
                            && !key.modifiers.alt
                            && !key.modifiers.shift =>
                    {
                        let done = if c == 'v' {
                            self.paste_entry()
                        } else {
                            self.copy_selected(c == 'x')
                        };
                        if done {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    KeyCode::F2 => {
                        if self.start_rename() {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    KeyCode::Delete => {
                        if self.start_delete() {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    KeyCode::ArrowDown => {
                        let rows = self.flattened_rows();
                        if rows.is_empty() {
                            return EventResult::Ignored;
                        }
                        let cur_idx = self.model.selected_path.as_ref().and_then(|sel| {
                            rows.iter()
                                .position(|r| rustcode_platform::paths_equivalent(&r.path, sel))
                        });
                        let next_idx = match cur_idx {
                            Some(i) => (i + 1).min(rows.len() - 1),
                            None => 0,
                        };
                        self.model.selected_path = Some(rows[next_idx].path.clone());
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp => {
                        let rows = self.flattened_rows();
                        if rows.is_empty() {
                            return EventResult::Ignored;
                        }
                        let cur_idx = self.model.selected_path.as_ref().and_then(|sel| {
                            rows.iter()
                                .position(|r| rustcode_platform::paths_equivalent(&r.path, sel))
                        });
                        let prev_idx = match cur_idx {
                            Some(i) => i.saturating_sub(1),
                            None => 0,
                        };
                        self.model.selected_path = Some(rows[prev_idx].path.clone());
                        EventResult::Consumed
                    }
                    KeyCode::ArrowRight => {
                        let rows = self.flattened_rows();
                        let Some(sel) = &self.model.selected_path else {
                            return EventResult::Ignored;
                        };
                        let Some(idx) = rows
                            .iter()
                            .position(|r| rustcode_platform::paths_equivalent(&r.path, sel))
                        else {
                            return EventResult::Ignored;
                        };
                        if rows[idx].is_dir {
                            if !rows[idx].is_expanded {
                                let p = rows[idx].path.clone();
                                self.model.toggle_expanded(&p);
                                self.last_action = Some(ExplorerAction::ToggleDir(p));
                            } else if idx + 1 < rows.len() && rows[idx + 1].depth > rows[idx].depth
                            {
                                self.model.selected_path = Some(rows[idx + 1].path.clone());
                            }
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    KeyCode::ArrowLeft => {
                        let rows = self.flattened_rows();
                        let Some(sel) = &self.model.selected_path else {
                            return EventResult::Ignored;
                        };
                        let Some(idx) = rows
                            .iter()
                            .position(|r| rustcode_platform::paths_equivalent(&r.path, sel))
                        else {
                            return EventResult::Ignored;
                        };
                        if rows[idx].is_dir && rows[idx].is_expanded {
                            let p = rows[idx].path.clone();
                            self.model.expanded_paths.remove(&p);
                            self.last_action = Some(ExplorerAction::ToggleDir(p));
                            EventResult::Consumed
                        } else if rows[idx].depth > 0 {
                            if let Some(parent_row) = rows[..idx]
                                .iter()
                                .rev()
                                .find(|r| r.depth < rows[idx].depth)
                            {
                                self.model.selected_path = Some(parent_row.path.clone());
                            }
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    KeyCode::Enter => {
                        let rows = self.flattened_rows();
                        let Some(sel) = &self.model.selected_path else {
                            return EventResult::Ignored;
                        };
                        if let Some(row) = rows
                            .iter()
                            .find(|r| rustcode_platform::paths_equivalent(&r.path, sel))
                        {
                            if row.is_dir {
                                let p = row.path.clone();
                                self.model.toggle_expanded(&p);
                                self.last_action = Some(ExplorerAction::ToggleDir(p));
                            } else {
                                self.last_action =
                                    Some(ExplorerAction::OpenFile(row.path.clone()));
                            }
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
                    _ => EventResult::Ignored,
                }
            }
            InputEvent::ImeCommit(commit)
                if !matches!(
                    self.input_mode,
                    ExplorerInputMode::None | ExplorerInputMode::ConfirmDelete { .. }
                ) =>
            {
                let mut changed = false;
                let has_nul = commit.contains('\0');
                match &mut self.input_mode {
                    ExplorerInputMode::NewFile { buffer, error, .. }
                    | ExplorerInputMode::NewFolder { buffer, error, .. } => {
                        if has_nul {
                            let chunk: String = commit
                                .chars()
                                .filter(|&c| c == '\0' || !c.is_control())
                                .collect();
                            if !chunk.is_empty() {
                                insert_inline_chunk_preserving_nul(
                                    &mut self.inline_input_state,
                                    buffer,
                                    &chunk,
                                );
                                changed = true;
                                *error = None;
                            }
                        } else if self.inline_input_state.handle_ime_commit(buffer, commit) {
                            changed = true;
                            *error = None;
                        }
                    }
                    ExplorerInputMode::Rename {
                        buffer,
                        select_all,
                        error,
                        ..
                    } => {
                        if *select_all {
                            select_rename_stem(&mut self.inline_input_state, buffer, false);
                            *select_all = false;
                        }
                        if has_nul {
                            let chunk: String = commit
                                .chars()
                                .filter(|&c| c == '\0' || !c.is_control())
                                .collect();
                            if !chunk.is_empty() {
                                insert_inline_chunk_preserving_nul(
                                    &mut self.inline_input_state,
                                    buffer,
                                    &chunk,
                                );
                                changed = true;
                                *error = None;
                            }
                        } else if self.inline_input_state.handle_ime_commit(buffer, commit) {
                            changed = true;
                            *error = None;
                        }
                    }
                    _ => {}
                }
                if changed {
                    let _ = self.validate_inline_input();
                }
                EventResult::Consumed
            }
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.contains(scroll.position) {
                    return EventResult::Ignored;
                }
                let layout = self.compute_layout(bounds, &font);
                let total_h = layout.total_rows as f32 * 22.0;
                let max_scroll = (total_h - layout.file_tree_rect.height()).max(0.0);
                self.scroll_top =
                    (self.scroll_top.min(max_scroll) - scroll.delta_y).clamp(0.0, max_scroll);
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

/// Insert raw text containing NUL bytes (`\0`) into Explorer's inline CRUD buffer without
/// silently stripping `\0`, so filename validation flags and rejects the invalid name instead
/// of creating a sanitized filename on disk.
fn insert_inline_chunk_preserving_nul(state: &mut TextInputState, buffer: &mut String, chunk: &str) {
    state.sync(buffer);
    let (start, end) = state.selection_range(buffer);
    buffer.replace_range(start..end, chunk);
    let target_cursor = start + chunk.len();
    state.reset_to_end(buffer);
    let left_key = rustcode_platform::render::KeyEvent::new(
        KeyCode::ArrowLeft,
        rustcode_platform::keybindings::Modifiers::none(),
    );
    while state.cursor(buffer) > target_cursor {
        let prev = state.cursor(buffer);
        let _ = state.handle_key_down(buffer, &left_key, None);
        if state.cursor(buffer) >= prev {
            break;
        }
    }
}

/// Select the name without its extension, as VS Code does on rename: `zz.ts` selects `zz`,
/// so typing `y` gives `y.ts`. Folders and dotfiles like `.gitignore` select everything.
fn select_rename_stem(state: &mut crate::text_input::TextInputState, name: &str, is_dir: bool) {
    let stem_end = if is_dir {
        name.len()
    } else {
        match name.rfind('.') {
            Some(dot) if dot > 0 => dot,
            _ => name.len(),
        }
    };
    state.select_range(name, 0, stem_end);
}

/// Delete prompt that says what will happen, as VS Code does (hand-test note F6): with the
/// trash on, the file can be restored; otherwise it is gone for good.
fn delete_prompt_text(name: &str, uses_trash: bool) -> String {
    if uses_trash {
        let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
        format!("Delete '{name}'? You can restore it from the {bin}.")
    } else {
        format!("Delete '{name}' permanently? This can't be undone.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseButton, MouseEvent};

    #[test]
    fn test_sticky_rows_pin_ancestors_and_push_them_up() {
        // a/ (b/ (two files), a file), c/ (a file)
        let depths = [1, 2, 3, 3, 2, 1, 2];
        assert!(sticky_rows(&depths, 0.0, 600.0, 7).is_empty());
        assert_eq!(sticky_rows(&depths, 10.0, 600.0, 7), [(0, 0.0), (1, 22.0)]);
        // The last entry of `b` is leaving, so `b` slides under `a`.
        assert_eq!(sticky_rows(&depths, 50.0, 600.0, 7), [(0, 0.0), (1, 16.0)]);
        assert_eq!(sticky_rows(&depths, 10.0, 600.0, 1), [(0, 0.0)]);
        // At most 40% of the view.
        assert_eq!(sticky_rows(&depths, 10.0, 60.0, 7), [(0, 0.0)]);
    }

    #[test]
    fn test_explorer_copy_cut_paste_never_overwrites() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_explorer_paste_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();

        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![FileTreeNode::from_path(dir.clone())]);
        let mut view = FileExplorerView::new(explorer);

        view.model.selected_path = Some(dir.join("a.txt"));
        assert!(view.copy_selected(false));
        assert!(view.paste_entry());
        assert_eq!(std::fs::read_to_string(dir.join("a copy.txt")).unwrap(), "a");

        view.model.selected_path = Some(dir.join("a.txt"));
        assert!(view.copy_selected(true));
        view.model.selected_path = Some(dir.join("sub"));
        assert!(view.paste_entry());
        assert!(dir.join("sub").join("a.txt").is_file());
        assert!(!dir.join("a.txt").exists());
        assert!(!view.paste_entry());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_explorer_compact_folders_merge_single_child_chains() {
        let mut leaf = FileTreeNode::new_dir(PathBuf::from("/ws/a/b"));
        leaf.children = Some(vec![FileTreeNode::new_file(PathBuf::from("/ws/a/b/x.rs"))]);
        let mut chain = FileTreeNode::new_dir(PathBuf::from("/ws/a"));
        chain.children = Some(vec![leaf]);
        let mut root = FileTreeNode::new_dir(PathBuf::from("/ws"));
        root.children = Some(vec![chain]);
        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![root]);
        explorer.expanded_paths.insert(PathBuf::from("/ws"));
        explorer.expanded_paths.insert(PathBuf::from("/ws/a/b"));

        let mut view = FileExplorerView::new(explorer);
        view.compact_folders = true;
        let names: Vec<String> = view.flattened_rows().into_iter().map(|r| r.name).collect();
        assert_eq!(names, ["ws", "a/b", "x.rs"]);
        view.compact_folders = false;
        assert_eq!(view.flattened_rows().len(), 2);
    }

    #[test]
    fn test_explorer_file_nesting_hides_children_until_expanded() {
        let mut root = FileTreeNode::new_dir(PathBuf::from("/ws"));
        root.children = Some(
            ["app.js", "app.js.map", "app.ts", "other.txt"]
                .iter()
                .map(|name| FileTreeNode::new_file(PathBuf::from(format!("/ws/{name}"))))
                .collect(),
        );
        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![root]);
        explorer.expanded_paths.insert(PathBuf::from("/ws"));
        let mut view = FileExplorerView::new(explorer);
        view.file_nesting = vec![("*.ts".to_string(), vec!["${capture}.js".to_string()])];

        let names = |view: &FileExplorerView| -> Vec<String> {
            view.flattened_rows().into_iter().map(|r| r.name).collect()
        };
        assert_eq!(names(&view), ["ws", "app.js.map", "app.ts", "other.txt"]);
        view.model.toggle_expanded(&PathBuf::from("/ws/app.ts"));
        assert_eq!(
            names(&view),
            ["ws", "app.js.map", "app.ts", "app.js", "other.txt"]
        );
    }

    #[test]
    fn test_explorer_view_hierarchy_and_click() {
        let mut root = FileTreeNode::new_dir(PathBuf::from("/workspace"));
        let mut src = FileTreeNode::new_dir(PathBuf::from("/workspace/src"));
        src.children = Some(vec![FileTreeNode::new_file(PathBuf::from(
            "/workspace/src/main.rs",
        ))]);
        root.children = Some(vec![
            src,
            FileTreeNode::new_file(PathBuf::from("/workspace/Cargo.toml")),
        ]);

        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![root]);
        explorer.expanded_paths.insert(PathBuf::from("/workspace"));
        explorer
            .expanded_paths
            .insert(PathBuf::from("/workspace/src"));

        let mut view = FileExplorerView::new(explorer);
        let rows = view.flattened_rows();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].name, "workspace");
        assert_eq!(rows[1].name, "src");
        assert_eq!(rows[2].name, "main.rs");
        assert_eq!(rows[3].name, "Cargo.toml");

        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 600.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Explorer"));
        assert!(scene.contains_text("main.rs"));

        // Click row 2 (main.rs) -> OpenFile action
        let click_y = bounds.min_y() + 28.0 + 2.0 * 22.0 + 5.0;
        let click_ev = InputEvent::MouseDown(MouseEvent::new(
            Point::new(50.0, click_y),
            MouseButton::Left,
        ));
        let res = view.handle_event(&click_ev, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(view.last_action, None, "pressing must not open the file");
        let release_ev = InputEvent::MouseUp(MouseEvent::new(
            Point::new(50.0, click_y),
            MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&release_ev, bounds), EventResult::Consumed);
        assert_eq!(
            view.last_action,
            Some(ExplorerAction::OpenFile(PathBuf::from(
                "/workspace/src/main.rs"
            )))
        );
    }

    #[test]
    fn test_multi_root_file_explorer() {
        let mut root1 = FileTreeNode::new_dir(PathBuf::from("/backend"));
        root1.children = Some(vec![FileTreeNode::new_file(PathBuf::from(
            "/backend/main.rs",
        ))]);

        let mut root2 = FileTreeNode::new_dir(PathBuf::from("/frontend"));
        root2.children = Some(vec![FileTreeNode::new_file(PathBuf::from(
            "/frontend/index.ts",
        ))]);

        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![root1, root2]);
        explorer.expanded_paths.insert(PathBuf::from("/backend"));
        explorer.expanded_paths.insert(PathBuf::from("/frontend"));

        let view = FileExplorerView::new(explorer);
        let rows = view.flattened_rows();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].name, "backend");
        assert_eq!(rows[1].name, "main.rs");
        assert_eq!(rows[2].name, "frontend");
        assert_eq!(rows[3].name, "index.ts");
    }

    #[test]
    fn test_file_explorer_recursive_subdirectory_expansion() {
        let temp_dir = std::env::temp_dir().join(format!(
            "rustcode_explorer_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let sub_dir = temp_dir.join("src");
        let nested_dir = sub_dir.join("nested");
        std::fs::create_dir_all(&nested_dir).unwrap();
        let main_file = sub_dir.join("main.rs");
        let deep_file = nested_dir.join("deep.rs");
        let root_file = temp_dir.join("Cargo.toml");
        std::fs::write(&main_file, "fn main() {}\n").unwrap();
        std::fs::write(&deep_file, "// deep\n").unwrap();
        std::fs::write(&root_file, "[package]\n").unwrap();

        let root_node = FileTreeNode::from_path(temp_dir.clone());
        assert!(root_node.is_dir);

        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![root_node]);
        explorer.expanded_paths.insert(temp_dir.clone());
        explorer.expanded_paths.insert(sub_dir.clone());

        let view = FileExplorerView::new(explorer);
        let rows = view.flattened_rows();

        assert!(rows.iter().any(|r| r.name == "src" && r.is_dir));
        assert!(rows.iter().any(|r| r.name == "main.rs" && !r.is_dir));
        assert!(rows.iter().any(|r| r.name == "Cargo.toml" && !r.is_dir));
        assert!(rows.iter().any(|r| r.name == "nested" && r.is_dir));
        assert!(!rows.iter().any(|r| r.name == "deep.rs"));

        let mut explorer2 = view.model.clone();
        explorer2.expanded_paths.insert(nested_dir.clone());
        let view2 = FileExplorerView::new(explorer2);
        let rows2 = view2.flattened_rows();
        assert!(rows2.iter().any(|r| r.name == "deep.rs" && !r.is_dir));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_file_tree_node_root_path_fallback_non_empty() {
        let posix_root_dir = FileTreeNode::new_dir(PathBuf::from("/"));
        assert_eq!(posix_root_dir.name, "/");
        let posix_root_file = FileTreeNode::new_file(PathBuf::from("/"));
        assert_eq!(posix_root_file.name, "/");

        #[cfg(windows)]
        {
            let drive_dir = FileTreeNode::new_dir(PathBuf::from("C:\\"));
            assert_eq!(drive_dir.name, "C:\\");
            let verbatim_drive = FileTreeNode::new_dir(PathBuf::from("\\\\?\\C:\\"));
            assert_eq!(verbatim_drive.name, "C:\\");
            let drive_file = FileTreeNode::new_file(PathBuf::from("D:\\"));
            assert_eq!(drive_file.name, "D:\\");
        }
    }

    #[test]
    fn test_validate_entry_name_rules() {
        assert!(validate_entry_name("main.rs").is_ok());
        assert!(validate_entry_name("my folder").is_ok());
        assert!(validate_entry_name(".gitignore").is_ok());

        for bad in [
            "",
            "   ",
            ".",
            "..",
            "a/b.rs",
            "a\\b.rs",
            "bad\0name",
            "bad<name",
            "a>b",
            "a:b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "trailing.",
            "trailing ",
            "CON",
            "nul.txt",
        ] {
            assert!(
                validate_entry_name(bad).is_err(),
                "Expected '{}' to be rejected",
                bad
            );
        }
    }

    #[test]
    fn test_explorer_crud_create_rename_delete_cancel_and_keyboard_nav() {
        let temp_dir = std::env::temp_dir().join(format!(
            "rustcode_explorer_crud_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::write(temp_dir.join("alpha.rs"), "// alpha").unwrap();

        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![FileTreeNode::from_path(temp_dir.clone())]);
        explorer.expanded_paths.insert(temp_dir.clone());
        let mut view = FileExplorerView::new(explorer);
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // 1. Click New File button, type "beta.rs", press Enter
        let a11y = view.accessibility_nodes(bounds, &font);
        let nf_bounds = a11y
            .iter()
            .find(|n| n.name == "New File")
            .unwrap()
            .bounds;
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(
                    Point::new(
                        nf_bounds.min_x() + nf_bounds.width() * 0.5,
                        nf_bounds.min_y() + nf_bounds.height() * 0.5
                    ),
                    MouseButton::Left
                )),
                bounds
            ),
            EventResult::Consumed
        );
        for ch in "beta.rs".chars() {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(temp_dir.join("beta.rs").is_file());
        assert_eq!(
            view.last_action,
            Some(ExplorerAction::CreateFile(temp_dir.join("beta.rs")))
        );

        // 2. Collision check: try creating "alpha.rs", must reject and keep input open
        view.start_new_file();
        for ch in "alpha.rs".chars() {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(view.is_input_active());
        assert_eq!(
            std::fs::read_to_string(temp_dir.join("alpha.rs")).unwrap(),
            "// alpha"
        );
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(!view.is_input_active());

        // 3. F2 Rename beta.rs -> gamma.rs. Like VS Code only the stem `beta` is selected, so
        // typing `gamma` keeps the extension (hand-test note F4).
        view.model.selected_path = Some(temp_dir.join("beta.rs"));
        assert_eq!(
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::F2, Modifiers::none())),
                bounds
            ),
            EventResult::Consumed
        );
        for ch in "gamma".chars() {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
        }
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!temp_dir.join("beta.rs").exists());
        assert!(temp_dir.join("gamma.rs").exists());
        assert_eq!(
            view.last_action,
            Some(ExplorerAction::Renamed {
                old_path: temp_dir.join("beta.rs"),
                new_path: temp_dir.join("gamma.rs"),
            })
        );

        // 4. Delete confirmation renders Delete/Confirm and deletes on Enter
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Delete, Modifiers::none())),
            bounds,
        );
        assert!(temp_dir.join("gamma.rs").exists());
        let mut confirm_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut confirm_scene);
        assert!(confirm_scene.contains_text("Delete"));
        // The prompt says what happens (hand-test note F6).
        assert!(confirm_scene.contains_text("restore it from the"));

        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(!temp_dir.join("gamma.rs").exists());
        assert_eq!(
            view.last_action,
            Some(ExplorerAction::Deleted(temp_dir.join("gamma.rs")))
        );

        // 5. Keyboard navigation ArrowDown + Enter opens alpha.rs
        view.model.selected_path = Some(temp_dir.clone());
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            view.last_action,
            Some(ExplorerAction::OpenFile(temp_dir.join("alpha.rs")))
        );

        // 6. Tiny viewport clamping (92x158 sidebar slice of 240x180) produces finite non-negative rects
        let tiny_bounds = Rect::from_xywh(48.0, 0.0, 92.0, 158.0);
        let mut tiny_scene = Scene::new();
        view.render(tiny_bounds, &theme, &font, &mut tiny_scene);
        for q in tiny_scene.quads() {
            assert!(q.bounds.min_x().is_finite() && q.bounds.width() >= 0.0);
            assert!(q.bounds.min_y().is_finite() && q.bounds.height() >= 0.0);
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_contributed_treeview_when_clauses_fallback_ids_and_resource_uri_basename() {
        let ctx = ContextKeyService::new();
        ctx.set_bool("workspaceHasProjects", true);

        assert!(evaluate_when_clause(&ctx, None));
        assert!(evaluate_when_clause(&ctx, Some("workspaceHasProjects")));
        assert!(!evaluate_when_clause(&ctx, Some("!workspaceHasProjects")));
        assert!(!evaluate_when_clause(
            &ctx,
            Some("(((invalid && || !!")
        ));
        assert!(!evaluate_when_clause(&ctx, Some("true || (((broken")));

        let no_id_item = TreeItem {
            id: None,
            label: "FallbackItem".to_string(),
            description: None,
            tooltip: None,
            collapsible_state: TreeItemCollapsibleState::None,
            icon_path: None,
            resource_uri: None,
            context_value: None,
            command: None,
            checkbox_state: None,
        };
        let win_uri_item = TreeItem {
            id: Some("w1".to_string()),
            label: String::new(),
            description: None,
            tooltip: None,
            collapsible_state: TreeItemCollapsibleState::None,
            icon_path: None,
            resource_uri: Some("C:\\Users\\dev\\repo\\src\\win_entry.rs".to_string()),
            context_value: None,
            command: None,
            checkbox_state: None,
        };

        let mut view_state = ContributedViewState::new(ContributedViewDescriptor {
            id: "outline".to_string(),
            name: "Project Outline".to_string(),
            when: Some("workspaceHasProjects".to_string()),
        });
        view_state.set_root_items(vec![no_id_item, win_uri_item]);
        let flat = view_state.flattened_items();
        assert_eq!(flat.len(), 2);
        assert!(!flat[0].0.node_id.is_empty());
        assert_eq!(flat[0].0.label, "FallbackItem");
        assert_eq!(flat[1].0.label, "win_entry.rs");

        // Windows drive root & POSIX root display-name fallbacks
        let win_root = FileTreeNode::new_dir(PathBuf::from(r"C:\"));
        assert!(!win_root.name.is_empty());
        #[cfg(windows)]
        {
            let verbatim_root = FileTreeNode::new_dir(PathBuf::from(r"\\?\C:\"));
            assert_eq!(verbatim_root.name, r"C:\");
        }
        let posix_root = FileTreeNode::new_dir(PathBuf::from("/"));
        assert_eq!(posix_root.name, "/");
    }

    #[test]
    fn test_evaluate_when_clause_tier5_malformed_and_deep_nesting() {
        let ctx = ContextKeyService::new();
        ctx.set_bool("a", true);
        ctx.set_bool("b", true);

        // Top-level None or empty/whitespace `when` clauses remain unconditional true
        assert!(evaluate_when_clause(&ctx, None));
        assert!(evaluate_when_clause(&ctx, Some("")));
        assert!(evaluate_when_clause(&ctx, Some("   \t ")));

        // Malformed `when` clauses must fail closed (false)
        for bad in [
            "()",
            "(   )",
            "((()))",
            "() && a",
            "nonexistent || ()",
            "a &&|| b",
            "a ||&& b",
            "&&&&",
            "||||",
            "a &&",
            "&& a",
            "a ||",
            "|| a",
            "a && !",
            "!()",
        ] {
            assert!(
                !evaluate_when_clause(&ctx, Some(bad)),
                "malformed when clause {:?} must evaluate to false",
                bad
            );
        }

        // 500 nested groups must fail safely (false) without stack overflow
        let deep_500 = format!("{}a{}", "(a && ".repeat(500), ")".repeat(500));
        assert!(!evaluate_when_clause(&ctx, Some(&deep_500)));

        // Parity between evaluate_when_clause and ContextKeyService::evaluate_expr
        ctx.set_string("slash", "b/c");
        ctx.set_string("op_str", "&& ||");
        ctx.set_string("op_str2", "a &&|| b");
        ctx.set_string("path", "src/foo/bar.rs");
        for expr in [
            "slash == b/c || (a == 'unclosed",
            "op_str == '&& ||'",
            "op_str2 == 'a &&|| b'",
            "path =~ /foo||bar/ && a",
            "a =~ /unclosed",
            "!=b",
            "a & b",
            "a | b",
            "a &&& b",
            "a ||| b",
        ] {
            assert_eq!(
                evaluate_when_clause(&ctx, Some(expr)),
                ctx.evaluate_expr(expr),
                "parity mismatch for {expr:?}"
            );
        }
        assert!(!evaluate_when_clause(&ctx, Some("slash == b/c || (a == 'unclosed")));
        assert!(evaluate_when_clause(&ctx, Some("op_str == '&& ||'")));
        assert!(evaluate_when_clause(&ctx, Some("op_str2 == 'a &&|| b'")));
        assert!(evaluate_when_clause(&ctx, Some("path =~ /foo||bar/ && a")));
    }

    #[test]
    fn test_explorer_drag_and_drop_move_and_cycle_guard() {
        use rustcode_platform::render::{MouseEvent, MouseMoveEvent};
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root_dir = std::env::temp_dir().join(format!("rustcode_explorer_dnd_{suffix}"));
        let sub_a = root_dir.join("dir_a");
        let nested = sub_a.join("nested");
        let sub_b = root_dir.join("dir_b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&sub_b).unwrap();
        let file_x = root_dir.join("x.txt");
        std::fs::write(&file_x, "hello").unwrap();

        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![FileTreeNode::from_path(root_dir.clone())]);
        explorer.expanded_paths.insert(root_dir.clone());
        explorer.expanded_paths.insert(sub_a.clone());

        let mut view = FileExplorerView::new(explorer);
        let bounds = Rect::from_xywh(0.0, 0.0, 260.0, 500.0);
        let font = FontMetrics::default_monospace();
        let layout = view.compute_layout(bounds, &font);

        let dir_b_rect = layout
            .file_rows
            .iter()
            .find(|(r, _)| rustcode_platform::paths_equivalent(&r.path, &sub_b))
            .unwrap()
            .1;
        let file_x_rect = layout
            .file_rows
            .iter()
            .find(|(r, _)| rustcode_platform::paths_equivalent(&r.path, &file_x))
            .unwrap()
            .1;

        let start = Point::new(file_x_rect.min_x() + 12.0, file_x_rect.min_y() + 8.0);
        let end = Point::new(dir_b_rect.min_x() + 12.0, dir_b_rect.min_y() + 8.0);
        assert_eq!(
            view.handle_event(&InputEvent::MouseDown(MouseEvent::new(start, MouseButton::Left)), bounds),
            EventResult::Consumed
        );
        assert_eq!(
            view.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: end }), bounds),
            EventResult::Consumed
        );
        assert_eq!(
            view.handle_event(&InputEvent::MouseUp(MouseEvent::new(end, MouseButton::Left)), bounds),
            EventResult::Consumed
        );

        let moved_x = sub_b.join("x.txt");
        assert!(moved_x.exists(), "file should move to dir_b");
        assert!(!file_x.exists());
        assert_eq!(
            view.last_action,
            Some(ExplorerAction::Moved {
                from: file_x.clone(),
                to: moved_x
            })
        );

        // Cycle guard: moving dir_a into its descendant nested must fail
        let err = view.move_entry(&sub_a, &nested).unwrap_err();
        assert!(err.contains("descendant") || err.contains("itself"));
        assert!(sub_a.exists());

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    /// Hand-test note P10: the Timeline pane stays while the active editor has no file
    /// (Settings), so the side bar does not jump.
    #[test]
    fn timeline_section_stays_without_a_file() {
        let mut view = FileExplorerView::default();
        view.set_timeline(None, Vec::new());
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render(Rect::from_xywh(0.0, 0.0, 300.0, 700.0), &theme, &font, &mut scene);
        assert!(scene.contains_text("TIMELINE"));
    }

    #[test]
    fn test_explorer_timeline_renders_and_emits_select_commit() {
        use rustcode_platform::render::{codicon, CODICON_FONT_FAMILY};

        let mut view = FileExplorerView::default();
        assert!(
            view.timeline.collapsed,
            "Timeline must start collapsed by default"
        );
        let file = PathBuf::from("/repo/src/lib.rs");
        view.set_timeline(
            Some(file.clone()),
            vec![
                CommitInfo {
                    hash: "abc1234".to_string(),
                    author: "Alice".to_string(),
                    message: "feat: add timeline".to_string(),
                    timestamp: 1_700_000_000,
                },
                CommitInfo {
                    hash: "def5678".to_string(),
                    author: "Bob".to_string(),
                    message: "init".to_string(),
                    timestamp: 1_699_999_000,
                },
            ],
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let chevron_right = codicon("chevron-right").unwrap().to_string();
        let chevron_down = codicon("chevron-down").unwrap().to_string();

        // Collapsed by default: uses codicon chevron-right (no ASCII "> " / "v ") and hides items
        let mut collapsed_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut collapsed_scene);
        assert!(collapsed_scene.contains_text("TIMELINE"));
        assert!(!collapsed_scene.contains_text("v TIMELINE"));
        assert!(!collapsed_scene.contains_text("> TIMELINE"));
        assert!(!collapsed_scene.contains_text("feat: add timeline"));
        assert!(collapsed_scene
            .glyph_runs()
            .iter()
            .any(|r| r.text == chevron_right && r.font_family == CODICON_FONT_FAMILY));

        // Clicking TIMELINE header expands it
        let collapsed_layout = view.compute_layout(bounds, &font);
        let collapsed_sec = collapsed_layout
            .contrib_sections
            .iter()
            .find(|s| s.view_id == TIMELINE_BUILTIN_VIEW_ID)
            .unwrap();
        let hdr_pt = Point::new(
            collapsed_sec.header_rect.min_x() + 10.0,
            collapsed_sec.header_rect.min_y() + 10.0,
        );
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(hdr_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(!view.timeline.collapsed);

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("TIMELINE"));
        assert!(!scene.contains_text("v TIMELINE"));
        assert!(scene.contains_text("feat: add timeline"));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text == chevron_down && r.font_family == CODICON_FONT_FAMILY));

        let layout = view.compute_layout(bounds, &font);
        let sec = layout
            .contrib_sections
            .iter()
            .find(|s| s.view_id == TIMELINE_BUILTIN_VIEW_ID)
            .unwrap();
        let first_rect = sec.items[0].3;
        let pt = Point::new(first_rect.min_x() + 10.0, first_rect.min_y() + 6.0);
        assert_eq!(
            view.handle_event(&InputEvent::MouseDown(MouseEvent::new(pt, MouseButton::Left)), bounds),
            EventResult::Consumed
        );
        assert!(matches!(
            view.last_action,
            Some(ExplorerAction::SelectTimelineCommit { file_path, commit })
                if file_path == file && commit.hash == "abc1234"
        ));
    }

    #[test]
    fn test_explorer_svg_folder_icons_hides_arrows_and_theme_git_colors() {
        use rustcode_platform::render::IconThemeRenderer;
        use rustcode_platform::theme::{ThemeKind, ThemeService};
        use std::sync::Arc;

        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode-explorer-svg-icons-{}",
            std::process::id()
        ));
        let icons_dir = tmp_dir.join("icons");
        std::fs::create_dir_all(&icons_dir).unwrap();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="14" height="14" x="1" y="1" fill="#42a5f5"/></svg>"##;
        for name in [
            "file.svg",
            "rust.svg",
            "folder.svg",
            "folder-open.svg",
            "root.svg",
            "root-open.svg",
        ] {
            std::fs::write(icons_dir.join(name), svg).unwrap();
        }
        let icon_json = r##"{
            "hidesExplorerArrows": true,
            "iconDefinitions": {
                "_file": { "iconPath": "./icons/file.svg" },
                "_rs": { "iconPath": "./icons/rust.svg" },
                "_folder": { "iconPath": "./icons/folder.svg" },
                "_folder_open": { "iconPath": "./icons/folder-open.svg" },
                "_root": { "iconPath": "./icons/root.svg" },
                "_root_open": { "iconPath": "./icons/root-open.svg" }
            },
            "file": "_file",
            "folder": "_folder",
            "folderExpanded": "_folder_open",
            "rootFolder": "_root",
            "rootFolderExpanded": "_root_open",
            "fileExtensions": { "rs": "_rs" }
        }"##;
        let icon_theme = ThemeService::parse_icon_theme_json(
            "material-test",
            "Material Test",
            Some(&tmp_dir),
            icon_json,
        )
        .unwrap();

        let mut root = FileTreeNode::new_dir(PathBuf::from("/workspace"));
        root.is_expanded = true;
        let mut src = FileTreeNode::new_dir(PathBuf::from("/workspace/src"));
        src.is_expanded = true;
        src.children = Some(vec![FileTreeNode::new_file(PathBuf::from(
            "/workspace/src/main.rs",
        ))]);
        root.children = Some(vec![src]);

        let mut explorer = FileExplorer::new();
        explorer.roots = vec![root];
        explorer.expanded_paths.insert(PathBuf::from("/workspace"));
        explorer
            .expanded_paths
            .insert(PathBuf::from("/workspace/src"));
        let mut view = FileExplorerView::new(explorer);
        view.file_icons =
            IconThemeRenderer::from_icon_theme(Some(Arc::new(icon_theme)), ThemeKind::Dark, 1.0);
        view.git_decorations.insert(
            PathBuf::from("/workspace/src/main.rs"),
            GitStatusKind::Modified,
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 400.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let _ = std::fs::remove_dir_all(&tmp_dir);

        // SVG file + folder + root-folder icons emit ImageQuads.
        assert!(
            scene.images().len() >= 3,
            "expected >= 3 SVG ImageQuads for root folder, src folder, and main.rs, got {}",
            scene.images().len()
        );
        // `hidesExplorerArrows: true` suppresses folder chevron glyphs on file tree rows
        // (while collapsed pane section headers such as OUTLINE below the tree keep their chevrons).
        let layout = view.compute_layout(bounds, &font);
        assert!(!scene.glyph_runs().iter().any(|r| {
            r.bounds.min_y() < layout.file_tree_rect.max_y()
                && (r.text == "\u{eab4}" || r.text == "\u{eab6}")
        }));
        // Modified file name uses theme.git.modified color.
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("main.rs") && r.color == theme.git.modified));
    }

    #[test]
    fn test_explorer_shows_build_and_editor_folders_and_hides_only_files_exclude() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        for dir in [".git", ".vscode", "target/debug", "node_modules/pkg", "src"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join(".vscode").join("settings.json"), "{}").unwrap();
        std::fs::write(root.join("target").join("debug").join("app"), "bin").unwrap();
        std::fs::write(root.join("Thumbs.db"), "").unwrap();

        let cfg = ConfigurationService::new();
        let mut model = FileExplorer::new();
        model.roots = vec![FileTreeNode::from_path(root.clone())];
        model.apply_files_exclude_from_config(&cfg);
        model.expanded_paths.insert(root.clone());

        let names: Vec<String> = model.roots[0]
            .children
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(names, vec![".vscode", "node_modules", "src", "target"]);

        // Build output is listed when opened, one level at a time.
        let target = root.join("target");
        assert!(model.find_node(&target).unwrap().children.as_ref().unwrap().is_empty());
        model.toggle_expanded(&target);
        let debug = model.find_node(&target.join("debug")).unwrap();
        assert!(debug.is_dir);
        assert!(debug.children.as_ref().unwrap().is_empty());
        model.toggle_expanded(&target.join("debug"));
        assert!(model.find_node(&target.join("debug").join("app")).is_some());

        // A rescan keeps open build folders listed.
        model.refresh_from_disk();
        assert!(model.find_node(&target.join("debug").join("app")).is_some());
    }

    #[test]
    fn test_explorer_marks_git_ignored_entries_for_dimming() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("big").join("inner")).unwrap();
        std::fs::create_dir_all(root.join("web")).unwrap();
        std::fs::write(root.join(".gitignore"), "big/\n*.log\n").unwrap();
        std::fs::write(root.join("web").join(".gitignore"), "!keep.log\n").unwrap();
        std::fs::write(root.join("run.log"), "").unwrap();
        std::fs::write(root.join("web").join("keep.log"), "").unwrap();
        std::fs::write(root.join("web").join("drop.log"), "").unwrap();
        std::fs::write(root.join("main.rs"), "").unwrap();

        let mut model = FileExplorer::new();
        model.set_roots(vec![FileTreeNode::from_path(root.clone())]);

        assert!(model.is_git_ignored(&root.join("big")));
        assert!(model.is_git_ignored(&root.join("big").join("inner")));
        assert!(model.is_git_ignored(&root.join("run.log")));
        assert!(model.is_git_ignored(&root.join("web").join("drop.log")));
        assert!(!model.is_git_ignored(&root.join("web").join("keep.log")));
        assert!(!model.is_git_ignored(&root.join("main.rs")));
        assert!(!model.is_git_ignored(&root.join("web")));

        // Outside a repository nothing is dimmed.
        std::fs::remove_dir_all(root.join(".git")).unwrap();
        model.refresh_git_ignored();
        assert!(!model.is_git_ignored(&root.join("big")));
    }

    #[test]
    fn test_explorer_files_exclude_sort_order_filter_and_auto_reveal() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_exp_m52_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(tmp.join("src").join("nested")).unwrap();
        std::fs::create_dir_all(tmp.join("dist")).unwrap();
        std::fs::write(tmp.join("dist").join("bundle.js"), "ignored").unwrap();
        std::fs::write(tmp.join("zebra.txt"), "z").unwrap();
        std::fs::write(tmp.join("alpha.rs"), "a").unwrap();
        std::fs::write(tmp.join("beta.md"), "b").unwrap();
        std::fs::write(tmp.join("secret.log"), "log").unwrap();
        let deep_file = tmp.join("src").join("nested").join("deep.rs");
        std::fs::write(&deep_file, "fn deep() {}").unwrap();

        let cfg = ConfigurationService::new();
        cfg.load_workspace_settings(
            r#"{ "files.exclude": { "**/dist": true, "**/*.log": true } }"#,
        )
        .unwrap();

        let mut model = FileExplorer::new();
        model.roots = vec![FileTreeNode::from_path(tmp.clone())];
        model.apply_files_exclude_from_config(&cfg);
        model.expanded_paths.insert(tmp.clone());

        // Excluded entries (`dist`, `secret.log`) are absent from tree
        let root_children: Vec<String> = model.roots[0]
            .children
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.clone())
            .collect();
        assert!(!root_children.contains(&"dist".to_string()));
        assert!(!root_children.contains(&"secret.log".to_string()));
        assert_eq!(root_children, vec!["src", "alpha.rs", "beta.md", "zebra.txt"]);

        // explorer.sortOrder modes: FilesFirst, Mixed, Type
        model.set_sort_order(ExplorerSortOrder::FilesFirst);
        let files_first: Vec<String> = model.roots[0]
            .children
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(files_first, vec!["alpha.rs", "beta.md", "zebra.txt", "src"]);

        model.set_sort_order(ExplorerSortOrder::Mixed);
        let mixed: Vec<String> = model.roots[0]
            .children
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(mixed, vec!["alpha.rs", "beta.md", "src", "zebra.txt"]);

        model.set_sort_order(ExplorerSortOrder::Type);
        let by_type: Vec<String> = model.roots[0]
            .children
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(by_type, vec!["src", "beta.md", "alpha.rs", "zebra.txt"]);

        let mut view = FileExplorerView::new(model);

        // explorer.autoReveal: False -> no-op; FocusNoScroll -> expands & selects without scrolling; True -> reveals
        view.auto_reveal = AutoRevealMode::False;
        assert!(!view.reveal_path(&deep_file, None));
        assert!(!view.model.expanded_paths.contains(&tmp.join("src")));

        view.auto_reveal = AutoRevealMode::FocusNoScroll;
        view.scroll_top = 88.0;
        assert!(view.reveal_path(&deep_file, None));
        assert!(view.model.expanded_paths.contains(&tmp.join("src")));
        assert!(view.model.expanded_paths.contains(&tmp.join("src").join("nested")));
        assert_eq!(view.model.selected_path.as_deref(), Some(deep_file.as_path()));
        assert_eq!(view.scroll_top, 88.0); // unchanged!

        // Interactive Ctrl+F filter: filter-only hides non-matches while preserving ancestors
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 400.0);
        let mut ctrl = rustcode_platform::keybindings::Modifiers::none();
        ctrl.ctrl = true;
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('f'),
                ctrl,
            )),
            bounds,
        );
        assert!(view.filter.active);
        for c in "deep".chars() {
            view.handle_event(
                &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                    KeyCode::Char(c),
                    rustcode_platform::keybindings::Modifiers::none(),
                )),
                bounds,
            );
        }
        let filtered_names: Vec<String> = view
            .flattened_rows()
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert!(filtered_names.contains(&"deep.rs".to_string()));
        assert!(filtered_names.contains(&"src".to_string()));
        assert!(!filtered_names.contains(&"zebra.txt".to_string()));

        // Toggle highlight mode shows all rows with match flag on deep.rs
        view.toggle_filter_mode();
        let all_rows = view.flattened_rows();
        assert!(all_rows.iter().any(|r| r.name == "zebra.txt" && !r.is_filter_match));
        assert!(all_rows.iter().any(|r| r.name == "deep.rs" && r.is_filter_match));

        // Escape clears and closes filter
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Escape,
                rustcode_platform::keybindings::Modifiers::none(),
            )),
            bounds,
        );
        assert!(!view.filter.active);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_explorer_trash_delete_fallback_multi_select_diagnostics_and_inline_text_input() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_exp_trash_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let sandbox = tmp.join("_sandbox_trash");
        let root_dir = tmp.join("workspace");
        std::fs::create_dir_all(root_dir.join("pkg")).unwrap();
        let f1 = root_dir.join("pkg").join("a.rs");
        let f2 = root_dir.join("pkg").join("b.rs");
        let f3 = root_dir.join("pkg").join("c.rs");
        std::fs::write(&f1, "a").unwrap();
        std::fs::write(&f2, "b").unwrap();
        std::fs::write(&f3, "c").unwrap();

        let mut model = FileExplorer::new();
        model.roots = vec![FileTreeNode::from_path(root_dir.clone())];
        model.expanded_paths.insert(root_dir.clone());
        model.expanded_paths.insert(root_dir.join("pkg"));

        let mut view = FileExplorerView::new(model);
        let mock_trash = Arc::new(MockTrashBackend::with_sandbox_dir(sandbox.clone()));
        view.set_trash_backend(mock_trash.clone());

        // Diagnostic decorations bubble up to ancestor folders
        view.set_file_diagnostics(f1.clone(), 2, 1);
        view.set_file_diagnostics(f2.clone(), 0, 3);
        let pkg_diag = view.diagnostic_counts_for(&root_dir.join("pkg"), true);
        assert_eq!(pkg_diag, DiagnosticCounts { errors: 2, warnings: 4 });
        let root_diag = view.diagnostic_counts_for(&root_dir, true);
        assert_eq!(root_diag, DiagnosticCounts { errors: 2, warnings: 4 });

        // Multi-select f1 & f2 -> bulk delete routes both through OS Trash backend
        view.model.select_single(f1.clone());
        view.model.toggle_selection(f2.clone());
        assert_eq!(view.model.selected_paths.len(), 2);
        assert!(view.start_delete());
        assert!(view.execute_confirm_delete());
        assert!(!f1.exists());
        assert!(!f2.exists());
        assert_eq!(mock_trash.trashed_paths().len(), 2);
        assert!(matches!(
            view.take_extended_action(),
            Some(ExplorerExtendedAction::BulkDeleted(paths)) if paths.len() == 2
        ));

        // Trash failure triggers explicit permanent-delete fallback confirmation instead of silent loss
        mock_trash.set_failure(Some("Recycle Bin unavailable".to_string()));
        view.model.select_single(f3.clone());
        assert!(view.start_delete());
        assert!(!view.execute_confirm_delete());
        assert!(f3.exists()); // NOT silently deleted!
        assert!(view.pending_permanent_delete_fallback.is_some());
        assert!(matches!(
            view.take_extended_action(),
            Some(ExplorerExtendedAction::TrashDeleteFailed { .. })
        ));
        // Confirming permanent delete fallback removes f3
        assert!(view.confirm_permanent_delete_fallback());
        assert!(!f3.exists());

        // Inline CRUD powered by TextInputState with live filename validation errors
        view.model.select_single(root_dir.join("pkg"));
        assert!(view.start_new_file());
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 400.0);
        // Type invalid character '?' -> immediate validation error
        view.handle_event(
            &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                KeyCode::Char('?'),
                rustcode_platform::keybindings::Modifiers::none(),
            )),
            bounds,
        );
        match &view.input_mode {
            ExplorerInputMode::NewFile { error, .. } => assert!(error.is_some()),
            other => panic!("unexpected mode: {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_explorer_name_box_edits_on_the_row_itself() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_exp_inline_row_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src").join("lib.rs"), "").unwrap();
        std::fs::write(tmp.join("b.txt"), "b").unwrap();
        std::fs::write(tmp.join("z.txt"), "z").unwrap();

        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![FileTreeNode::from_path(tmp.clone())]);
        let mut view = FileExplorerView::new(explorer);
        view.model.expanded_paths.insert(tmp.clone());
        view.model.refresh_from_disk();
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 400.0);
        let font = FontMetrics::default_monospace();
        let key = |v: &mut FileExplorerView, code: KeyCode| {
            v.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(code, Modifiers::none())),
                bounds,
            );
        };
        let type_text = |v: &mut FileExplorerView, s: &str| {
            for ch in s.chars() {
                v.handle_event(
                    &InputEvent::KeyDown(
                        KeyEvent::new(KeyCode::Char(ch), Modifiers::none())
                            .with_text(ch.to_string()),
                    ),
                    bounds,
                );
            }
        };
        let row_top = |v: &FileExplorerView, path: &Path| {
            let layout = v.compute_layout(bounds, &font);
            layout
                .file_rows
                .iter()
                .zip(&layout.row_tops)
                .find(|((row, _), _)| rustcode_platform::paths_equivalent(&row.path, path))
                .map(|(_, top)| *top)
        };

        // Rename: the box sits on the file's own row, with the name's stem selected.
        let b_top = row_top(&view, &tmp.join("b.txt")).unwrap();
        view.model.select_single(tmp.join("b.txt"));
        assert!(view.start_rename());
        let layout = view.compute_layout(bounds, &font);
        let input = layout.inline_input_rect.unwrap();
        assert_eq!(input.min_y(), b_top);
        assert_eq!(input.height(), ROW_HEIGHT);
        assert!(input.min_x() > row_indent(1));
        assert_eq!(view.inline_input_state.selection_range("b.txt"), (0, 1));
        assert_eq!(row_top(&view, &tmp.join("z.txt")), Some(b_top + ROW_HEIGHT));

        // A name that exists shows its message under the box; Escape cancels.
        type_text(&mut view, "z");
        let layout = view.compute_layout(bounds, &font);
        let error = layout.inline_error_rect.unwrap();
        assert_eq!(error.min_y(), input.max_y());
        assert!(matches!(
            &view.input_mode,
            ExplorerInputMode::Rename { error: Some(e), .. } if e == "Already exists"
        ));
        key(&mut view, KeyCode::Escape);
        assert_eq!(view.input_mode, ExplorerInputMode::None);
        assert!(tmp.join("b.txt").exists());

        // Enter commits a valid name.
        assert!(view.start_rename());
        type_text(&mut view, "c");
        key(&mut view, KeyCode::Enter);
        assert_eq!(view.input_mode, ExplorerInputMode::None);
        assert!(tmp.join("c.txt").exists() && !tmp.join("b.txt").exists());

        // New File under the workspace folder: a row of its own after the folders, so the
        // files below move down one row.
        let src_top = row_top(&view, &tmp.join("src")).unwrap();
        view.model.select_single(tmp.clone());
        assert!(view.start_new_file());
        let layout = view.compute_layout(bounds, &font);
        let input = layout.inline_input_rect.unwrap();
        assert_eq!(input.min_y(), src_top + ROW_HEIGHT);
        assert!(layout
            .file_rows
            .iter()
            .all(|(row, _)| row.path.as_os_str() != NEW_ENTRY_ROW_PATH));
        assert_eq!(row_top(&view, &tmp.join("c.txt")), Some(input.max_y()));
        key(&mut view, KeyCode::Escape);
        assert_eq!(row_top(&view, &tmp.join("c.txt")), Some(src_top + ROW_HEIGHT));

        // New Folder in a collapsed folder opens it and goes first, one level deeper.
        view.model.select_single(tmp.join("src"));
        assert!(view.start_new_folder());
        let layout = view.compute_layout(bounds, &font);
        let input = layout.inline_input_rect.unwrap();
        assert_eq!(input.min_y(), src_top + ROW_HEIGHT);
        assert!(input.min_x() > row_indent(2));
        assert_eq!(
            row_top(&view, &tmp.join("src").join("lib.rs")),
            Some(input.max_y())
        );

        // Clicking away keeps a valid name; an empty one is dropped.
        type_text(&mut view, "util");
        assert!(view.blur_inline_input());
        assert!(tmp.join("src").join("util").is_dir());
        assert!(matches!(view.last_action, Some(ExplorerAction::CreateFolder(_))));
        assert!(view.start_new_file());
        assert!(!view.blur_inline_input());
        assert_eq!(view.input_mode, ExplorerInputMode::None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_explorer_inline_crud_rejects_nul_byte_in_new_file_and_rename() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_exp_nul_reject_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let anchor = tmp.join("anchor.rs");
        std::fs::write(&anchor, "fn anchor() {}\n").unwrap();

        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![FileTreeNode::from_path(tmp.clone())]);
        let mut view = FileExplorerView::new(explorer);
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 400.0);

        let type_chars = |v: &mut FileExplorerView, s: &str| {
            for ch in s.chars() {
                let mut utf8 = [0u8; 4];
                let txt = ch.encode_utf8(&mut utf8).to_string();
                v.handle_event(
                    &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none()).with_text(txt)),
                    bounds,
                );
            }
        };

        // 1. New File with embedded NUL byte must show an inline validation error and never create "badname.rs"
        assert!(view.start_new_file());
        type_chars(&mut view, "bad\0name.rs");
        match &view.input_mode {
            ExplorerInputMode::NewFile { buffer, error, .. } => {
                assert!(buffer.contains('\0'), "NUL byte must not be silently stripped");
                assert_eq!(error.as_deref(), Some("Name contains invalid characters"));
            }
            other => panic!("expected NewFile mode, got {other:?}"),
        }
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        // Must remain in inline mode with error and NOT create any file on disk
        assert!(matches!(
            view.input_mode,
            ExplorerInputMode::NewFile { error: Some(_), .. }
        ));
        assert!(!tmp.join("badname.rs").exists());
        assert!(!tmp.join("bad").exists());

        // Cancel and verify Rename also rejects NUL bytes
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        view.model.selected_path = Some(anchor.clone());
        assert!(view.start_rename());
        type_chars(&mut view, "ren\0amed.rs");
        match &view.input_mode {
            ExplorerInputMode::Rename { buffer, error, .. } => {
                assert!(buffer.contains('\0'));
                assert_eq!(error.as_deref(), Some("Name contains invalid characters"));
            }
            other => panic!("expected Rename mode, got {other:?}"),
        }
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(anchor.exists(), "original file must not be renamed");
        assert!(!tmp.join("renamed.rs").exists());

        // 3. Cursor positioning edge cases in `insert_inline_chunk_preserving_nul`:
        // (a) Inserting `\0` before a combining accent sequence ("e\u{0301}x") lands right after `\0` (offset 1)
        let mut state = TextInputState::new();
        let mut buf = "e\u{0301}x".to_string();
        state.reset_to_end(&buf);
        let _ = state.handle_key_down(&mut buf, &KeyEvent::new(KeyCode::Home, Modifiers::none()), None);
        assert_eq!(state.cursor(&buf), 0);
        insert_inline_chunk_preserving_nul(&mut state, &mut buf, "\0");
        assert_eq!(buf, "\0e\u{0301}x");
        assert_eq!(state.cursor(&buf), 1);
        assert!(!state.has_selection(&buf));

        // (b) Replacing a selected slice with identical text ("a\0" in "a\0b") collapses selection to end of replacement (offset 2)
        let mut state2 = TextInputState::new();
        let mut buf2 = "a\0b".to_string();
        state2.reset_to_end(&buf2);
        let _ = state2.handle_key_down(&mut buf2, &KeyEvent::new(KeyCode::Home, Modifiers::none()), None);
        let shift = Modifiers {
            shift: true,
            ..Modifiers::none()
        };
        let _ = state2.handle_key_down(&mut buf2, &KeyEvent::new(KeyCode::ArrowRight, shift), None);
        let _ = state2.handle_key_down(&mut buf2, &KeyEvent::new(KeyCode::ArrowRight, shift), None);
        assert_eq!(state2.selection_range(&buf2), (0, 2));
        insert_inline_chunk_preserving_nul(&mut state2, &mut buf2, "a\0");
        assert_eq!(buf2, "a\0b");
        assert_eq!(state2.cursor(&buf2), 2);
        assert!(!state2.has_selection(&buf2));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_explorer_outline_local_history_checkboxes_and_views_welcome() {
        use rustcode_protocols::lsp::types::{DocumentSymbol, LspPosition, LspRange, SymbolKind};

        let tmp = std::env::temp_dir().join(format!(
            "rustcode_exp_outline_hist_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let hist_root = tmp.join("history");
        let file_path = tmp.join("demo.rs");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(&file_path, "fn v1() {}\n").unwrap();

        let mut view = FileExplorerView {
            show_outline: true,
            local_history_store: Some(LocalHistoryStore::new(hist_root)),
            ..Default::default()
        };
        view.set_timeline(Some(file_path.clone()), Vec::new());

        // 1. Local History snapshots: record v1 & v2, diff v1 vs v2, restore v1
        let e1 = view
            .record_local_history_snapshot(&file_path, "fn v1() {}\n", Some("Save"))
            .unwrap();
        std::fs::write(&file_path, "fn v2() { println!(\"new\"); }\n").unwrap();
        let _e2 = view
            .record_local_history_snapshot(&file_path, "fn v2() { println!(\"new\"); }\n", Some("Save"))
            .unwrap();
        assert_eq!(view.timeline.local_history.len(), 2);

        let (orig, curr) = view
            .local_history_store
            .as_ref()
            .unwrap()
            .diff_snapshot(&e1, "fn v2() { println!(\"new\"); }\n")
            .unwrap();
        assert_eq!(orig, "fn v1() {}\n");
        assert!(curr.contains("v2"));

        let restored = view.restore_local_history_entry(&e1).unwrap();
        assert_eq!(restored, "fn v1() {}\n");
        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), "fn v1() {}\n");
        assert!(matches!(
            view.take_extended_action(),
            Some(ExplorerExtendedAction::LocalHistoryRestored { .. })
        ));

        // 2. Explorer Outline pane: hierarchical DocumentSymbols, sort orders, follow cursor, filter
        view.outline.set_document_symbols(vec![
            DocumentSymbol {
                name: "Zeta".to_string(),
                detail: None,
                kind: SymbolKind::Struct,
                tags: None,
                deprecated: None,
                range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(10, 1)),
                selection_range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 4)),
                children: Some(vec![DocumentSymbol {
                    name: "run".to_string(),
                    detail: None,
                    kind: SymbolKind::Method,
                    tags: None,
                    deprecated: None,
                    range: LspRange::new(LspPosition::new(3, 4), LspPosition::new(8, 5)),
                    selection_range: LspRange::new(LspPosition::new(3, 4), LspPosition::new(3, 7)),
                    children: None,
                }]),
            },
            DocumentSymbol {
                name: "alpha".to_string(),
                detail: None,
                kind: SymbolKind::Function,
                tags: None,
                deprecated: None,
                range: LspRange::new(LspPosition::new(12, 0), LspPosition::new(15, 1)),
                selection_range: LspRange::new(LspPosition::new(12, 0), LspPosition::new(12, 5)),
                children: None,
            },
        ]);
        // Follow cursor at line 5 selects nested method `run`
        let followed = view.outline.update_cursor_position(5, 6);
        assert!(followed.as_deref().is_some_and(|id| id.contains("run")));
        // Sort by Name puts `alpha` before `Zeta`
        view.outline.set_sort_order(OutlineSortOrder::ByName);
        let rows = view.outline.flattened_rows();
        assert_eq!(rows[0].name, "alpha");
        assert_eq!(rows[1].name, "Zeta");
        assert_eq!(rows[2].name, "run");

        // 3. Contributed TreeView checkboxes (Space toggle) + viewsWelcome clickable button
        {
            let mut guard = view.contributed_trees.write();
            let mut cb_view = ContributedViewState::new(ContributedViewDescriptor {
                id: "ext.tasks".to_string(),
                name: "Tasks".to_string(),
                when: None,
            });
            cb_view.set_root_items(vec![TreeItem {
                id: Some("t1".to_string()),
                label: "Build".to_string(),
                description: None,
                tooltip: None,
                collapsible_state: TreeItemCollapsibleState::None,
                command: None,
                resource_uri: None,
                context_value: None,
                icon_path: None,
                checkbox_state: Some(TreeItemCheckbox {
                    state: 0,
                    tooltip: None,
                }),
            }]);
            cb_view.selected_item_id = Some("t1".to_string());

            let mut welcome_view = ContributedViewState::new(ContributedViewDescriptor {
                id: "ext.empty".to_string(),
                name: "Welcome Demo".to_string(),
                when: None,
            });
            welcome_view.welcome_views.push(ViewWelcomeContribution {
                view: "ext.empty".to_string(),
                contents: "No items configured yet.\n[Create Item](command:ext.createItem)".to_string(),
                when: None,
                group: None,
            });

            guard.order = vec!["ext.tasks".to_string(), "ext.empty".to_string()];
            guard.views.insert("ext.tasks".to_string(), cb_view);
            guard.views.insert("ext.empty".to_string(), welcome_view);
        }

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 500.0);
        // Pressing Space toggles checkbox on selected contributed item `t1`
        assert_eq!(
            view.handle_event(
                &InputEvent::KeyDown(rustcode_platform::render::KeyEvent::new(
                    KeyCode::Space,
                    rustcode_platform::keybindings::Modifiers::none()
                )),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            view.take_extended_action(),
            Some(ExplorerExtendedAction::ContributedCheckboxChanged {
                view_id: "ext.tasks".to_string(),
                element_id: "t1".to_string(),
                state: TreeItemCheckboxState::Checked,
            })
        );

        // Render and click the viewsWelcome action button "[Create Item](command:ext.createItem)"
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("No items configured yet."));
        assert!(scene.contains_text("Create Item"));

        let layout = view.compute_layout(bounds, &font);
        let btn_rect = layout
            .contrib_sections
            .iter()
            .find(|s| s.view_id == "ext.empty")
            .unwrap()
            .welcome_lines
            .iter()
            .find_map(|(w, r)| matches!(w, WelcomeLine::Button { .. }).then_some(*r))
            .expect("welcome button rect");
        view.handle_event(
            &InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
                Point::new(btn_rect.min_x() + 10.0, btn_rect.min_y() + 10.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.last_action,
            Some(ExplorerAction::ExecuteContributedCommand {
                command: "ext.createItem".to_string(),
                arguments: Vec::new(),
            })
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_explorer_symlink_indicators_and_loop_guard() {
        let mut root = FileTreeNode::new_dir(PathBuf::from("/workspace"));
        root.is_expanded = true;
        let mut valid_sym = FileTreeNode::new_file(PathBuf::from("/workspace/link.rs"));
        valid_sym.is_symlink = true;
        let mut broken_sym = FileTreeNode::new_file(PathBuf::from("/workspace/broken_link"));
        broken_sym.is_symlink = true;
        broken_sym.is_broken_symlink = true;
        root.children = Some(vec![valid_sym, broken_sym]);

        let mut model = FileExplorer::new();
        model.roots = vec![root];
        model.expanded_paths.insert(PathBuf::from("/workspace"));

        let view = FileExplorerView::new(model);
        let rows = view.flattened_rows();
        assert!(rows.iter().any(|r| r.name == "link.rs" && r.is_symlink && !r.is_broken_symlink));
        assert!(rows.iter().any(|r| r.name == "broken_link" && r.is_symlink && r.is_broken_symlink));

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 300.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        // Valid symlink renders arrow badge and broken symlink renders broken-link badge.
        assert!(scene.contains_text("\u{21aa}"));
        assert!(scene.contains_text("!"));

        // Symlink loop guard: when a directory's canonical path is already visited,
        // `from_path_with_options` stops recursing instead of overflowing the stack.
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_exp_symloop_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join("sub").join("inside.txt"), "ok").unwrap();
        let canonical_tmp = std::fs::canonicalize(&tmp).unwrap();
        let mut pre_visited = HashSet::new();
        pre_visited.insert(canonical_tmp);
        let guarded = FileTreeNode::from_path_with_options(
            tmp.clone(),
            &tmp,
            0,
            15,
            &[],
            ExplorerSortOrder::Default,
            &mut pre_visited,
        );
        // Because `tmp` was already in `visited_dirs`, recursion was halted immediately.
        assert!(guarded.is_dir);
        assert!(guarded.children.as_ref().is_some_and(|c| c.is_empty()));

        // Also exercise real OS symlink / broken symlink detection if the host permits creating symlinks.
        let link_target = tmp.join("sub").join("inside.txt");
        let real_link = tmp.join("real_link.txt");
        let dangling_link = tmp.join("dangling_link.txt");
        let loop_link = tmp.join("sub").join("loop_to_root");
        #[cfg(unix)]
        let sym_ok = std::os::unix::fs::symlink(&link_target, &real_link).is_ok()
            && std::os::unix::fs::symlink(tmp.join("missing.txt"), &dangling_link).is_ok()
            && std::os::unix::fs::symlink(&tmp, &loop_link).is_ok();
        #[cfg(windows)]
        let sym_ok = std::os::windows::fs::symlink_file(&link_target, &real_link).is_ok()
            && std::os::windows::fs::symlink_file(tmp.join("missing.txt"), &dangling_link).is_ok()
            && std::os::windows::fs::symlink_dir(&tmp, &loop_link).is_ok();
        if sym_ok {
            let tree = FileTreeNode::from_path(tmp.clone());
            let kids = tree.children.as_ref().unwrap();
            assert!(kids.iter().any(|n| n.name == "real_link.txt" && n.is_symlink && !n.is_broken_symlink));
            assert!(kids.iter().any(|n| n.name == "dangling_link.txt" && n.is_symlink && n.is_broken_symlink));
            let sub = kids.iter().find(|n| n.name == "sub").unwrap();
            let loop_node = sub.children.as_ref().unwrap().iter().find(|n| n.name == "loop_to_root").unwrap();
            assert!(loop_node.is_symlink);
            assert!(loop_node.children.as_ref().is_some_and(|c| c.is_empty()));
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_explorer_row_and_toolbar_hover_use_vscode_hover_colours_and_path_tooltip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("app.py");
        std::fs::write(&file, "print(1)").unwrap();
        let mut model = FileExplorer::new();
        model.roots = vec![FileTreeNode::from_path(root.clone())];
        model.expanded_paths.insert(root.clone());
        let mut view = FileExplorerView::new(model);
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 400.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        view.render(bounds, &theme, &font, &mut Scene::new());

        let layout = view.compute_layout(bounds, &font);
        let (_, row_rect) = layout
            .file_rows
            .iter()
            .find(|(r, _)| r.path == file)
            .cloned()
            .expect("file row");
        let pos = Point::new(row_rect.min_x() + 30.0, row_rect.min_y() + 4.0);
        let target = view.hover_target_at(pos, bounds).expect("row target");
        assert_eq!(target.tooltip.as_deref(), Some(file.display().to_string().as_str()));

        view.hover_pos = Some(pos);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.quads().iter().any(|q| q.bounds.min_y() == row_rect.min_y()
            && q.background == Some(theme.list_hover_bg)));

        // Icon and name share the row's centre: the icon's line box is the row, the name's
        // line box is centred in it.
        let label = scene
            .glyph_runs()
            .into_iter()
            .find(|r| r.text == "app.py")
            .cloned()
            .expect("label");
        let icon = scene
            .glyph_runs()
            .into_iter()
            .find(|r| r.font_family == "seti" && r.origin.y >= row_rect.min_y() - 0.5)
            .cloned()
            .expect("icon");
        let centre = |r: &GlyphRun| r.origin.y + r.line_height.unwrap_or(0.0) * 0.5;
        let row_centre = row_rect.min_y() + ROW_HEIGHT * 0.5;
        assert!((centre(&label) - row_centre).abs() < 0.01);
        assert!((centre(&icon) - row_centre).abs() < 0.01);

        let tool = layout.refresh_rect;
        let on_tool = Point::new(tool.min_x() + 5.0, tool.min_y() + 5.0);
        let tip = view.hover_target_at(on_tool, bounds).and_then(|t| t.tooltip);
        assert_eq!(tip.as_deref(), Some("Refresh Explorer"));
        view.hover_pos = Some(on_tool);
        let mut tool_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut tool_scene);
        assert!(tool_scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.interactive.toolbar_hover_bg)));
    }

    #[test]
    fn test_explorer_multi_select_delete_prunes_descendants_and_on_hover_indent_guides() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_exp_prune_hover_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let sandbox = tmp.join("_sandbox_trash");
        let root_dir = tmp.join("ws");
        let pkg_dir = root_dir.join("pkg");
        let sub_dir = pkg_dir.join("sub");
        let child_file = sub_dir.join("child.rs");
        let sibling_file = root_dir.join("keep.rs");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(&child_file, "fn child() {}").unwrap();
        std::fs::write(&sibling_file, "fn keep() {}").unwrap();

        let mut model = FileExplorer::new();
        model.roots = vec![FileTreeNode::from_path(root_dir.clone())];
        model.expanded_paths.insert(root_dir.clone());
        model.expanded_paths.insert(pkg_dir.clone());
        model.expanded_paths.insert(sub_dir.clone());

        let mut view = FileExplorerView::new(model);
        let mock_trash = Arc::new(MockTrashBackend::with_sandbox_dir(sandbox.clone()));
        view.set_trash_backend(mock_trash.clone());

        // 1. IndentGuidesMode::OnHover gates guide quads on tree hover state
        view.render_indent_guides = IndentGuidesMode::OnHover;
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 400.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let count_indent_guides = |scene: &Scene| {
            scene
                .quads()
                .iter()
                .filter(|q| {
                    (q.bounds.width() - 1.0).abs() < 0.01
                        && q.background == Some(theme.interactive.tree_indent_guides_stroke)
                })
                .count()
        };

        let mut scene_unhovered = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_unhovered);
        assert_eq!(count_indent_guides(&scene_unhovered), 0);

        let layout = view.compute_layout(bounds, &font);
        let inside_tree = Point::new(
            layout.file_tree_rect.min_x() + 20.0,
            layout.file_tree_rect.min_y() + 20.0,
        );
        view.handle_event(
            &InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
                position: inside_tree,
            }),
            bounds,
        );
        assert!(view.tree_hovered);
        let mut scene_hovered = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_hovered);
        assert!(count_indent_guides(&scene_hovered) > 0);

        // Moving pointer outside file tree clears hover and hides OnHover guides again
        view.handle_event(
            &InputEvent::MouseMove(rustcode_platform::render::MouseMoveEvent {
                position: Point::new(bounds.max_x() + 50.0, bounds.max_y() + 50.0),
            }),
            bounds,
        );
        assert!(!view.tree_hovered);
        let mut scene_left = Scene::new();
        view.render(bounds, &theme, &font, &mut scene_left);
        assert_eq!(count_indent_guides(&scene_left), 0);

        // 2. Multi-select delete containing parent dir + its descendants prunes descendants cleanly
        view.model.select_single(pkg_dir.clone());
        view.model.toggle_selection(sub_dir.clone());
        view.model.toggle_selection(child_file.clone());
        assert_eq!(view.model.selected_paths.len(), 3);
        assert!(view.start_delete());
        assert!(view.execute_confirm_delete());
        assert!(view.pending_permanent_delete_fallback.is_none());
        assert!(!matches!(
            view.last_extended_action,
            Some(ExplorerExtendedAction::TrashDeleteFailed { .. })
        ));
        assert!(!pkg_dir.exists());
        assert!(sibling_file.exists());
        assert_eq!(mock_trash.trashed_paths().len(), 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_explorer_default_section_visibility_and_collapse() {
        let mut root = FileTreeNode::new_dir(PathBuf::from("/ws/vscode-in-rust"));
        root.children = Some(
            (0..40)
                .map(|i| {
                    FileTreeNode::new_file(PathBuf::from(format!(
                        "/ws/vscode-in-rust/file_{i}.rs"
                    )))
                })
                .collect(),
        );
        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![root]);
        explorer
            .expanded_paths
            .insert(PathBuf::from("/ws/vscode-in-rust"));

        let mut view = FileExplorerView::new(explorer);
        assert!(
            !view.show_open_editors,
            "Open Editors must be hidden by default"
        );
        assert!(view.show_outline, "Outline must be shown by default");
        assert!(
            view.outline.collapsed,
            "Outline must be collapsed by default"
        );
        assert!(view.show_timeline, "Timeline must be enabled by default");
        assert!(
            view.timeline.collapsed,
            "Timeline must be collapsed by default"
        );

        *view.open_editors.write() = vec![OpenEditorEntry {
            uri: "file:///ws/vscode-in-rust/file_0.rs".to_string(),
            name: "file_0.rs".to_string(),
            dirty: false,
            active: true,
        }];
        view.set_timeline(
            Some(PathBuf::from("/ws/vscode-in-rust/file_0.rs")),
            Vec::new(),
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 260.0, 320.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        let layout = view.compute_layout(bounds, &font);
        assert_eq!(layout.open_header_rect.height(), 0.0);
        assert!(layout.open_rows.is_empty());
        assert!(!scene.contains_text("OPEN EDITORS"));
        assert!(!scene.contains_text("Open Editors"));

        let outline_sec = layout
            .contrib_sections
            .iter()
            .find(|s| s.view_id == OUTLINE_BUILTIN_VIEW_ID)
            .expect("Outline section must be present by default");
        assert!(outline_sec.collapsed);
        assert!(outline_sec.items.is_empty());
        assert!((outline_sec.section_rect.height() - 24.0).abs() < 0.01);

        let timeline_sec = layout
            .contrib_sections
            .iter()
            .find(|s| s.view_id == TIMELINE_BUILTIN_VIEW_ID)
            .expect("Timeline section must be present");
        assert!(timeline_sec.collapsed);
        assert!(timeline_sec.items.is_empty());
        assert!((timeline_sec.section_rect.height() - 24.0).abs() < 0.01);

        // Collapsed sections must not steal vertical space from an overflowing file tree.
        let expected_tree_h: f32 = 320.0 - 28.0 - 48.0;
        assert!(
            (layout.file_tree_rect.height() - expected_tree_h).abs() < 0.01,
            "expected file tree height {expected_tree_h}, got {}",
            layout.file_tree_rect.height()
        );
        assert!(scene.contains_text("OUTLINE"));
        assert!(scene.contains_text("TIMELINE"));
    }

    #[test]
    fn test_explorer_codicon_chevrons_and_rendered_checkboxes() {
        use rustcode_platform::render::{codicon, CODICON_FONT_FAMILY};
        use rustcode_protocols::lsp::types::{DocumentSymbol, LspPosition, LspRange, SymbolKind};

        let mut view = FileExplorerView::default();
        view.outline.collapsed = false;
        view.outline.set_document_symbols(vec![
            DocumentSymbol {
                name: "ParentStruct".to_string(),
                detail: None,
                kind: SymbolKind::Struct,
                tags: None,
                deprecated: None,
                range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(10, 1)),
                selection_range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 12)),
                children: Some(vec![DocumentSymbol {
                    name: "child_method".to_string(),
                    detail: None,
                    kind: SymbolKind::Method,
                    tags: None,
                    deprecated: None,
                    range: LspRange::new(LspPosition::new(2, 4), LspPosition::new(5, 5)),
                    selection_range: LspRange::new(LspPosition::new(2, 4), LspPosition::new(2, 16)),
                    children: None,
                }]),
            },
            DocumentSymbol {
                name: "CollapsedMod".to_string(),
                detail: None,
                kind: SymbolKind::Module,
                tags: None,
                deprecated: None,
                range: LspRange::new(LspPosition::new(12, 0), LspPosition::new(20, 1)),
                selection_range: LspRange::new(LspPosition::new(12, 0), LspPosition::new(12, 12)),
                children: Some(vec![DocumentSymbol {
                    name: "inner_fn".to_string(),
                    detail: None,
                    kind: SymbolKind::Function,
                    tags: None,
                    deprecated: None,
                    range: LspRange::new(LspPosition::new(14, 4), LspPosition::new(18, 5)),
                    selection_range: LspRange::new(
                        LspPosition::new(14, 4),
                        LspPosition::new(14, 12),
                    ),
                    children: None,
                }]),
            },
        ]);
        let collapsed_mod_id = view.outline.symbols[1].id.clone();
        view.outline.toggle_expanded(&collapsed_mod_id);

        view.set_timeline(
            Some(PathBuf::from("/repo/a.rs")),
            vec![CommitInfo {
                hash: "111aaaa".to_string(),
                author: "Alice".to_string(),
                message: "initial commit".to_string(),
                timestamp: 1_700_000_000,
            }],
        );
        view.timeline.collapsed = false;

        {
            let mut guard = view.contributed_trees.write();
            let mut tv = ContributedViewState::new(ContributedViewDescriptor {
                id: "ext.checklist".to_string(),
                name: "Task Checklist".to_string(),
                when: None,
            });
            tv.set_root_items(vec![
                TreeItem {
                    id: Some("g_open".to_string()),
                    label: "OpenGroup".to_string(),
                    description: None,
                    tooltip: None,
                    collapsible_state: TreeItemCollapsibleState::Expanded,
                    command: None,
                    resource_uri: None,
                    context_value: None,
                    icon_path: None,
                    checkbox_state: None,
                },
                TreeItem {
                    id: Some("g_closed".to_string()),
                    label: "ClosedGroup".to_string(),
                    description: None,
                    tooltip: None,
                    collapsible_state: TreeItemCollapsibleState::Collapsed,
                    command: None,
                    resource_uri: None,
                    context_value: None,
                    icon_path: None,
                    checkbox_state: None,
                },
                TreeItem {
                    id: Some("cb_unchecked".to_string()),
                    label: "Run Tests".to_string(),
                    description: None,
                    tooltip: None,
                    collapsible_state: TreeItemCollapsibleState::None,
                    command: None,
                    resource_uri: None,
                    context_value: None,
                    icon_path: None,
                    checkbox_state: Some(TreeItemCheckbox {
                        state: 0,
                        tooltip: None,
                    }),
                },
                TreeItem {
                    id: Some("cb_checked".to_string()),
                    label: "Build Release".to_string(),
                    description: None,
                    tooltip: None,
                    collapsible_state: TreeItemCollapsibleState::None,
                    command: None,
                    resource_uri: None,
                    context_value: None,
                    icon_path: None,
                    checkbox_state: Some(TreeItemCheckbox {
                        state: 1,
                        tooltip: None,
                    }),
                },
            ]);
            tv.set_child_items(
                "g_open",
                vec![TreeItem {
                    id: Some("g_leaf".to_string()),
                    label: "LeafChild".to_string(),
                    description: None,
                    tooltip: None,
                    collapsible_state: TreeItemCollapsibleState::None,
                    command: None,
                    resource_uri: None,
                    context_value: None,
                    icon_path: None,
                    checkbox_state: None,
                }],
            );
            guard.order.push("ext.checklist".to_string());
            guard.views.insert("ext.checklist".to_string(), tv);
        }

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 800.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // No ASCII chevrons or text checkboxes anywhere in the rendered scene.
        for run in scene.glyph_runs() {
            assert!(
                !run.text.contains("> ")
                    && !run.text.contains("v ")
                    && !run.text.contains("[x]")
                    && !run.text.contains("[ ]"),
                "unexpected ASCII chevron or text checkbox in glyph run: {:?}",
                run.text
            );
        }

        let chevron_down = codicon("chevron-down").unwrap().to_string();
        let chevron_right = codicon("chevron-right").unwrap().to_string();
        let check_glyph = codicon("check").unwrap().to_string();

        let down_count = scene
            .glyph_runs()
            .iter()
            .filter(|r| r.text == chevron_down && r.font_family == CODICON_FONT_FAMILY)
            .count();
        let right_count = scene
            .glyph_runs()
            .iter()
            .filter(|r| r.text == chevron_right && r.font_family == CODICON_FONT_FAMILY)
            .count();
        assert!(
            down_count >= 5,
            "expected codicon chevron-down for 3 headers + 2 expanded items, got {down_count}"
        );
        assert!(
            right_count >= 2,
            "expected codicon chevron-right for 2 collapsed items, got {right_count}"
        );

        let checkbox_quads = scene
            .quads()
            .iter()
            .filter(|q| {
                q.background == Some(theme.chrome.checkbox_bg)
                    && q.border_color == Some(theme.chrome.checkbox_border)
            })
            .count();
        assert_eq!(checkbox_quads, 2, "expected 2 rendered checkbox box quads");

        let check_count = scene
            .glyph_runs()
            .iter()
            .filter(|r| r.text == check_glyph && r.font_family == CODICON_FONT_FAMILY)
            .count();
        assert_eq!(check_count, 1, "only the checked checkbox should render a checkmark");

        // Clicking the rendered unchecked checkbox toggles it to Checked.
        let layout = view.compute_layout(bounds, &font);
        let checklist_sec = layout
            .contrib_sections
            .iter()
            .find(|s| s.view_id == "ext.checklist")
            .unwrap();
        let (_, depth, _, item_rect) = checklist_sec
            .items
            .iter()
            .find(|(n, _, _, _)| n.node_id == "cb_unchecked")
            .unwrap();
        let cb_rect = layout_contrib_item_row(*item_rect, *depth, true)
            .checkbox_rect
            .unwrap();
        let click_pt = Point::new(
            cb_rect.min_x() + cb_rect.width() * 0.5,
            cb_rect.min_y() + cb_rect.height() * 0.5,
        );
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(click_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            view.take_extended_action(),
            Some(ExplorerExtendedAction::ContributedCheckboxChanged {
                view_id: "ext.checklist".to_string(),
                element_id: "cb_unchecked".to_string(),
                state: TreeItemCheckboxState::Checked,
            })
        );

        let mut after_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut after_scene);
        let after_check_count = after_scene
            .glyph_runs()
            .iter()
            .filter(|r| r.text == check_glyph && r.font_family == CODICON_FONT_FAMILY)
            .count();
        assert_eq!(
            after_check_count, 2,
            "both checkboxes should render checkmarks after toggling"
        );
    }

    #[test]
    fn test_explorer_uppercase_section_titles_preserve_underlying_names() {
        let mut root = FileTreeNode::new_dir(PathBuf::from("/work/vscode-in-rust"));
        let mut src = FileTreeNode::new_dir(PathBuf::from("/work/vscode-in-rust/src"));
        src.children = Some(vec![FileTreeNode::new_file(PathBuf::from(
            "/work/vscode-in-rust/src/main.rs",
        ))]);
        root.children = Some(vec![src]);

        let mut explorer = FileExplorer::new();
        explorer.set_roots(vec![root]);
        explorer
            .expanded_paths
            .insert(PathBuf::from("/work/vscode-in-rust"));
        explorer
            .expanded_paths
            .insert(PathBuf::from("/work/vscode-in-rust/src"));

        let mut view = FileExplorerView::new(explorer);
        view.show_open_editors = true;
        *view.open_editors.write() = vec![OpenEditorEntry {
            uri: "file:///work/vscode-in-rust/src/main.rs".to_string(),
            name: "main.rs".to_string(),
            dirty: false,
            active: true,
        }];
        view.set_timeline(
            Some(PathBuf::from("/work/vscode-in-rust/src/main.rs")),
            Vec::new(),
        );
        {
            let mut guard = view.contributed_trees.write();
            guard.order.push("ext.proj".to_string());
            guard.views.insert(
                "ext.proj".to_string(),
                ContributedViewState::new(ContributedViewDescriptor {
                    id: "ext.proj".to_string(),
                    name: "Project Outline".to_string(),
                    when: None,
                }),
            );
        }

        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Explorer"));
        assert!(scene.contains_text("OPEN EDITORS"));
        assert!(!scene.contains_text("Open Editors"));
        assert!(scene.contains_text("VSCODE-IN-RUST"));
        assert!(!scene.contains_text("vscode-in-rust"));
        assert!(scene.contains_text("PROJECT OUTLINE"));
        assert!(!scene.contains_text("Project Outline"));
        assert!(scene.contains_text("OUTLINE"));
        assert!(scene.contains_text("TIMELINE"));

        // Non-header tree rows keep their original casing.
        assert!(scene.contains_text("src"));
        assert!(scene.contains_text("main.rs"));

        // Underlying folder/path data and accessibility metadata remain unchanged.
        let rows = view.flattened_rows();
        assert_eq!(rows[0].name, "vscode-in-rust");
        assert_eq!(rows[0].path, PathBuf::from("/work/vscode-in-rust"));
        let a11y = view.accessibility_nodes(bounds, &font);
        let file_tree = a11y
            .iter()
            .find(|n| n.id == "workbench.sidebar.explorer.tree")
            .unwrap();
        assert_eq!(file_tree.children[0].name, "vscode-in-rust");
        let contrib_tree = a11y
            .iter()
            .find(|n| n.id == "workbench.sidebar.explorer.contributed.ext.proj")
            .unwrap();
        assert_eq!(contrib_tree.name, "Project Outline");
    }
}
