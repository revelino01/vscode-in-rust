//! Extended Git operations: remotes, push/pull/fetch/sync/publish/clone, `GIT_ASKPASS`,
//! amend/signoff/GPG/undo-commit, merge/rebase/cherry-pick/revert/reset/bisect,
//! hunk/line staging, safe untracked discard, multi-repo discovery, submodules,
//! worktrees, commit graph, and incoming/outgoing commits.

use super::patch::{
    apply_selected_line_changes, build_selected_lines_patch, build_single_hunk_patch,
    extract_gutter_changes, parse_unified_diff, GitDiffHunk, GitGutterChange,
};
use super::{
    is_missing_author_identity_error, is_not_a_git_repo_stderr, parse_git_log_records, CommitInfo,
    GitBackend, GitCliBackend, GitError,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static ASKPASS_COUNTER: AtomicU64 = AtomicU64::new(1);

// ============================================================================
// Option & Result Types
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRemote {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

/// Returns `true` when a Git remote push URL indicates a read-only remote, matching
/// VS Code's `Remote.isReadOnly` (`pushUrl === undefined || pushUrl === 'no_push'`):
/// - empty / missing push URL
/// - exact case-sensitive `"no_push"` sentinel
pub fn is_read_only_push_url(push_url: &str) -> bool {
    let trimmed = push_url.trim();
    trimmed.is_empty() || trimmed == "no_push"
}

impl GitRemote {
    /// Returns `true` when this remote is read-only (missing/empty push URL or exact
    /// `"no_push"`), matching VS Code's `Remote.isReadOnly`.
    pub fn is_read_only(&self) -> bool {
        is_read_only_push_url(&self.push_url)
    }
}

/// Resolves the [`GitRemote`] for the active branch's upstream or push remote.
///
/// Precedence:
/// 1. Explicit `configured_remote` (e.g. from `git config branch.<branch>.pushRemote` or
///    `branch.<branch>.remote`). A value of `"."` denotes local-branch tracking (no remote).
/// 2. Longest `<remote.name>/` prefix match against `upstream` (e.g. `"origin/main"`,
///    `"origin/feature/foo"`, or `"team/upstream/main"`), stripping an optional `"refs/remotes/"`
///    prefix.
pub fn resolve_upstream_remote<'a>(
    configured_remote: Option<&str>,
    upstream: Option<&str>,
    remotes: &'a [GitRemote],
) -> Option<&'a GitRemote> {
    if let Some(name) = configured_remote.map(str::trim).filter(|s| !s.is_empty()) {
        if name == "." {
            return None;
        }
        if let Some(remote) = remotes.iter().find(|r| r.name == name) {
            return Some(remote);
        }
    }

    let raw_upstream = upstream.map(str::trim).filter(|s| !s.is_empty())?;
    let normalized = raw_upstream
        .strip_prefix("refs/remotes/")
        .unwrap_or(raw_upstream);

    let mut best: Option<&GitRemote> = None;
    for remote in remotes {
        if !remote.name.is_empty()
            && normalized
                .strip_prefix(remote.name.as_str())
                .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
            && best.is_none_or(|b| remote.name.len() > b.name.len())
        {
            best = Some(remote);
        }
    }
    best
}

/// Credentials supplied to Git via temporary `GIT_ASKPASS` helper (never placed on CLI).
#[derive(Clone, PartialEq, Eq)]
pub struct GitAskPassCredentials {
    pub username: Option<String>,
    pub password: String,
}

impl std::fmt::Debug for GitAskPassCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitAskPassCredentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// RAII guard managing a temporary `GIT_ASKPASS` helper script deleted on drop.
///
/// Uses a POSIX `#!/bin/sh` script on all platforms (Git on Windows invokes `GIT_ASKPASS`
/// via its bundled MSYS `/bin/sh`, avoiding `cmd.exe` quote/metacharacter expansion entirely)
/// and creates the temp file atomically with `create_new(true)` and `0o700` permissions on Unix.
pub struct GitAskPassGuard {
    script_path: PathBuf,
    username: String,
    password: String,
}

fn generate_unpredictable_token() -> String {
    let seq = ASKPASS_COUNTER.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id() as u64;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stack_addr = (&seq as *const u64) as usize as u64;

    let mut s1 = (nanos as u64) ^ (pid.rotate_left(17)) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut s2 = ((nanos >> 64) as u64) ^ stack_addr ^ (seq.rotate_left(31));

    // SplitMix64 mixing
    for s in [&mut s1, &mut s2] {
        *s = (*s ^ (*s >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        *s = (*s ^ (*s >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        *s = *s ^ (*s >> 31);
    }

    format!("{:016x}{:016x}", s1, s2)
}

impl GitAskPassGuard {
    /// Creates a temporary executable `GIT_ASKPASS` script reading credentials solely from
    /// environment variables so no secret ever appears in process command-line arguments and
    /// hostile prompt strings cannot inject shell commands.
    pub fn create(creds: &GitAskPassCredentials) -> Result<Self, GitError> {
        let script = "#!/bin/sh\n\
case \"$1\" in\n\
  *[Uu]sername*) printf '%s\\n' \"$RUSTCODE_GIT_ASKPASS_USER\" ;;\n\
  *) printf '%s\\n' \"$RUSTCODE_GIT_ASKPASS_PASS\" ;;\n\
esac\n";

        let mut last_err = None;
        for _ in 0..16 {
            let token = generate_unpredictable_token();
            let path = std::env::temp_dir().join(format!("rustcode_git_askpass_{}.sh", token));

            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o700);
            }

            match opts.open(&path) {
                Ok(mut file) => {
                    file.write_all(script.as_bytes())?;
                    file.flush()?;
                    return Ok(Self {
                        script_path: path,
                        username: creds.username.clone().unwrap_or_default(),
                        password: creds.password.clone(),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_err = Some(e);
                    continue;
                }
                Err(e) => return Err(GitError::Io(e)),
            }
        }

        Err(GitError::Io(last_err.unwrap_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "failed to allocate unique GIT_ASKPASS helper path",
            )
        })))
    }

    pub fn script_path(&self) -> &Path {
        &self.script_path
    }

    /// Configures `GIT_ASKPASS` and credential environment variables on `cmd`.
    pub fn apply_to_command(&self, cmd: &mut Command) {
        // Git on Windows runs GIT_ASKPASS via MSYS sh; forward slashes avoid backslash escaping issues.
        #[cfg(windows)]
        let askpass_val = self.script_path.to_string_lossy().replace('\\', "/");
        #[cfg(not(windows))]
        let askpass_val = self.script_path.as_os_str();

        cmd.env("GIT_ASKPASS", askpass_val)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("RUSTCODE_GIT_ASKPASS_USER", &self.username)
            .env("RUSTCODE_GIT_ASKPASS_PASS", &self.password);
    }
}

impl Drop for GitAskPassGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.script_path);
    }
}

/// Validates a caller-supplied Git argument (ref, branch, remote, commit, revision) so it
/// cannot be interpreted as a Git CLI option flag (leading `-`) or contain control chars.
pub(crate) fn validate_non_flag_arg<'a>(label: &str, value: &'a str) -> Result<&'a str, GitError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(GitError::CommandFailed {
            command: format!("git ({})", label),
            code: Some(1),
            stderr: format!("{} cannot be empty", label),
        });
    }
    if trimmed.contains('\0') || trimmed.contains('\n') || trimmed.contains('\r') {
        return Err(GitError::CommandFailed {
            command: format!("git ({})", label),
            code: Some(1),
            stderr: format!("{} contains invalid control characters", label),
        });
    }
    if trimmed.starts_with('-') {
        return Err(GitError::CommandFailed {
            command: format!("git ({})", label),
            code: Some(1),
            stderr: format!(
                "refusing flag-like {} argument starting with '-': {}",
                label, trimmed
            ),
        });
    }
    Ok(trimmed)
}

fn validate_git_url(url: &str) -> Result<&str, GitError> {
    let trimmed = validate_non_flag_arg("url", url)?;
    if trimmed.to_ascii_lowercase().starts_with("ext::") {
        return Err(GitError::CommandFailed {
            command: "git (url)".to_string(),
            code: Some(1),
            stderr: "refusing unsafe Git ext:: remote helper URL".to_string(),
        });
    }
    Ok(trimmed)
}

fn validate_git_path_arg(label: &str, path: &Path) -> Result<String, GitError> {
    let s = path.to_string_lossy().into_owned();
    if s.trim().is_empty() || s.contains('\0') || s.contains('\n') || s.contains('\r') {
        return Err(GitError::CommandFailed {
            command: format!("git ({})", label),
            code: Some(1),
            stderr: format!("invalid {} path", label),
        });
    }
    if s.starts_with('-') {
        return Err(GitError::CommandFailed {
            command: format!("git ({})", label),
            code: Some(1),
            stderr: format!(
                "refusing flag-like {} path starting with '-': {}",
                label, s
            ),
        });
    }
    Ok(s)
}

#[derive(Debug, Clone, Default)]
pub struct GitPushOptions {
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub force_with_lease: bool,
    pub set_upstream: bool,
    pub tags: bool,
    pub askpass: Option<GitAskPassCredentials>,
}

#[derive(Debug, Clone, Default)]
pub struct GitPullOptions {
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub rebase: bool,
    pub ff_only: bool,
    pub askpass: Option<GitAskPassCredentials>,
}

#[derive(Debug, Clone, Default)]
pub struct GitFetchOptions {
    pub remote: Option<String>,
    pub all: bool,
    pub prune: bool,
    pub tags: bool,
    pub askpass: Option<GitAskPassCredentials>,
}

#[derive(Debug, Clone)]
pub struct GitCloneOptions {
    pub url: String,
    pub destination: PathBuf,
    pub branch: Option<String>,
    pub depth: Option<u32>,
    pub recursive: bool,
    pub askpass: Option<GitAskPassCredentials>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCloneProgress {
    pub phase: String,
    pub percent: Option<u8>,
    pub current: Option<u64>,
    pub total: Option<u64>,
    pub raw_line: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitOptions {
    pub amend: bool,
    pub signoff: bool,
    pub gpg_sign: bool,
    pub no_verify: bool,
    pub allow_empty: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitMergeOptions {
    pub no_ff: bool,
    pub squash: bool,
    pub no_commit: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRebaseOptions {
    pub onto: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitResetMode {
    Soft,
    Mixed,
    Hard,
}

impl GitResetMode {
    pub fn as_flag(self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Hard => "--hard",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitSubmoduleStatus {
    Clean,
    Uninitialized,
    Modified,
    MergeConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSubmoduleEntry {
    pub path: PathBuf,
    pub commit_oid: String,
    pub status: GitSubmoduleStatus,
    pub describe: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitWorktreeEntry {
    pub path: PathBuf,
    pub head_oid: Option<String>,
    pub branch: Option<String>,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub is_prunable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GitAheadBehind {
    pub ahead: u32,
    pub behind: u32,
    pub upstream: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitGraphCommit {
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub author_email: String,
    pub timestamp: u64,
    pub subject: String,
    pub refs: Vec<String>,
}

// ============================================================================
// Pure Parsers (Remotes, Submodules, Worktrees, Commit Graph, Clone Progress)
// ============================================================================

/// Parses `git remote -v` output into deduplicated [`GitRemote`] entries.
///
/// Preserves URLs containing spaces and leaves `push_url` empty when a remote has no `(push)`
/// entry or an empty push URL so [`GitRemote::is_read_only`] detects fetch-only and
/// push-disabled remotes accurately.
pub fn parse_git_remotes(raw: &str) -> Vec<GitRemote> {
    enum LineKind {
        Fetch,
        Push,
        Unspecified,
    }

    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, (String, String)> = HashMap::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(ws_idx) = trimmed.find(char::is_whitespace) else {
            continue;
        };
        let name = &trimmed[..ws_idx];
        let rest = trimmed[ws_idx..].trim();
        if rest.is_empty() {
            continue;
        }

        let (url, kind) = if rest == "(fetch)" {
            ("", LineKind::Fetch)
        } else if let Some(u) = rest
            .strip_suffix(" (fetch)")
            .or_else(|| rest.strip_suffix("\t(fetch)"))
        {
            (u.trim(), LineKind::Fetch)
        } else if rest == "(push)" {
            ("", LineKind::Push)
        } else if let Some(u) = rest
            .strip_suffix(" (push)")
            .or_else(|| rest.strip_suffix("\t(push)"))
        {
            (u.trim(), LineKind::Push)
        } else {
            (rest, LineKind::Unspecified)
        };

        if !map.contains_key(name) {
            order.push(name.to_string());
        }
        let entry = map.entry(name.to_string()).or_default();
        match kind {
            LineKind::Fetch => entry.0 = url.to_string(),
            LineKind::Push => entry.1 = url.to_string(),
            LineKind::Unspecified => {
                if entry.0.is_empty() {
                    entry.0 = url.to_string();
                }
                if entry.1.is_empty() {
                    entry.1 = url.to_string();
                }
            }
        }
    }

    order
        .into_iter()
        .filter_map(|name| {
            map.remove(&name).map(|(fetch_url, push_url)| GitRemote {
                name,
                fetch_url,
                push_url,
            })
        })
        .collect()
}

/// Parses `git submodule status` output into [`GitSubmoduleEntry`] records.
pub fn parse_git_submodules(raw: &str) -> Vec<GitSubmoduleEntry> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        if line.len() < 2 {
            continue;
        }
        let status = match line.as_bytes()[0] {
            b'-' => GitSubmoduleStatus::Uninitialized,
            b'+' => GitSubmoduleStatus::Modified,
            b'U' => GitSubmoduleStatus::MergeConflict,
            _ => GitSubmoduleStatus::Clean,
        };
        let rest = line[1..].trim();
        let mut parts = rest.splitn(3, ' ');
        let Some(oid) = parts.next() else { continue };
        let Some(path) = parts.next() else { continue };
        let describe = parts
            .next()
            .map(|d| d.trim().trim_start_matches('(').trim_end_matches(')').to_string())
            .filter(|s| !s.is_empty());
        out.push(GitSubmoduleEntry {
            path: PathBuf::from(path),
            commit_oid: oid.to_string(),
            status,
            describe,
        });
    }
    out
}

/// Parses `git worktree list --porcelain` output into [`GitWorktreeEntry`] records.
pub fn parse_git_worktrees(raw: &str) -> Vec<GitWorktreeEntry> {
    let mut out = Vec::new();
    let mut current: Option<GitWorktreeEntry> = None;

    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(entry) = current.take() {
                out.push(entry);
            }
            continue;
        }
        if let Some(p) = line.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                out.push(entry);
            }
            current = Some(GitWorktreeEntry {
                path: PathBuf::from(p.trim()),
                head_oid: None,
                branch: None,
                is_bare: false,
                is_detached: false,
                is_locked: false,
                is_prunable: false,
            });
        } else if let Some(ref mut entry) = current {
            if let Some(oid) = line.strip_prefix("HEAD ") {
                entry.head_oid = Some(oid.trim().to_string());
            } else if let Some(br) = line.strip_prefix("branch ") {
                let short = br.trim().strip_prefix("refs/heads/").unwrap_or(br.trim());
                entry.branch = Some(short.to_string());
            } else if line == "bare" {
                entry.is_bare = true;
            } else if line == "detached" {
                entry.is_detached = true;
            } else if line == "locked" || line.starts_with("locked ") {
                entry.is_locked = true;
            } else if line == "prunable" || line.starts_with("prunable ") {
                entry.is_prunable = true;
            }
        }
    }

    if let Some(entry) = current.take() {
        out.push(entry);
    }

    out
}

/// Parses `git log --format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D%x1e` into commit graph entries.
pub fn parse_git_commit_graph(raw: &str) -> Vec<GitGraphCommit> {
    let mut commits = Vec::new();
    for record in raw.split('\x1e') {
        let trimmed = record.trim_matches(|c| c == '\r' || c == '\n');
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\x1f').collect();
        if parts.len() < 7 {
            continue;
        }
        let hash = parts[0].trim().to_string();
        let short_hash = parts[1].trim().to_string();
        let parents: Vec<String> = parts[2]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let author = parts[3].trim().to_string();
        let author_email = parts[4].trim().to_string();
        let timestamp = parts[5].trim().parse::<u64>().unwrap_or(0);
        let subject = parts[6].trim().to_string();
        let refs: Vec<String> = parts
            .get(7)
            .map(|r| {
                r.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        commits.push(GitGraphCommit {
            hash,
            short_hash,
            parents,
            author,
            author_email,
            timestamp,
            subject,
            refs,
        });
    }
    commits
}

/// Parses a single stderr progress line emitted by `git clone --progress` (e.g.
/// `Receiving objects:  45% (90/200), 1.2 MiB | 4.0 MiB/s`).
pub fn parse_git_clone_progress_line(line: &str) -> Option<GitCloneProgress> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (phase, rest) = match trimmed.split_once(':') {
        Some((p, r)) => (p.trim().to_string(), r.trim()),
        None => (trimmed.to_string(), ""),
    };

    let percent = rest.find('%').and_then(|pct_idx| {
        let prefix = rest[..pct_idx].trim();
        let digits: String = prefix
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        digits.parse::<u8>().ok()
    });

    let (current, total) = rest
        .find('(')
        .and_then(|open| {
            let after = &rest[open + 1..];
            let close = after.find(')')?;
            let (a, b) = after[..close].split_once('/')?;
            Some((a.trim().parse::<u64>().ok()?, b.trim().parse::<u64>().ok()?))
        })
        .map(|(c, t)| (Some(c), Some(t)))
        .unwrap_or((None, None));

    Some(GitCloneProgress {
        phase,
        percent,
        current,
        total,
        raw_line: trimmed.to_string(),
    })
}

/// Parses `git rev-list --left-right --count <local>...<remote>` output (`"<ahead>\t<behind>"`).
pub fn parse_ahead_behind(raw: &str) -> Option<(u32, u32)> {
    let mut parts = raw.split_whitespace();
    let ahead = parts.next()?.parse::<u32>().ok()?;
    let behind = parts.next()?.parse::<u32>().ok()?;
    Some((ahead, behind))
}

// ============================================================================
// Standalone Multi-Repository Discovery & Clone with Progress
// ============================================================================

/// Scans `roots` up to `max_depth` directory levels to discover all Git repositories
/// (including nested repos and submodules), returning deduplicated repository root paths.
pub fn discover_repos(roots: &[PathBuf], max_depth: usize) -> Result<Vec<PathBuf>, GitError> {
    let mut found = Vec::new();
    let mut seen_canonical: HashSet<PathBuf> = HashSet::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        // Check if `root` itself sits inside a parent Git repo
        if let Ok(Some(backend)) = GitCliBackend::discover(root) {
            let repo_path = backend.root().to_path_buf();
            let key = std::fs::canonicalize(&repo_path).unwrap_or_else(|_| repo_path.clone());
            if seen_canonical.insert(key) {
                found.push(repo_path);
            }
        }
        scan_dir_for_repos(root, 0, max_depth, &mut seen_canonical, &mut found);
    }

    found.sort();
    Ok(found)
}

fn scan_dir_for_repos(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    let git_marker = dir.join(".git");
    if git_marker.is_dir() || git_marker.is_file() {
        let key = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if seen.insert(key) {
            out.push(dir.to_path_buf());
        }
    }

    if depth >= max_depth {
        return;
    }

    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if matches!(
                name,
                ".git" | "node_modules" | "target" | ".venv" | "venv" | "__pycache__" | ".hg"
            ) {
                continue;
            }
        }
        scan_dir_for_repos(&path, depth + 1, max_depth, seen, out);
    }
}

/// Clones a Git repository with optional live progress callback and `GIT_ASKPASS` credential plumbing.
pub fn clone_repo(
    options: &GitCloneOptions,
    progress_cb: Option<&(dyn Fn(&GitCloneProgress) + Send + Sync)>,
) -> Result<GitCliBackend, GitError> {
    clone_repo_with_git_binary("git", options, progress_cb)
}

pub fn clone_repo_with_git_binary(
    git_binary: &str,
    options: &GitCloneOptions,
    progress_cb: Option<&(dyn Fn(&GitCloneProgress) + Send + Sync)>,
) -> Result<GitCliBackend, GitError> {
    let url = validate_git_url(&options.url)?;
    let dest = validate_git_path_arg("destination", &options.destination)?;
    let branch_opt = match &options.branch {
        Some(br) if !br.trim().is_empty() => Some(validate_non_flag_arg("branch", br)?),
        _ => None,
    };

    let askpass_guard = match &options.askpass {
        Some(creds) => Some(GitAskPassGuard::create(creds)?),
        None => None,
    };

    let mut cmd = Command::new(git_binary);
    cmd.arg("clone").arg("--progress");
    if let Some(br) = branch_opt {
        cmd.arg("--branch").arg(br);
    }
    if let Some(depth) = options.depth {
        cmd.arg("--depth").arg(depth.to_string());
    }
    if options.recursive {
        cmd.arg("--recursive");
    }
    cmd.arg("--").arg(url).arg(&dest);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(ref guard) = askpass_guard {
        guard.apply_to_command(&mut cmd);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(GitError::GitNotFound),
        Err(e) => return Err(GitError::Io(e)),
    };

    let mut stderr_accum = String::new();
    if let Some(mut err_pipe) = child.stderr.take() {
        let mut chunk = [0u8; 1024];
        let mut line_buf = Vec::new();
        loop {
            match err_pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    for &b in &chunk[..n] {
                        if b == b'\r' || b == b'\n' {
                            if !line_buf.is_empty() {
                                let line = String::from_utf8_lossy(&line_buf).into_owned();
                                line_buf.clear();
                                if let Some(cb) = progress_cb {
                                    if let Some(prog) = parse_git_clone_progress_line(&line) {
                                        cb(&prog);
                                    }
                                }
                                stderr_accum.push_str(&line);
                                stderr_accum.push('\n');
                            }
                        } else {
                            line_buf.push(b);
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if !line_buf.is_empty() {
            let line = String::from_utf8_lossy(&line_buf).into_owned();
            if let Some(cb) = progress_cb {
                if let Some(prog) = parse_git_clone_progress_line(&line) {
                    cb(&prog);
                }
            }
            stderr_accum.push_str(&line);
        }
    }

    let status = child.wait()?;
    if !status.success() {
        return Err(GitError::CommandFailed {
            command: format!("git clone {}", options.url),
            code: status.code(),
            stderr: stderr_accum.trim().to_string(),
        });
    }

    Ok(GitCliBackend::with_git_binary(
        options.destination.clone(),
        git_binary,
    ))
}

// ============================================================================
// GitCliBackend Extended Operations Implementation
// ============================================================================

impl GitCliBackend {
    fn run_git_with_askpass(
        &self,
        args: &[&str],
        askpass: Option<&GitAskPassCredentials>,
    ) -> Result<std::process::Output, GitError> {
        if !self.repo_root.exists() {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }
        let guard = match askpass {
            Some(c) => Some(GitAskPassGuard::create(c)?),
            None => None,
        };
        let mut cmd = self.build_command(args);
        if let Some(ref g) = guard {
            g.apply_to_command(&mut cmd);
        }
        match cmd.output() {
            Ok(out) => Ok(out),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(GitError::GitNotFound),
            Err(e) => Err(GitError::Io(e)),
        }
    }

    fn run_git_checked_with_askpass(
        &self,
        args: &[&str],
        askpass: Option<&GitAskPassCredentials>,
    ) -> Result<String, GitError> {
        let out = self.run_git_with_askpass(args, askpass)?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if out.status.success() {
            return Ok(if stdout.trim().is_empty() {
                stderr
            } else {
                stdout
            });
        }
        if is_not_a_git_repo_stderr(&stderr) {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }
        Err(GitError::CommandFailed {
            command: format!("git {}", args.join(" ")),
            code: out.status.code(),
            stderr,
        })
    }

    fn run_git_with_stdin(&self, args: &[&str], stdin_bytes: &[u8]) -> Result<Vec<u8>, GitError> {
        if !self.repo_root.exists() {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }
        let mut cmd = self.build_command(args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(GitError::GitNotFound),
            Err(e) => return Err(GitError::Io(e)),
        };

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_bytes)?;
        }

        let out = child.wait_with_output()?;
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

    // --- Remote Management & Network Ops ---

    pub fn list_remotes(&self) -> Result<Vec<GitRemote>, GitError> {
        let stdout = self.run_git_checked(&["remote", "-v"])?;
        Ok(parse_git_remotes(&String::from_utf8_lossy(&stdout)))
    }

    /// Returns the configured remote name for `branch`, preferring `branch.<branch>.pushRemote`
    /// when configured and otherwise falling back to `branch.<branch>.remote`.
    pub fn branch_remote(&self, branch: &str) -> Result<Option<String>, GitError> {
        let trimmed = branch.trim();
        if trimmed.is_empty()
            || trimmed == "(detached)"
            || trimmed.contains('\0')
            || trimmed.contains('\n')
            || trimmed.contains('\r')
        {
            return Ok(None);
        }

        for key in [
            format!("branch.{trimmed}.pushRemote"),
            format!("branch.{trimmed}.remote"),
        ] {
            let out = self.run_git(&["config", "--get", "--", &key])?;
            if out.status.success() {
                let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !value.is_empty() {
                    return Ok(Some(value));
                }
            } else {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if is_not_a_git_repo_stderr(&stderr) {
                    return Err(GitError::NotAGitRepository(self.repo_root.clone()));
                }
            }
        }
        Ok(None)
    }

    pub fn add_remote(&self, name: &str, url: &str) -> Result<(), GitError> {
        let name = validate_non_flag_arg("remote", name)?;
        let url = validate_git_url(url)?;
        self.run_git_checked(&["remote", "add", "--", name, url])?;
        Ok(())
    }

    pub fn remove_remote(&self, name: &str) -> Result<(), GitError> {
        let name = validate_non_flag_arg("remote", name)?;
        self.run_git_checked(&["remote", "remove", name])?;
        Ok(())
    }

    pub fn set_remote_url(&self, name: &str, url: &str, push: bool) -> Result<(), GitError> {
        let name = validate_non_flag_arg("remote", name)?;
        let url = validate_git_url(url)?;
        if push {
            self.run_git_checked(&["remote", "set-url", "--push", "--", name, url])?;
        } else {
            self.run_git_checked(&["remote", "set-url", "--", name, url])?;
        }
        Ok(())
    }

    pub fn push(&self, opts: &GitPushOptions) -> Result<String, GitError> {
        let remote_opt = match &opts.remote {
            Some(r) => Some(validate_non_flag_arg("remote", r)?),
            None => None,
        };
        let branch_opt = match &opts.branch {
            Some(b) => Some(validate_non_flag_arg("branch", b)?),
            None => None,
        };
        let mut args: Vec<&str> = vec!["push"];
        if opts.force_with_lease {
            args.push("--force-with-lease");
        }
        if opts.set_upstream {
            args.push("--set-upstream");
        }
        if opts.tags {
            args.push("--tags");
        }
        if remote_opt.is_some() || branch_opt.is_some() {
            args.push("--");
        }
        if let Some(remote) = remote_opt {
            args.push(remote);
        }
        if let Some(branch) = branch_opt {
            args.push(branch);
        }
        self.run_git_checked_with_askpass(&args, opts.askpass.as_ref())
    }

    pub fn pull(&self, opts: &GitPullOptions) -> Result<String, GitError> {
        let remote_opt = match &opts.remote {
            Some(r) => Some(validate_non_flag_arg("remote", r)?),
            None => None,
        };
        let branch_opt = match &opts.branch {
            Some(b) => Some(validate_non_flag_arg("branch", b)?),
            None => None,
        };
        let mut args: Vec<&str> = vec!["pull"];
        if opts.rebase {
            args.push("--rebase");
        }
        if opts.ff_only {
            args.push("--ff-only");
        }
        if remote_opt.is_some() || branch_opt.is_some() {
            args.push("--");
        }
        if let Some(remote) = remote_opt {
            args.push(remote);
        }
        if let Some(branch) = branch_opt {
            args.push(branch);
        }
        self.run_git_checked_with_askpass(&args, opts.askpass.as_ref())
    }

    pub fn fetch(&self, opts: &GitFetchOptions) -> Result<String, GitError> {
        let remote_opt = if !opts.all {
            match &opts.remote {
                Some(r) => Some(validate_non_flag_arg("remote", r)?),
                None => None,
            }
        } else {
            None
        };
        let mut args: Vec<&str> = vec!["fetch"];
        if opts.all {
            args.push("--all");
        }
        if opts.prune {
            args.push("--prune");
        }
        if opts.tags {
            args.push("--tags");
        }
        if let Some(remote) = remote_opt {
            args.push("--");
            args.push(remote);
        }
        self.run_git_checked_with_askpass(&args, opts.askpass.as_ref())
    }

    pub fn sync(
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

    pub fn publish(
        &self,
        remote: Option<&str>,
        branch: Option<&str>,
        askpass: Option<&GitAskPassCredentials>,
    ) -> Result<String, GitError> {
        let remote_name = remote.unwrap_or("origin").to_string();
        let branch_name = match branch {
            Some(b) if !b.trim().is_empty() => b.trim().to_string(),
            _ => self.current_branch()?.name,
        };
        if branch_name.is_empty() || branch_name == "(detached)" {
            return Err(GitError::CommandFailed {
                command: "git push -u".to_string(),
                code: Some(1),
                stderr: "Cannot publish detached HEAD without an explicit branch name".to_string(),
            });
        }
        self.push(&GitPushOptions {
            remote: Some(remote_name),
            branch: Some(branch_name),
            set_upstream: true,
            askpass: askpass.cloned(),
            ..Default::default()
        })
    }

    // --- Commit Ops (Amend, Signoff, GPG, No-Verify, Undo Last Commit) ---

    pub fn commit_with_options(
        &self,
        message: &str,
        options: &GitCommitOptions,
    ) -> Result<CommitInfo, GitError> {
        let trimmed = message.trim();
        if trimmed.is_empty() && !options.amend {
            return Err(GitError::EmptyCommitMessage);
        }

        let mut args: Vec<&str> = vec!["commit"];
        if options.amend {
            args.push("--amend");
        }
        if options.signoff {
            args.push("--signoff");
        }
        if options.gpg_sign {
            args.push("-S");
        }
        if options.no_verify {
            args.push("--no-verify");
        }
        if options.allow_empty {
            args.push("--allow-empty");
        }
        if trimmed.is_empty() && options.amend {
            args.push("--no-edit");
        } else {
            args.push("-m");
            args.push(trimmed);
        }

        let out = self.run_git(&args)?;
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
                command: format!("git {}", args.join(" ")),
                code: out.status.code(),
                stderr: combined,
            });
        }

        let commits = self.log(1)?;
        Ok(commits.into_iter().next().unwrap_or_else(|| CommitInfo {
            hash: "HEAD".to_string(),
            author: String::new(),
            message: trimmed.to_string(),
            timestamp: 0,
        }))
    }

    /// Soft-resets the last commit (`git reset --soft HEAD~1`), preserving its changes staged
    /// in the index. Handles root commits cleanly via `git update-ref -d HEAD`.
    pub fn undo_last_commit(&self) -> Result<(), GitError> {
        if !self.has_head_commit()? {
            return Err(GitError::CommandFailed {
                command: "git reset --soft HEAD~1".to_string(),
                code: Some(128),
                stderr: "Repository has no commits to undo".to_string(),
            });
        }
        let parent = self.run_git(&["rev-parse", "--verify", "HEAD~1"])?;
        if parent.status.success() {
            self.run_git_checked(&["reset", "--soft", "HEAD~1"])?;
        } else {
            self.run_git_checked(&["update-ref", "-d", "HEAD"])?;
        }
        Ok(())
    }

    // --- History & Branch Ops (Merge, Rebase, Cherry-Pick, Revert, Reset, Bisect) ---

    pub fn merge(&self, branch: &str, opts: &GitMergeOptions) -> Result<(), GitError> {
        let branch = validate_non_flag_arg("branch", branch)?;
        let mut args: Vec<&str> = vec!["merge"];
        if opts.no_ff {
            args.push("--no-ff");
        }
        if opts.squash {
            args.push("--squash");
        }
        if opts.no_commit {
            args.push("--no-commit");
        }
        if let Some(ref msg) = opts.message {
            args.push("-m");
            args.push(msg.as_str());
        } else {
            args.push("--no-edit");
        }
        args.push("--end-of-options");
        args.push(branch);
        self.run_git_checked(&args)?;
        Ok(())
    }

    pub fn merge_abort(&self) -> Result<(), GitError> {
        self.run_git_checked(&["merge", "--abort"])?;
        Ok(())
    }

    fn run_git_non_interactive_checked(&self, args: &[&str]) -> Result<Vec<u8>, GitError> {
        if !self.repo_root.exists() {
            return Err(GitError::NotAGitRepository(self.repo_root.clone()));
        }
        let mut cmd = self.build_command(args);
        cmd.env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true");
        let out = match cmd.output() {
            Ok(out) => out,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(GitError::GitNotFound),
            Err(e) => return Err(GitError::Io(e)),
        };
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

    pub fn merge_continue(&self) -> Result<(), GitError> {
        self.run_git_non_interactive_checked(&["merge", "--continue"])?;
        Ok(())
    }

    pub fn rebase(&self, upstream: &str, opts: &GitRebaseOptions) -> Result<(), GitError> {
        let upstream = validate_non_flag_arg("upstream", upstream)?;
        let onto_opt = match &opts.onto {
            Some(o) => Some(validate_non_flag_arg("onto", o)?),
            None => None,
        };
        let branch_opt = match &opts.branch {
            Some(b) => Some(validate_non_flag_arg("branch", b)?),
            None => None,
        };
        let mut args: Vec<&str> = vec!["rebase"];
        if let Some(onto) = onto_opt {
            args.push("--onto");
            args.push(onto);
        }
        args.push("--end-of-options");
        args.push(upstream);
        if let Some(br) = branch_opt {
            args.push(br);
        }
        self.run_git_checked(&args)?;
        Ok(())
    }

    pub fn rebase_abort(&self) -> Result<(), GitError> {
        self.run_git_checked(&["rebase", "--abort"])?;
        Ok(())
    }

    pub fn rebase_continue(&self) -> Result<(), GitError> {
        self.run_git_non_interactive_checked(&["rebase", "--continue"])?;
        Ok(())
    }

    pub fn rebase_skip(&self) -> Result<(), GitError> {
        self.run_git_checked(&["rebase", "--skip"])?;
        Ok(())
    }

    pub fn cherry_pick(&self, commit: &str) -> Result<(), GitError> {
        let commit = validate_non_flag_arg("commit", commit)?;
        self.run_git_checked(&["cherry-pick", "--end-of-options", commit])?;
        Ok(())
    }

    pub fn cherry_pick_abort(&self) -> Result<(), GitError> {
        self.run_git_checked(&["cherry-pick", "--abort"])?;
        Ok(())
    }

    pub fn cherry_pick_continue(&self) -> Result<(), GitError> {
        self.run_git_non_interactive_checked(&["cherry-pick", "--continue"])?;
        Ok(())
    }

    pub fn revert(&self, commit: &str, no_commit: bool) -> Result<(), GitError> {
        let commit = validate_non_flag_arg("commit", commit)?;
        let mut args = vec!["revert", "--no-edit"];
        if no_commit {
            args.push("--no-commit");
        }
        args.push("--end-of-options");
        args.push(commit);
        self.run_git_checked(&args)?;
        Ok(())
    }

    pub fn reset(&self, target: &str, mode: GitResetMode) -> Result<(), GitError> {
        let target = validate_non_flag_arg("target", target)?;
        self.run_git_checked(&["reset", mode.as_flag(), "--end-of-options", target])?;
        Ok(())
    }

    pub fn bisect_start(&self, bad: Option<&str>, good: &[&str]) -> Result<String, GitError> {
        let mut args = vec!["bisect", "start"];
        if let Some(b) = bad {
            args.push(validate_non_flag_arg("bisect bad rev", b)?);
            for g in good {
                args.push(validate_non_flag_arg("bisect good rev", g)?);
            }
            args.push("--");
        }
        let stdout = self.run_git_checked(&args)?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    pub fn bisect_good(&self, rev: Option<&str>) -> Result<String, GitError> {
        let mut args = vec!["bisect", "good"];
        if let Some(r) = rev {
            args.push(validate_non_flag_arg("bisect good rev", r)?);
        }
        let stdout = self.run_git_checked(&args)?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    pub fn bisect_bad(&self, rev: Option<&str>) -> Result<String, GitError> {
        let mut args = vec!["bisect", "bad"];
        if let Some(r) = rev {
            args.push(validate_non_flag_arg("bisect bad rev", r)?);
        }
        let stdout = self.run_git_checked(&args)?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    pub fn bisect_reset(&self) -> Result<String, GitError> {
        let stdout = self.run_git_checked(&["bisect", "reset"])?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    pub fn bisect_log(&self) -> Result<String, GitError> {
        let stdout = self.run_git_checked(&["bisect", "log"])?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    // --- Partial Hunk & Line Staging / Unstaging + Gutter Diff ---

    fn diff_with_context(&self, path: &Path, staged: bool, context: usize) -> Result<String, GitError> {
        let rel = self.to_repo_relative_path(path);
        let u_flag = format!("-U{}", context);
        let mut args = vec!["diff", &u_flag];
        if staged {
            args.push("--cached");
        }
        args.push("--");
        args.push(&rel);
        let stdout = self.run_git_checked(&args)?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    pub fn diff_hunks(&self, path: &Path, staged: bool) -> Result<Vec<GitDiffHunk>, GitError> {
        let raw = self.diff(path, staged)?;
        Ok(parse_unified_diff(&raw)
            .into_iter()
            .next()
            .map(|f| f.hunks)
            .unwrap_or_default())
    }

    /// Returns structured line-level diff hunks against `HEAD` for inline editor gutter diff peek.
    pub fn gutter_diff(&self, path: &Path) -> Result<Vec<GitGutterChange>, GitError> {
        let rel = self.to_repo_relative_path(path);
        let args = if self.has_head_commit()? {
            vec!["diff", "-U0", "HEAD", "--", &rel]
        } else {
            vec!["diff", "-U0", "--", &rel]
        };
        let stdout = self.run_git_checked(&args)?;
        Ok(extract_gutter_changes(&String::from_utf8_lossy(&stdout)))
    }

    pub fn stage_hunk(&self, path: &Path, hunk_index: usize) -> Result<(), GitError> {
        let raw = self.diff(path, false)?;
        let files = parse_unified_diff(&raw);
        let file = files.first().ok_or_else(|| GitError::CommandFailed {
            command: "stage_hunk".to_string(),
            code: Some(1),
            stderr: format!("No unstaged diff hunks found for {}", path.display()),
        })?;
        let patch = build_single_hunk_patch(file, hunk_index).ok_or_else(|| {
            GitError::CommandFailed {
                command: "stage_hunk".to_string(),
                code: Some(1),
                stderr: format!(
                    "Hunk index {} out of bounds (file has {} hunks)",
                    hunk_index,
                    file.hunks.len()
                ),
            }
        })?;
        self.run_git_with_stdin(&["apply", "--cached", "--unidiff-zero", "-"], patch.as_bytes())?;
        Ok(())
    }

    pub fn unstage_hunk(&self, path: &Path, hunk_index: usize) -> Result<(), GitError> {
        let raw = self.diff(path, true)?;
        let files = parse_unified_diff(&raw);
        let file = files.first().ok_or_else(|| GitError::CommandFailed {
            command: "unstage_hunk".to_string(),
            code: Some(1),
            stderr: format!("No staged diff hunks found for {}", path.display()),
        })?;
        let patch = build_single_hunk_patch(file, hunk_index).ok_or_else(|| {
            GitError::CommandFailed {
                command: "unstage_hunk".to_string(),
                code: Some(1),
                stderr: format!(
                    "Hunk index {} out of bounds (file has {} hunks)",
                    hunk_index,
                    file.hunks.len()
                ),
            }
        })?;
        self.run_git_with_stdin(
            &["apply", "--cached", "-R", "--unidiff-zero", "-"],
            patch.as_bytes(),
        )?;
        Ok(())
    }

    pub fn stage_lines(&self, path: &Path, selected_lines: &[usize]) -> Result<(), GitError> {
        let raw = self.diff_with_context(path, false, 0)?;
        let files = parse_unified_diff(&raw);
        let file = files.first().ok_or_else(|| GitError::CommandFailed {
            command: "stage_lines".to_string(),
            code: Some(1),
            stderr: format!("No unstaged diff found for {}", path.display()),
        })?;
        let set: HashSet<usize> = selected_lines.iter().copied().collect();
        let patch = build_selected_lines_patch(file, &set, false).ok_or_else(|| {
            GitError::CommandFailed {
                command: "stage_lines".to_string(),
                code: Some(1),
                stderr: "Selected lines did not match any changed lines".to_string(),
            }
        })?;
        self.run_git_with_stdin(&["apply", "--cached", "--unidiff-zero", "-"], patch.as_bytes())?;
        Ok(())
    }

    /// Stage only the changes from an in-memory editor buffer (`buffer_text`) intersecting
    /// `selected_ranges` (1-based inclusive `(start_line, end_line)`) against the current Git
    /// index (`:0:<path>`), writing the resulting blob directly into the index while preserving
    /// file mode and line endings.
    ///
    /// Returns `Ok(true)` if the index was updated, or `Ok(false)` when `selected_ranges`
    /// does not intersect any changes.
    pub fn stage_buffer_ranges(
        &self,
        path: &Path,
        buffer_text: &str,
        selected_ranges: &[(usize, usize)],
    ) -> Result<bool, GitError> {
        if selected_ranges.is_empty() {
            return Ok(false);
        }
        let rel = self.to_repo_relative_path(path);
        if rel.is_empty() || rel.contains('\0') || rel.contains('\n') || rel.contains('\r') {
            return Err(GitError::CommandFailed {
                command: "stage_buffer_ranges".to_string(),
                code: Some(1),
                stderr: format!("Invalid repository path: {}", path.display()),
            });
        }

        let ls_out = self.run_git_checked(&["ls-files", "-z", "--stage", "--", &rel])?;
        let (original_text, mode, index_rel) = match parse_ls_files_stage_info(&ls_out, &rel) {
            IndexStageLookup::StageZero { mode, index_path } => {
                let orig = self
                    .show_stage(Path::new(&index_path), 0)?
                    .unwrap_or_default();
                (orig, mode, index_path)
            }
            IndexStageLookup::Unmerged => {
                return Err(GitError::CommandFailed {
                    command: "stage_buffer_ranges".to_string(),
                    code: Some(1),
                    stderr: format!("Cannot stage selected ranges for unmerged file {}", rel),
                });
            }
            IndexStageLookup::NotTracked => {
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    let abs = if path.is_absolute() {
                        path.to_path_buf()
                    } else {
                        self.repo_root.join(path)
                    };
                    let is_exec = std::fs::metadata(&abs)
                        .map(|m| (m.permissions().mode() & 0o111) != 0)
                        .unwrap_or(false);
                    if is_exec {
                        "100755".to_string()
                    } else {
                        "100644".to_string()
                    }
                };
                #[cfg(not(unix))]
                let mode = "100644".to_string();
                (String::new(), mode, rel)
            }
        };

        let Some(staged_text) =
            apply_selected_line_changes(&original_text, buffer_text, selected_ranges)
        else {
            return Ok(false);
        };

        let path_flag = format!("--path={index_rel}");
        let hash_out = self.run_git_with_stdin(
            &["hash-object", "-w", "--stdin", &path_flag],
            staged_text.as_bytes(),
        )?;
        let oid = String::from_utf8_lossy(&hash_out).trim().to_string();
        if oid.is_empty() {
            return Err(GitError::CommandFailed {
                command: "git hash-object -w --stdin".to_string(),
                code: Some(1),
                stderr: "git hash-object returned empty object id".to_string(),
            });
        }

        self.run_git_checked(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &mode,
            &oid,
            &index_rel,
        ])?;
        Ok(true)
    }

    pub fn unstage_lines(&self, path: &Path, selected_lines: &[usize]) -> Result<(), GitError> {
        let raw = self.diff_with_context(path, true, 0)?;
        let files = parse_unified_diff(&raw);
        let file = files.first().ok_or_else(|| GitError::CommandFailed {
            command: "unstage_lines".to_string(),
            code: Some(1),
            stderr: format!("No staged diff found for {}", path.display()),
        })?;
        let set: HashSet<usize> = selected_lines.iter().copied().collect();
        let patch = build_selected_lines_patch(file, &set, true).ok_or_else(|| {
            GitError::CommandFailed {
                command: "unstage_lines".to_string(),
                code: Some(1),
                stderr: "Selected lines did not match any staged changed lines".to_string(),
            }
        })?;
        self.run_git_with_stdin(
            &["apply", "--cached", "-R", "--unidiff-zero", "-"],
            patch.as_bytes(),
        )?;
        Ok(())
    }

    // --- Confirmed Tracked & Untracked Discard ---

    pub fn discard_tracked(&self, path: &Path) -> Result<(), GitError> {
        self.discard(path)
    }

    /// Safely deletes an untracked file or directory inside the repository, enforcing strict
    /// path-traversal checks, case-insensitive `.git` protection, symlink/junction leaf-only
    /// removal, and verifying the path is not Git-tracked.
    pub fn discard_untracked(&self, path: &Path) -> Result<(), GitError> {
        let is_dot_git = |seg: &std::ffi::OsStr| -> bool {
            seg.to_string_lossy()
                .trim_end_matches(['.', ' '])
                .eq_ignore_ascii_case(".git")
        };

        // Reject explicit parent-dir traversal (`..`) and `.git` paths (case-insensitively)
        for comp in path.components() {
            match comp {
                Component::ParentDir => {
                    return Err(GitError::CommandFailed {
                        command: "discard_untracked".to_string(),
                        code: Some(1),
                        stderr: format!("Path traversal rejected: {}", path.display()),
                    });
                }
                Component::Normal(seg) if is_dot_git(seg) => {
                    return Err(GitError::CommandFailed {
                        command: "discard_untracked".to_string(),
                        code: Some(1),
                        stderr: "Refusing to delete inside .git directory".to_string(),
                    });
                }
                _ => {}
            }
        }

        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.repo_root.join(path)
        };

        // Resolve normalized leaf (`canon_parent.join(file_name)`) FIRST so any trailing `/`
        // or `/.` is stripped before `symlink_metadata`, ensuring symlinks/junctions are never followed.
        let file_name = candidate.file_name().ok_or_else(|| GitError::CommandFailed {
            command: "discard_untracked".to_string(),
            code: Some(1),
            stderr: format!(
                "Refusing to delete repository root or invalid path: {}",
                path.display()
            ),
        })?;
        if is_dot_git(file_name) {
            return Err(GitError::CommandFailed {
                command: "discard_untracked".to_string(),
                code: Some(1),
                stderr: "Refusing to delete .git internals".to_string(),
            });
        }
        let parent = candidate.parent().ok_or_else(|| GitError::CommandFailed {
            command: "discard_untracked".to_string(),
            code: Some(1),
            stderr: format!("Path has no parent directory: {}", path.display()),
        })?;

        let canon_root = std::fs::canonicalize(&self.repo_root)?;
        let canon_parent = std::fs::canonicalize(parent)?;
        if !canon_parent.starts_with(&canon_root) {
            return Err(GitError::CommandFailed {
                command: "discard_untracked".to_string(),
                code: Some(1),
                stderr: format!(
                    "Refusing to delete path outside repository root: {}",
                    path.display()
                ),
            });
        }

        let safe_target = canon_parent.join(file_name);
        if safe_target == canon_root {
            return Err(GitError::CommandFailed {
                command: "discard_untracked".to_string(),
                code: Some(1),
                stderr: "Refusing to delete repository root".to_string(),
            });
        }

        let rel = safe_target
            .strip_prefix(&canon_root)
            .map_err(|_| GitError::CommandFailed {
                command: "discard_untracked".to_string(),
                code: Some(1),
                stderr: "Path not contained within repository root".to_string(),
            })?;
        if rel
            .components()
            .any(|c| matches!(c, Component::Normal(s) if is_dot_git(s)))
        {
            return Err(GitError::CommandFailed {
                command: "discard_untracked".to_string(),
                code: Some(1),
                stderr: "Refusing to delete .git internals".to_string(),
            });
        }

        // Inspect normalized leaf WITHOUT following symlinks/junctions
        let meta = std::fs::symlink_metadata(&safe_target)?;

        // Guard: must NOT be tracked in Git index
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let tracked_check = self.run_git(&["ls-files", "--error-unmatch", "--", &rel_str])?;
        if tracked_check.status.success() {
            return Err(GitError::CommandFailed {
                command: "discard_untracked".to_string(),
                code: Some(1),
                stderr: format!(
                    "Path '{}' is tracked by Git; use discard_tracked instead",
                    rel_str
                ),
            });
        }

        #[cfg(windows)]
        let is_link_or_reparse = {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            meta.file_type().is_symlink()
                || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        };
        #[cfg(not(windows))]
        let is_link_or_reparse = meta.file_type().is_symlink();

        if is_link_or_reparse {
            // Remove ONLY the symlink/junction entry itself (never follow or recurse into target).
            // On Windows, directory symlinks & junctions require `remove_dir` rather than `remove_file`.
            if let Err(err) = std::fs::remove_file(&safe_target) {
                #[cfg(windows)]
                {
                    if std::fs::remove_dir(&safe_target).is_ok() {
                        return Ok(());
                    }
                }
                return Err(GitError::Io(err));
            }
        } else if meta.is_dir() {
            std::fs::remove_dir_all(&safe_target)?;
        } else {
            std::fs::remove_file(&safe_target)?;
        }
        Ok(())
    }

    // --- Submodules, Worktrees, Commit Graph & Incoming/Outgoing ---

    pub fn list_submodules(&self) -> Result<Vec<GitSubmoduleEntry>, GitError> {
        let stdout = self.run_git_checked(&["submodule", "status"])?;
        Ok(parse_git_submodules(&String::from_utf8_lossy(&stdout)))
    }

    pub fn submodule_update(&self, init: bool, recursive: bool) -> Result<(), GitError> {
        let mut args = vec!["submodule", "update"];
        if init {
            args.push("--init");
        }
        if recursive {
            args.push("--recursive");
        }
        self.run_git_checked(&args)?;
        Ok(())
    }

    pub fn list_worktrees(&self) -> Result<Vec<GitWorktreeEntry>, GitError> {
        let stdout = self.run_git_checked(&["worktree", "list", "--porcelain"])?;
        Ok(parse_git_worktrees(&String::from_utf8_lossy(&stdout)))
    }

    pub fn add_worktree(
        &self,
        path: &Path,
        branch_or_ref: &str,
        create_branch: bool,
    ) -> Result<(), GitError> {
        let path_str = validate_git_path_arg("worktree path", path)?;
        let branch_or_ref = validate_non_flag_arg("branch_or_ref", branch_or_ref)?;
        if create_branch {
            self.run_git_checked(&["worktree", "add", "-b", branch_or_ref, "--", &path_str])?;
        } else {
            self.run_git_checked(&["worktree", "add", "--", &path_str, branch_or_ref])?;
        }
        Ok(())
    }

    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<(), GitError> {
        let path_str = validate_git_path_arg("worktree path", path)?;
        if force {
            self.run_git_checked(&["worktree", "remove", "--force", "--", &path_str])?;
        } else {
            self.run_git_checked(&["worktree", "remove", "--", &path_str])?;
        }
        Ok(())
    }

    pub fn ahead_behind(
        &self,
        local_rev: Option<&str>,
        remote_rev: Option<&str>,
    ) -> Result<GitAheadBehind, GitError> {
        let local = match local_rev {
            Some(r) => validate_non_flag_arg("local_rev", r)?,
            None => "HEAD",
        };
        let (remote, upstream_name) = if let Some(r) = remote_rev {
            let valid = validate_non_flag_arg("remote_rev", r)?;
            (valid.to_string(), Some(valid.to_string()))
        } else {
            let up = self.run_git(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])?;
            if !up.status.success() {
                return Ok(GitAheadBehind {
                    ahead: 0,
                    behind: 0,
                    upstream: None,
                });
            }
            let u = String::from_utf8_lossy(&up.stdout).trim().to_string();
            (u.clone(), Some(u))
        };

        let range = format!("{}...{}", local, remote);
        let stdout = self.run_git_checked(&[
            "rev-list",
            "--left-right",
            "--count",
            "--end-of-options",
            &range,
        ])?;
        let raw = String::from_utf8_lossy(&stdout);
        let (ahead, behind) = parse_ahead_behind(&raw).unwrap_or((0, 0));
        Ok(GitAheadBehind {
            ahead,
            behind,
            upstream: upstream_name,
        })
    }

    pub fn incoming_commits(&self, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let ab = self.ahead_behind(None, None)?;
        let Some(upstream) = ab.upstream else {
            return Ok(Vec::new());
        };
        let range = format!("HEAD..{}", upstream);
        let limit_str = limit.to_string();
        let stdout = self.run_git_checked(&[
            "log",
            "-n",
            &limit_str,
            "--format=%H%x1f%an <%ae>%x1f%at%x1f%s%x1e",
            &range,
        ])?;
        Ok(parse_git_log_records(&String::from_utf8_lossy(&stdout)))
    }

    pub fn outgoing_commits(&self, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let ab = self.ahead_behind(None, None)?;
        let Some(upstream) = ab.upstream else {
            return Ok(Vec::new());
        };
        let range = format!("{}..HEAD", upstream);
        let limit_str = limit.to_string();
        let stdout = self.run_git_checked(&[
            "log",
            "-n",
            &limit_str,
            "--format=%H%x1f%an <%ae>%x1f%at%x1f%s%x1e",
            &range,
        ])?;
        Ok(parse_git_log_records(&String::from_utf8_lossy(&stdout)))
    }

    pub fn commit_graph(
        &self,
        limit: usize,
        all_refs: bool,
    ) -> Result<Vec<GitGraphCommit>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_str = limit.to_string();
        let mut args = vec!["log", "--topo-order", "-n", &limit_str];
        if all_refs {
            args.push("--all");
        }
        args.push("--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%s%x1f%D%x1e");
        let out = self.run_git(&args)?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if is_not_a_git_repo_stderr(&stderr) {
                return Err(GitError::NotAGitRepository(self.repo_root.clone()));
            }
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("does not have any commits yet")
                || lower.contains("bad default revision")
                || lower.contains("unknown revision")
            {
                return Ok(Vec::new());
            }
            return Err(GitError::CommandFailed {
                command: "git log --topo-order".to_string(),
                code: out.status.code(),
                stderr,
            });
        }
        Ok(parse_git_commit_graph(&String::from_utf8_lossy(&out.stdout)))
    }
}

enum IndexStageLookup {
    NotTracked,
    StageZero { mode: String, index_path: String },
    Unmerged,
}

fn parse_ls_files_stage_info(stdout: &[u8], expected_rel: &str) -> IndexStageLookup {
    let mut fallback_stage_zero: Option<(String, String)> = None;
    let mut saw_unmerged = false;

    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let record_str = String::from_utf8_lossy(record);
        let Some((meta, path_part)) = record_str.split_once('\t') else {
            continue;
        };
        let exact = path_part == expected_rel;
        let case_match = !exact && path_part.eq_ignore_ascii_case(expected_rel);
        if !exact && !case_match {
            continue;
        }
        let mut parts = meta.split_whitespace();
        let Some(mode) = parts.next() else { continue };
        let Some(_oid) = parts.next() else { continue };
        let Some(stage) = parts.next() else { continue };
        if stage == "0" {
            if exact {
                return IndexStageLookup::StageZero {
                    mode: mode.to_string(),
                    index_path: path_part.to_string(),
                };
            }
            if fallback_stage_zero.is_none() {
                fallback_stage_zero = Some((mode.to_string(), path_part.to_string()));
            }
        } else {
            saw_unmerged = true;
        }
    }

    if let Some((mode, index_path)) = fallback_stage_zero {
        IndexStageLookup::StageZero { mode, index_path }
    } else if saw_unmerged {
        IndexStageLookup::Unmerged
    } else {
        IndexStageLookup::NotTracked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_git_remotes_detects_read_only_push_urls_and_fetch_only_remotes() {
        let raw = "\
origin\thttps://github.com/org/repo.git (fetch)\n\
origin\thttps://github.com/org/repo.git (push)\n\
upstream\thttps://github.com/upstream/repo.git (fetch)\n\
upstream\tno_push (push)\n\
disabled_upper\thttps://example.invalid/a.git (fetch)\n\
disabled_upper\tDISABLE (push)\n\
disabled_full\thttps://example.invalid/b.git (fetch)\n\
disabled_full\tdisabled (push)\n\
anon\tgit://example.invalid/repo.git (fetch)\n\
anon\tgit://example.invalid/repo.git (push)\n\
fetch_only\thttps://example.invalid/readonly.git (fetch)\n\
empty_push\thttps://example.invalid/empty.git (fetch)\n\
empty_push\t (push)\n\
local_spaces\tC:\\My Repos\\origin.git (fetch)\n\
local_spaces\tC:\\My Repos\\origin.git (push)\n";

        let remotes = parse_git_remotes(raw);
        assert_eq!(remotes.len(), 8);

        assert_eq!(remotes[0].name, "origin");
        assert!(!remotes[0].is_read_only());

        assert_eq!(remotes[1].name, "upstream");
        assert_eq!(remotes[1].push_url, "no_push");
        assert!(remotes[1].is_read_only());

        assert_eq!(remotes[2].name, "disabled_upper");
        assert!(!remotes[2].is_read_only());

        assert_eq!(remotes[3].name, "disabled_full");
        assert!(!remotes[3].is_read_only());

        assert_eq!(remotes[4].name, "anon");
        assert_eq!(remotes[4].push_url, "git://example.invalid/repo.git");
        assert!(!remotes[4].is_read_only());

        assert_eq!(remotes[5].name, "fetch_only");
        assert_eq!(remotes[5].fetch_url, "https://example.invalid/readonly.git");
        assert!(remotes[5].push_url.is_empty());
        assert!(remotes[5].is_read_only());

        assert_eq!(remotes[6].name, "empty_push");
        assert!(remotes[6].push_url.is_empty());
        assert!(remotes[6].is_read_only());

        assert_eq!(remotes[7].name, "local_spaces");
        assert_eq!(remotes[7].fetch_url, "C:\\My Repos\\origin.git");
        assert_eq!(remotes[7].push_url, "C:\\My Repos\\origin.git");
        assert!(!remotes[7].is_read_only());

        // VS Code parity (`git.ts:3312`): only missing/empty push URL or exact case-sensitive
        // `"no_push"` is read-only. `git://`, other sentinels, and different casing are NOT.
        assert!(is_read_only_push_url(""));
        assert!(is_read_only_push_url("   "));
        assert!(is_read_only_push_url("no_push"));
        assert!(!is_read_only_push_url("git@github.com:org/repo.git"));
        assert!(!is_read_only_push_url("git+ssh://git@github.com/org/repo.git"));
        assert!(!is_read_only_push_url("git://example.invalid/repo.git"));
        assert!(!is_read_only_push_url("GIT://example.invalid/repo.git"));
        assert!(!is_read_only_push_url("NO_PUSH"));
        assert!(!is_read_only_push_url("No_Push"));
        assert!(!is_read_only_push_url("no-push"));
        assert!(!is_read_only_push_url("nopush"));
        assert!(!is_read_only_push_url("disabled"));
        assert!(!is_read_only_push_url("disable"));
    }

    #[test]
    fn resolve_upstream_remote_handles_configured_remote_and_slashed_names() {
        let remotes = vec![
            GitRemote {
                name: "origin".to_string(),
                fetch_url: "https://example.invalid/origin.git".to_string(),
                push_url: "https://example.invalid/origin.git".to_string(),
            },
            GitRemote {
                name: "team".to_string(),
                fetch_url: "https://example.invalid/team.git".to_string(),
                push_url: "https://example.invalid/team.git".to_string(),
            },
            GitRemote {
                name: "team/upstream".to_string(),
                fetch_url: "https://example.invalid/upstream.git".to_string(),
                push_url: "no_push".to_string(),
            },
        ];

        // Standard upstream with slashed branch name.
        let r1 = resolve_upstream_remote(None, Some("origin/feature/auth/login"), &remotes)
            .expect("origin remote");
        assert_eq!(r1.name, "origin");
        assert!(!r1.is_read_only());

        // Slashed remote name matches longest prefix when configured_remote is absent.
        let r2 = resolve_upstream_remote(None, Some("team/upstream/feature/x"), &remotes)
            .expect("team/upstream remote");
        assert_eq!(r2.name, "team/upstream");
        assert!(r2.is_read_only());

        // Explicit configured_remote disambiguates `team` tracking branch `upstream/main`.
        let r3 = resolve_upstream_remote(Some("team"), Some("team/upstream/main"), &remotes)
            .expect("configured team remote");
        assert_eq!(r3.name, "team");
        assert!(!r3.is_read_only());

        // Local-branch tracking (`"."`) resolves to None.
        assert!(resolve_upstream_remote(Some("."), Some("main"), &remotes).is_none());

        // Full `refs/remotes/...` upstream ref is normalized cleanly.
        let r4 = resolve_upstream_remote(None, Some("refs/remotes/team/upstream/main"), &remotes)
            .expect("refs/remotes normalized");
        assert_eq!(r4.name, "team/upstream");
        assert!(r4.is_read_only());

        // No upstream and no configured remote returns None.
        assert!(resolve_upstream_remote(None, None, &remotes).is_none());
    }
}
