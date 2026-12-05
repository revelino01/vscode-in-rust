//! Dev Containers: `devcontainer.json` discovery/parsing, variable substitution,
//! Docker & Podman CLI orchestration (single-container, Dockerfile build, `dockerComposeFile`
//! multi-service compose, Features install ordering & invocation, `customizations.vscode`
//! + legacy fallback, validated dotfiles, GPU flags, `portsAttributes`, and Rebuild Container).

use crate::mux::BoxFuture;
use crate::protocol::RemoteError;
use crate::ssh::{parse_uname, shell_quote};
use crate::transport::{CommandSpec, TransportSpec};
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

/// Label recording the host folder a container was created for (VS Code compatible).
pub const LABEL_LOCAL_FOLDER: &str = "devcontainer.local_folder";
/// Label recording the config file a container was created from (VS Code compatible).
pub const LABEL_CONFIG_FILE: &str = "devcontainer.config_file";
/// Default in-container install path of the server.
pub const DEFAULT_CONTAINER_SERVER_PATH: &str = "/tmp/.rustcode-server/bin/rustcode-server";
/// Default dotfiles clone target inside the container.
pub const DEFAULT_DOTFILES_TARGET_PATH: &str = "~/dotfiles";

/// Regex compilation size bound for `portsAttributes` patterns (ReDoS guard).
const PORT_REGEX_SIZE_LIMIT: usize = 64 * 1024;

/// Container runtime kind detected from `remote.containers.dockerPath`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContainerRuntimeKind {
    #[default]
    Docker,
    Podman,
}

impl ContainerRuntimeKind {
    /// Detect `Podman` vs `Docker` from a CLI binary path (e.g. `podman`, `/usr/bin/podman`,
    /// `podman.exe`).
    pub fn from_binary(docker_path: &str) -> Self {
        let base = Path::new(docker_path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if base == "podman" || base.starts_with("podman-") {
            Self::Podman
        } else {
            Self::Docker
        }
    }
}

/// How to invoke Compose (`docker compose`, legacy `docker-compose`, or `podman compose`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposeRuntime {
    /// `<docker> compose ...` (Docker Compose v2 plugin).
    DockerComposePlugin,
    /// Standalone `docker-compose` v1 binary.
    DockerComposeLegacy(String),
    /// `<podman> compose ...` (or `podman-compose`).
    PodmanCompose,
}

impl ComposeRuntime {
    pub fn program_and_prefix(&self, docker_binary: &str) -> (String, Vec<String>) {
        match self {
            Self::DockerComposePlugin | Self::PodmanCompose => {
                (docker_binary.to_string(), vec!["compose".to_string()])
            }
            Self::DockerComposeLegacy(bin) => (bin.clone(), Vec::new()),
        }
    }
}

/// Rootless Podman runtime options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodmanOptions {
    /// Pass `--userns=keep-id` so host UID maps cleanly to the container user.
    pub userns_keep_id: bool,
    /// Optional SELinux bind-mount relabel value (`"shared"` or `"private"`).
    pub relabel_bind_mounts: Option<String>,
}

impl Default for PodmanOptions {
    fn default() -> Self {
        Self {
            userns_keep_id: true,
            relabel_bind_mounts: None,
        }
    }
}

/// `shutdownAction` from `devcontainer.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShutdownAction {
    None,
    StopContainer,
    StopCompose,
}

/// `onAutoForward` policy from `portsAttributes` / `otherPortsAttributes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OnAutoForward {
    #[default]
    Notify,
    OpenBrowser,
    OpenBrowserOnce,
    OpenPreview,
    Silent,
    Ignore,
}

impl OnAutoForward {
    pub fn as_badge(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::OpenBrowser => "browser",
            Self::OpenBrowserOnce => "browser-once",
            Self::OpenPreview => "preview",
            Self::Silent => "silent",
            Self::Ignore => "ignore",
        }
    }
}

/// Partial port attributes as declared under `portsAttributes` or `otherPortsAttributes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortAttributes {
    pub label: Option<String>,
    pub on_auto_forward: Option<OnAutoForward>,
    pub protocol: Option<String>,
    pub require_local_port: Option<bool>,
    pub elevate_if_needed: Option<bool>,
}

/// Fully resolved port attributes for a specific port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPortAttributes {
    pub label: Option<String>,
    pub on_auto_forward: OnAutoForward,
    pub protocol: String,
    pub require_local_port: bool,
    pub elevate_if_needed: bool,
}

impl Default for ResolvedPortAttributes {
    fn default() -> Self {
        Self {
            label: None,
            on_auto_forward: OnAutoForward::Notify,
            protocol: "http".to_string(),
            require_local_port: false,
            elevate_if_needed: false,
        }
    }
}

impl ResolvedPortAttributes {
    fn apply(&mut self, attrs: &PortAttributes) {
        if let Some(label) = &attrs.label {
            self.label = Some(label.clone());
        }
        if let Some(oaf) = attrs.on_auto_forward {
            self.on_auto_forward = oaf;
        }
        if let Some(proto) = &attrs.protocol {
            let norm = proto.trim().to_ascii_lowercase();
            if !norm.is_empty() {
                self.protocol = norm;
            }
        }
        if let Some(req) = attrs.require_local_port {
            self.require_local_port = req;
        }
        if let Some(elev) = attrs.elevate_if_needed {
            self.elevate_if_needed = elev;
        }
    }
}

/// Resolve `portsAttributes` + `otherPortsAttributes` using VS Code precedence:
/// exact port key > port range (`"4000-4010"`) > regex key > `otherPortsAttributes` > default.
pub fn resolve_port_attributes(
    ports_attributes: &BTreeMap<String, PortAttributes>,
    other_ports_attributes: Option<&PortAttributes>,
    port: u16,
    process_name: Option<&str>,
) -> ResolvedPortAttributes {
    let mut resolved = ResolvedPortAttributes::default();
    if let Some(other) = other_ports_attributes {
        resolved.apply(other);
    }

    let port_str = port.to_string();
    let mut exact_match: Option<&PortAttributes> = None;
    let mut range_match: Option<(u16, &PortAttributes)> = None;
    let mut regex_match: Option<&PortAttributes> = None;

    for (key, attrs) in ports_attributes {
        let trimmed = key.trim();
        if trimmed == port_str {
            exact_match = Some(attrs);
            continue;
        }
        if let Some((_, p)) = trimmed.rsplit_once(':') {
            if p.parse::<u16>().ok() == Some(port) {
                exact_match = Some(attrs);
                continue;
            }
        }
        if let Some((start_s, end_s)) = trimmed.split_once('-') {
            if let (Ok(start), Ok(end)) = (start_s.trim().parse::<u16>(), end_s.trim().parse::<u16>()) {
                if start <= port && port <= end {
                    let span = end.saturating_sub(start);
                    if range_match.is_none_or(|(best_span, _)| span < best_span) {
                        range_match = Some((span, attrs));
                    }
                    continue;
                }
            }
        }
        // Only treat non-numeric, non-range keys as regular expressions.
        if regex_match.is_none() && trimmed.parse::<u16>().is_err() {
            if let Ok(re) = RegexBuilder::new(trimmed)
                .size_limit(PORT_REGEX_SIZE_LIMIT)
                .build()
            {
                let matched_proc = process_name.is_some_and(|p| re.is_match(p));
                let matched_port = re.is_match(&port_str);
                if matched_proc || matched_port {
                    regex_match = Some(attrs);
                }
            }
        }
    }

    if let Some(attrs) = regex_match {
        resolved.apply(attrs);
    }
    if let Some((_, attrs)) = range_match {
        resolved.apply(attrs);
    }
    if let Some(attrs) = exact_match {
        resolved.apply(attrs);
    }
    resolved
}

/// `hostRequirements.gpu`: `true`, `false`, `"optional"`, or `{ "cores": ..., "memory": ... }`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum GpuRequirement {
    Bool(bool),
    Mode(String),
    Details(serde_json::Map<String, Value>),
}

impl GpuRequirement {
    /// Whether GPU passthrough (`--gpus all`) should be enabled.
    pub fn wants_gpu(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Mode(s) => matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "true" | "optional" | "required" | "all"
            ),
            Self::Details(_) => true,
        }
    }
}

/// `hostRequirements` section of `devcontainer.json`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostRequirements {
    pub cpus: Option<u32>,
    pub memory: Option<String>,
    pub storage: Option<String>,
    pub gpu: Option<GpuRequirement>,
}

/// `dotfiles.*` user settings applied inside a created dev container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DotfilesConfig {
    pub repository: String,
    #[serde(default = "default_dotfiles_target")]
    pub target_path: String,
    #[serde(default)]
    pub install_command: Option<String>,
}

fn default_dotfiles_target() -> String {
    DEFAULT_DOTFILES_TARGET_PATH.to_string()
}

fn contains_shell_metachar(s: &str) -> bool {
    s.chars().any(|c| {
        c == '\0'
            || c.is_control()
            || matches!(
                c,
                ';' | '&' | '|' | '$' | '`' | '(' | ')' | '<' | '>' | '\'' | '"' | '*' | '?' | '[' | ']' | '{' | '}' | '!' | '\\'
            )
    })
}

impl DotfilesConfig {
    /// Validate repository URL, target path, and optional install command against option
    /// injection (`git clone --upload-pack=...`) and shell injection.
    pub fn validate(&self) -> Result<String, DevContainerError> {
        let repo = self.repository.trim();
        if repo.is_empty() || repo.len() > 512 {
            return Err(DevContainerError::Invalid {
                path: "dotfiles.repository".into(),
                message: "repository must be non-empty and <= 512 chars".into(),
            });
        }
        if repo.starts_with('-') || repo.chars().any(char::is_whitespace) || contains_shell_metachar(repo) {
            return Err(DevContainerError::Invalid {
                path: "dotfiles.repository".into(),
                message: format!("unsafe dotfiles repository '{repo}'"),
            });
        }
        let normalized_repo = if repo.starts_with("https://")
            || repo.starts_with("http://")
            || repo.starts_with("ssh://")
            || repo.starts_with("git@")
        {
            repo.to_string()
        } else if let Some((owner, name)) = repo.split_once('/') {
            let valid_part = |p: &str| {
                !p.is_empty()
                    && p != "."
                    && p != ".."
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            };
            if valid_part(owner) && valid_part(name) && !name.contains('/') {
                format!("https://github.com/{owner}/{name}.git")
            } else {
                return Err(DevContainerError::Invalid {
                    path: "dotfiles.repository".into(),
                    message: format!("unsupported dotfiles repository format '{repo}'"),
                });
            }
        } else {
            return Err(DevContainerError::Invalid {
                path: "dotfiles.repository".into(),
                message: format!("unsupported dotfiles repository URL '{repo}'"),
            });
        };

        let target = self.target_path.trim();
        if target.is_empty()
            || target.starts_with('-')
            || contains_shell_metachar(target)
            || target.split('/').any(|seg| seg == "..")
        {
            return Err(DevContainerError::Invalid {
                path: "dotfiles.targetPath".into(),
                message: format!("unsafe dotfiles targetPath '{target}'"),
            });
        }

        if let Some(cmd) = &self.install_command {
            let trimmed = cmd.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('-')
                || contains_shell_metachar(trimmed)
                || trimmed.split('/').any(|seg| seg == "..")
            {
                return Err(DevContainerError::Invalid {
                    path: "dotfiles.installCommand".into(),
                    message: format!(
                        "unsafe dotfiles installCommand '{trimmed}': shell metacharacters, options, and '..' are disallowed"
                    ),
                });
            }
        }

        Ok(normalized_repo)
    }

    /// Safe `git clone` argv (`--` terminates git option parsing).
    pub fn clone_argv(&self) -> Result<Vec<String>, DevContainerError> {
        let repo = self.validate()?;
        let target = self.target_path.trim();
        let script = format!(
            "if [ ! -d {t} ]; then git clone --depth=1 -- {r} {t}; fi",
            t = shell_quote(target),
            r = shell_quote(&repo),
        );
        Ok(vec!["/bin/sh".into(), "-c".into(), script])
    }

    /// Safe install argv executing the validated `installCommand` or standard VS Code
    /// auto-discovered dotfiles scripts (`install.sh`, `bootstrap.sh`, `setup.sh`, ...).
    pub fn install_argv(&self) -> Result<Vec<String>, DevContainerError> {
        self.validate()?;
        let target = self.target_path.trim();
        if let Some(cmd) = &self.install_command {
            let trimmed = cmd.trim();
            let parts: Vec<String> = trimmed.split_whitespace().map(shell_quote).collect();
            let script = format!("cd {} && {}", shell_quote(target), parts.join(" "));
            Ok(vec!["/bin/sh".into(), "-c".into(), script])
        } else {
            let script = format!(
                "cd {t} && for f in install.sh install bootstrap.sh bootstrap script/bootstrap setup.sh setup script/setup; do \
                 if [ -x \"./$f\" ]; then \"./$f\"; exit $?; \
                 elif [ -f \"./$f\" ]; then /bin/sh \"./$f\"; exit $?; fi; done",
                t = shell_quote(target),
            );
            Ok(vec!["/bin/sh".into(), "-c".into(), script])
        }
    }
}

/// Parsed Dev Container Feature reference & options from `devcontainer.json`'s `features` map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureSpec {
    /// Canonical feature id without tag/digest (e.g. `ghcr.io/devcontainers/features/node`).
    pub id: String,
    /// Full OCI ref, relative path, or HTTPS tarball URL as written.
    pub oci_ref: String,
    /// Parsed OCI version tag or `@sha256:...` digest, if present.
    pub version: Option<String>,
    /// Option map (boolean shorthand `"latest"` / `true` mapped appropriately).
    pub options: BTreeMap<String, Value>,
}

/// Subset of a feature's `devcontainer-feature.json` metadata used for install ordering
/// and runtime privilege merging.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureMetadata {
    pub id: String,
    pub version: Option<String>,
    pub name: Option<String>,
    #[serde(default)]
    pub installs_after: Vec<String>,
    #[serde(default)]
    pub depends_on: BTreeMap<String, Value>,
    #[serde(default)]
    pub container_env: BTreeMap<String, String>,
    pub privileged: Option<bool>,
    pub init: Option<bool>,
    #[serde(default)]
    pub cap_add: Vec<String>,
    #[serde(default)]
    pub security_opt: Vec<String>,
    #[serde(default)]
    pub mounts: Vec<MountSpec>,
    pub customizations: Option<Value>,
    pub entrypoint: Option<String>,
}

/// Strip `:tag` or `@digest` from an OCI feature reference to get its canonical feature id.
pub fn canonical_feature_id(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.starts_with("./") || trimmed.starts_with("../") {
        return (trimmed.to_string(), None);
    }
    if let Some((base, digest)) = trimmed.split_once('@') {
        let base_no_tag = match base.rsplit_once(':') {
            Some((left, right)) if !right.contains('/') => left,
            _ => base,
        };
        return (base_no_tag.to_string(), Some(format!("@{digest}")));
    }
    if let Some((left, right)) = trimmed.rsplit_once(':') {
        if !right.contains('/') && !left.ends_with("http") && !left.ends_with("https") {
            return (left.to_string(), Some(right.to_string()));
        }
    }
    (trimmed.to_string(), None)
}

/// Parse one entry of `devcontainer.json`'s `features` object.
pub fn parse_feature_spec(raw_ref: &str, raw_value: &Value) -> Result<FeatureSpec, DevContainerError> {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(char::is_whitespace)
        || contains_shell_metachar(trimmed)
    {
        return Err(DevContainerError::Invalid {
            path: "features".into(),
            message: format!("invalid Dev Container Feature reference '{raw_ref}'"),
        });
    }
    let (id, version) = canonical_feature_id(trimmed);
    let mut options = BTreeMap::new();
    match raw_value {
        Value::Object(map) => {
            for (k, v) in map {
                options.insert(k.clone(), v.clone());
            }
        }
        Value::String(s) => {
            options.insert("version".to_string(), Value::String(s.clone()));
        }
        Value::Bool(b) => {
            options.insert("enabled".to_string(), Value::Bool(*b));
        }
        Value::Null => {}
        other => {
            return Err(DevContainerError::Invalid {
                path: format!("features.{raw_ref}"),
                message: format!("expected object, string, or bool option value, got {other}"),
            });
        }
    }
    Ok(FeatureSpec {
        id,
        oci_ref: trimmed.to_string(),
        version,
        options,
    })
}

/// Order Dev Container Features per spec:
/// 1. Explicit `overrideFeatureInstallOrder` IDs first (preserving their declared order).
/// 2. Topological sort respecting `dependsOn` (hard edges with cycle detection) and
///    `installsAfter` (soft edges for features present in `specs`).
/// 3. Deterministic tie-breaking by original input order.
pub fn order_features(
    specs: &[FeatureSpec],
    metadata: &BTreeMap<String, FeatureMetadata>,
    override_order: &[String],
) -> Result<Vec<FeatureSpec>, DevContainerError> {
    if specs.len() <= 1 {
        return Ok(specs.to_vec());
    }
    let n = specs.len();
    let id_to_idx: BTreeMap<String, usize> = specs
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.clone(), i))
        .collect();
    let find_idx = |dep_raw: &str| -> Option<usize> {
        let (canon, _) = canonical_feature_id(dep_raw);
        id_to_idx.get(&canon).copied().or_else(|| {
            specs.iter().position(|s| {
                s.oci_ref == dep_raw
                    || s.id.rsplit('/').next().is_some_and(|short| short == canon)
            })
        })
    };

    // Priority rank: items in `overrideFeatureInstallOrder` come first in that exact order.
    let mut priority: Vec<(usize, usize)> = (0..n).map(|i| (usize::MAX, i)).collect();
    for (rank, raw) in override_order.iter().enumerate() {
        if let Some(idx) = find_idx(raw) {
            priority[idx].0 = priority[idx].0.min(rank);
        }
    }

    // Build dependency edges (dep -> feature).
    let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut indegree = vec![0usize; n];
    let mut hard_adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut hard_indegree = vec![0usize; n];

    for (i, spec) in specs.iter().enumerate() {
        let meta = metadata
            .get(&spec.id)
            .or_else(|| metadata.get(&spec.oci_ref));
        let Some(meta) = meta else {
            continue;
        };
        for dep in meta.depends_on.keys() {
            if let Some(dep_idx) = find_idx(dep) {
                if dep_idx == i {
                    return Err(DevContainerError::Invalid {
                        path: "features".into(),
                        message: format!("feature '{}' depends on itself", spec.id),
                    });
                }
                if hard_adj[dep_idx].insert(i) {
                    hard_indegree[i] += 1;
                }
                if adj[dep_idx].insert(i) {
                    indegree[i] += 1;
                }
            }
        }
        for after in &meta.installs_after {
            if let Some(after_idx) = find_idx(after) {
                if after_idx != i && adj[after_idx].insert(i) {
                    indegree[i] += 1;
                }
            }
        }
    }

    // Check hard `dependsOn` cycles explicitly.
    {
        let mut q: VecDeque<usize> = (0..n).filter(|&i| hard_indegree[i] == 0).collect();
        let mut visited = 0usize;
        let mut deg = hard_indegree;
        while let Some(u) = q.pop_front() {
            visited += 1;
            for &v in &hard_adj[u] {
                deg[v] -= 1;
                if deg[v] == 0 {
                    q.push_back(v);
                }
            }
        }
        if visited < n {
            return Err(DevContainerError::Invalid {
                path: "features".into(),
                message: "cyclic dependsOn detected among Dev Container Features".into(),
            });
        }
    }

    // Enforce strict override ordering among explicitly listed features when no hard cycle exists.
    let override_indices: Vec<usize> = override_order
        .iter()
        .filter_map(|raw| find_idx(raw))
        .collect();
    for pair in override_indices.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a != b && !hard_adj[b].contains(&a) {
            if adj[b].remove(&a) {
                indegree[a] -= 1;
            }
            if adj[a].insert(b) {
                indegree[b] += 1;
            }
        }
    }

    // Priority-driven Kahn's sort; if soft `installsAfter` cycles exist, break ties by priority.
    let mut ready: Vec<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
    let mut placed = vec![false; n];
    let mut ordered = Vec::with_capacity(n);

    while ordered.len() < n {
        if ready.is_empty() {
            // Soft `installsAfter` cycle: pick highest-priority unplaced node.
            if let Some(next) = (0..n).filter(|&i| !placed[i]).min_by_key(|&i| priority[i]) {
                ready.push(next);
            } else {
                break;
            }
        }
        ready.sort_by_key(|&i| priority[i]);
        let u = ready.remove(0);
        if placed[u] {
            continue;
        }
        placed[u] = true;
        ordered.push(specs[u].clone());
        for &v in &adj[u] {
            if !placed[v] {
                indegree[v] = indegree[v].saturating_sub(1);
                if indegree[v] == 0 {
                    ready.push(v);
                }
            }
        }
    }
    Ok(ordered)
}

/// Convert a Dev Container Feature's options map to spec-compliant uppercase environment
/// variables (`[^\w]` -> `_`, strip leading digits/underscores).
pub fn feature_option_env(options: &BTreeMap<String, Value>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for (key, value) in options {
        let normalized: String = key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = normalized.trim_start_matches(|c: char| c.is_ascii_digit() || c == '_');
        if trimmed.is_empty() {
            continue;
        }
        let val_str = match value {
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            Value::Null => continue,
            other => other.to_string(),
        };
        env.insert(trimmed.to_string(), val_str);
    }
    env
}

/// `build` section.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DevContainerBuild {
    pub dockerfile: Option<String>,
    pub context: Option<String>,
    #[serde(default)]
    pub args: BTreeMap<String, String>,
    pub target: Option<String>,
}

/// Lifecycle command: string (shell), array (exec), or object (parallel named commands).
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum LifecycleCommand {
    Shell(String),
    Exec(Vec<String>),
    Parallel(BTreeMap<String, LifecycleCommand>),
}

impl LifecycleCommand {
    /// Flatten into argv lists (shell strings run via `/bin/sh -c`).
    pub fn to_argvs(&self) -> Vec<Vec<String>> {
        match self {
            Self::Shell(s) if s.trim().is_empty() => Vec::new(),
            Self::Shell(s) => vec![vec!["/bin/sh".into(), "-c".into(), s.clone()]],
            Self::Exec(v) if v.is_empty() => Vec::new(),
            Self::Exec(v) => vec![v.clone()],
            Self::Parallel(map) => map.values().flat_map(LifecycleCommand::to_argvs).collect(),
        }
    }
}

/// Entry of `mounts`: Docker `--mount` string or object.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum MountSpec {
    Raw(String),
    Object {
        source: Option<String>,
        target: String,
        #[serde(rename = "type", default)]
        kind: Option<String>,
    },
}

impl MountSpec {
    pub fn to_mount_arg(&self) -> String {
        match self {
            Self::Raw(s) => s.clone(),
            Self::Object {
                source,
                target,
                kind,
            } => {
                let mut parts = vec![format!("type={}", kind.as_deref().unwrap_or("bind"))];
                if let Some(src) = source {
                    parts.push(format!("source={src}"));
                }
                parts.push(format!("target={target}"));
                parts.join(",")
            }
        }
    }
}

/// Parsed `devcontainer.json`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DevContainerConfig {
    pub name: Option<String>,
    pub image: Option<String>,
    pub build: Option<DevContainerBuild>,
    /// Legacy top-level `dockerFile`.
    #[serde(rename = "dockerFile")]
    pub docker_file: Option<String>,
    /// Legacy top-level `context`.
    pub context: Option<String>,
    /// Single string or array of Compose YAML files.
    pub docker_compose_file: Option<Value>,
    /// Target Compose service containing the development workspace.
    pub service: Option<String>,
    /// Optional subset of Compose services to start on `up`.
    #[serde(default)]
    pub run_services: Vec<String>,
    /// Lifecycle action executed when closing the remote window.
    pub shutdown_action: Option<ShutdownAction>,
    pub workspace_folder: Option<String>,
    pub workspace_mount: Option<String>,
    #[serde(default)]
    pub mounts: Vec<MountSpec>,
    #[serde(default)]
    pub container_env: BTreeMap<String, String>,
    #[serde(default)]
    pub remote_env: BTreeMap<String, Option<String>>,
    pub remote_user: Option<String>,
    pub container_user: Option<String>,
    #[serde(default)]
    pub forward_ports: Vec<Value>,
    #[serde(default)]
    pub ports_attributes: BTreeMap<String, PortAttributes>,
    pub other_ports_attributes: Option<PortAttributes>,
    #[serde(default)]
    pub run_args: Vec<String>,
    pub override_command: Option<bool>,
    pub init: Option<bool>,
    pub privileged: Option<bool>,
    #[serde(default)]
    pub cap_add: Vec<String>,
    #[serde(default)]
    pub security_opt: Vec<String>,
    pub host_requirements: Option<HostRequirements>,
    pub initialize_command: Option<LifecycleCommand>,
    pub on_create_command: Option<LifecycleCommand>,
    pub update_content_command: Option<LifecycleCommand>,
    pub post_create_command: Option<LifecycleCommand>,
    pub post_start_command: Option<LifecycleCommand>,
    pub post_attach_command: Option<LifecycleCommand>,
    #[serde(default)]
    pub features: BTreeMap<String, Value>,
    #[serde(default)]
    pub override_feature_install_order: Vec<String>,
    pub customizations: Option<Value>,
    /// Legacy top-level `extensions` (merged with `customizations.vscode.extensions`).
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Legacy top-level `settings` (merged underneath `customizations.vscode.settings`).
    #[serde(default)]
    pub settings: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DevContainerError {
    #[error("no devcontainer.json found under {0}")]
    NotFound(String),
    #[error("cannot read {path}: {message}")]
    Io { path: String, message: String },
    #[error("invalid devcontainer.json {path}: {message}")]
    Invalid { path: String, message: String },
    #[error("unsupported devcontainer configuration: {0}")]
    Unsupported(String),
}

impl From<DevContainerError> for RemoteError {
    fn from(err: DevContainerError) -> Self {
        RemoteError::new(RemoteError::UNAVAILABLE, err.to_string())
    }
}

/// Find `devcontainer.json` candidates in VS Code's search order.
pub fn discover_configs(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let primary = folder.join(".devcontainer").join("devcontainer.json");
    if primary.is_file() {
        found.push(primary);
    }
    let root_level = folder.join(".devcontainer.json");
    if root_level.is_file() {
        found.push(root_level);
    }
    if let Ok(entries) = std::fs::read_dir(folder.join(".devcontainer")) {
        let mut nested: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path().join("devcontainer.json"))
            .filter(|p| p.is_file())
            .collect();
        nested.sort();
        found.extend(nested);
    }
    found
}

impl DevContainerConfig {
    pub fn parse(text: &str, path_for_errors: &str) -> Result<Self, DevContainerError> {
        let clean = rustcode_protocols::dap::launch::strip_jsonc(text).map_err(|e| {
            DevContainerError::Invalid {
                path: path_for_errors.to_string(),
                message: e.to_string(),
            }
        })?;
        serde_json::from_str(&clean).map_err(|e| DevContainerError::Invalid {
            path: path_for_errors.to_string(),
            message: e.to_string(),
        })
    }

    pub fn load(path: &Path) -> Result<Self, DevContainerError> {
        let text = std::fs::read_to_string(path).map_err(|e| DevContainerError::Io {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        Self::parse(&text, &path.display().to_string())
    }

    /// Extension ids merged from `customizations.vscode.extensions` and legacy top-level
    /// `extensions` (deduplicated case-insensitively, preserving order).
    pub fn recommended_extensions(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        let mut push = |id: &str| {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                return;
            }
            if seen.insert(trimmed.to_ascii_lowercase()) {
                out.push(trimmed.to_string());
            }
        };
        if let Some(arr) = self
            .customizations
            .as_ref()
            .and_then(|c| c.pointer("/vscode/extensions"))
            .and_then(Value::as_array)
        {
            for v in arr {
                if let Some(s) = v.as_str() {
                    push(s);
                }
            }
        }
        for legacy in &self.extensions {
            push(legacy);
        }
        out
    }

    /// Settings merged from legacy top-level `settings` overlaid with
    /// `customizations.vscode.settings` (so `customizations.vscode.settings` takes precedence).
    pub fn settings(&self) -> serde_json::Map<String, Value> {
        let mut merged = self.settings.clone();
        if let Some(modern) = self
            .customizations
            .as_ref()
            .and_then(|c| c.pointer("/vscode/settings"))
            .and_then(Value::as_object)
        {
            for (k, v) in modern {
                merged.insert(k.clone(), v.clone());
            }
        }
        merged
    }

    /// Parse `dockerComposeFile` (single string or non-empty array of strings).
    pub fn compose_files(&self) -> Result<Vec<String>, DevContainerError> {
        match &self.docker_compose_file {
            None => Ok(Vec::new()),
            Some(Value::String(s)) if !s.trim().is_empty() => Ok(vec![s.trim().to_string()]),
            Some(Value::Array(arr)) => {
                let mut files = Vec::with_capacity(arr.len());
                for item in arr {
                    let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        return Err(DevContainerError::Invalid {
                            path: "dockerComposeFile".into(),
                            message: "all dockerComposeFile array entries must be non-empty strings"
                                .into(),
                        });
                    };
                    files.push(s.to_string());
                }
                if files.is_empty() {
                    return Err(DevContainerError::Invalid {
                        path: "dockerComposeFile".into(),
                        message: "dockerComposeFile array must not be empty".into(),
                    });
                }
                Ok(files)
            }
            Some(_) => Err(DevContainerError::Invalid {
                path: "dockerComposeFile".into(),
                message: "dockerComposeFile must be a string or array of strings".into(),
            }),
        }
    }

    /// Parse and validate all entries in `features`.
    pub fn parsed_features(&self) -> Result<Vec<FeatureSpec>, DevContainerError> {
        self.features
            .iter()
            .map(|(k, v)| parse_feature_spec(k, v))
            .collect()
    }

    /// Whether `hostRequirements.gpu` requests GPU passthrough (`true`, `"optional"`, or object).
    pub fn requires_gpu(&self) -> bool {
        self.host_requirements
            .as_ref()
            .and_then(|hr| hr.gpu.as_ref())
            .is_some_and(GpuRequirement::wants_gpu)
    }

    /// Ports from `forwardPorts` (numbers or `"host:port"` strings -> port part).
    pub fn forward_ports(&self) -> Vec<u16> {
        self.forward_ports
            .iter()
            .filter_map(|v| match v {
                Value::Number(n) => n.as_u64().and_then(|p| u16::try_from(p).ok()),
                Value::String(s) => s.rsplit(':').next().and_then(|p| p.parse().ok()),
                _ => None,
            })
            .collect()
    }

    /// Effective `portsAttributes` for `port` (with optional listening process name for regex keys).
    pub fn resolve_port_attributes(
        &self,
        port: u16,
        process_name: Option<&str>,
    ) -> ResolvedPortAttributes {
        resolve_port_attributes(
            &self.ports_attributes,
            self.other_ports_attributes.as_ref(),
            port,
            process_name,
        )
    }
}

/// Values for `${...}` substitution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubstitutionContext {
    pub local_workspace_folder: String,
    pub container_workspace_folder: String,
    pub devcontainer_id: String,
}

fn basename(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_string()
}

fn sanitize_compose_project(name: &str, id_prefix: &str) -> String {
    let mut slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while slug.contains("__") {
        slug = slug.replace("__", "_");
    }
    let slug = slug.trim_matches('_');
    let base = if slug.is_empty() { "devcontainer" } else { slug };
    format!("{base}_{id_prefix}")
}

/// Substitute devcontainer variables. `${containerEnv:...}` is left intact (resolved in-container).
pub fn substitute(input: &str, ctx: &SubstitutionContext) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let var = &after[..end];
        let replacement = match var {
            "localWorkspaceFolder" => Some(ctx.local_workspace_folder.clone()),
            "localWorkspaceFolderBasename" => Some(basename(&ctx.local_workspace_folder)),
            "containerWorkspaceFolder" => Some(ctx.container_workspace_folder.clone()),
            "containerWorkspaceFolderBasename" => Some(basename(&ctx.container_workspace_folder)),
            "devcontainerId" => Some(ctx.devcontainer_id.clone()),
            v if v.starts_with("localEnv:") || v.starts_with("env:") => {
                let spec = v.split_once(':').map(|(_, s)| s).unwrap_or("");
                let (name, default) = match spec.split_once(':') {
                    Some((n, d)) => (n, Some(d)),
                    None => (spec, None),
                };
                Some(
                    std::env::var(name)
                        .ok()
                        .or_else(|| default.map(str::to_string))
                        .unwrap_or_default(),
                )
            }
            _ => None,
        };
        match replacement {
            Some(r) => out.push_str(&r),
            None => out.push_str(&rest[start..start + 2 + end + 1]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Stable id for a (folder, config) pair (FNV-1a, hex).
pub fn devcontainer_id(local_folder: &Path, config_file: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in local_folder
        .display()
        .to_string()
        .bytes()
        .chain([0u8])
        .chain(config_file.display().to_string().bytes())
    {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Resolved Compose orchestration plan when `dockerComposeFile` is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposePlan {
    pub project_name: String,
    pub files: Vec<PathBuf>,
    pub service: String,
    pub run_services: Vec<String>,
}

impl ComposePlan {
    fn base_args(&self) -> Vec<String> {
        let mut args = vec!["--project-name".to_string(), self.project_name.clone()];
        for file in &self.files {
            args.push("-f".to_string());
            args.push(file.display().to_string());
        }
        args
    }

    fn target_services(&self) -> Vec<String> {
        if self.run_services.is_empty() {
            Vec::new()
        } else {
            let mut list = self.run_services.clone();
            if !list.iter().any(|s| s == &self.service) {
                list.push(self.service.clone());
            }
            list
        }
    }

    pub fn ps_service_args(&self) -> Vec<String> {
        let mut args = self.base_args();
        args.extend(["ps".into(), "-a".into(), "-q".into(), self.service.clone()]);
        args
    }

    pub fn build_args(&self, no_cache: bool) -> Vec<String> {
        let mut args = self.base_args();
        args.push("build".into());
        if no_cache {
            args.push("--no-cache".into());
        }
        args.extend(self.target_services());
        args
    }

    pub fn up_args(&self, force_recreate: bool) -> Vec<String> {
        let mut args = self.base_args();
        args.extend(["up".into(), "-d".into()]);
        if force_recreate {
            args.push("--force-recreate".into());
        }
        args.extend(self.target_services());
        args
    }

    pub fn stop_args(&self) -> Vec<String> {
        let mut args = self.base_args();
        args.push("stop".into());
        args
    }

    pub fn down_args(&self, remove_volumes: bool) -> Vec<String> {
        let mut args = self.base_args();
        args.push("down".into());
        if remove_volumes {
            args.push("--volumes".into());
        }
        args
    }
}

/// Options controlling [`DevContainerManager::rebuild`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebuildOptions {
    /// Pass `--no-cache` when rebuilding the Dockerfile or Compose service images.
    pub no_cache: bool,
    /// When `false` (default), named volumes are preserved across rebuilds.
    pub remove_volumes: bool,
}

/// Fully-resolved plan for creating/attaching a dev container.
#[derive(Debug, Clone, PartialEq)]
pub struct DevContainerPlan {
    pub name: String,
    pub local_folder: PathBuf,
    pub config_file: PathBuf,
    pub id: String,
    /// Image to run (pulled or built); empty for Compose configs.
    pub image: String,
    /// `docker build` argv (without the docker binary) when a Dockerfile is used.
    pub build_args: Option<Vec<String>>,
    /// Present when `dockerComposeFile` is used.
    pub compose: Option<ComposePlan>,
    pub shutdown_action: ShutdownAction,
    pub workspace_folder: String,
    pub workspace_mount: String,
    pub mounts: Vec<String>,
    pub container_env: BTreeMap<String, String>,
    pub remote_env: BTreeMap<String, String>,
    pub remote_user: Option<String>,
    pub container_user: Option<String>,
    pub run_args: Vec<String>,
    pub override_command: bool,
    pub init: bool,
    pub privileged: bool,
    pub gpu: bool,
    pub cap_add: Vec<String>,
    pub security_opt: Vec<String>,
    pub features: Vec<FeatureSpec>,
    pub override_feature_install_order: Vec<String>,
    pub initialize_command: Vec<Vec<String>>,
    pub on_create: Vec<Vec<String>>,
    pub post_create: Vec<Vec<String>>,
    pub post_start: Vec<Vec<String>>,
    pub post_attach: Vec<Vec<String>>,
    pub forward_ports: Vec<u16>,
    pub ports_attributes: BTreeMap<String, PortAttributes>,
    pub other_ports_attributes: Option<PortAttributes>,
    pub recommended_extensions: Vec<String>,
    pub settings: serde_json::Map<String, Value>,
}

fn append_relabel(mount: &str, relabel: &str) -> String {
    if mount.contains("type=bind") && !mount.contains("relabel=") {
        format!("{mount},relabel={relabel}")
    } else {
        mount.to_string()
    }
}

impl DevContainerPlan {
    pub fn new(
        config: &DevContainerConfig,
        local_folder: &Path,
        config_file: &Path,
    ) -> Result<Self, DevContainerError> {
        let local = local_folder.display().to_string();
        let id = devcontainer_id(local_folder, config_file);
        let default_ws = format!("/workspaces/{}", basename(&local));
        let pre_ctx = SubstitutionContext {
            local_workspace_folder: local.clone(),
            container_workspace_folder: default_ws.clone(),
            devcontainer_id: id.clone(),
        };
        let workspace_folder = config
            .workspace_folder
            .as_deref()
            .map(|w| substitute(w, &pre_ctx))
            .unwrap_or(default_ws);
        let ctx = SubstitutionContext {
            container_workspace_folder: workspace_folder.clone(),
            ..pre_ctx
        };
        let sub = |s: &str| substitute(s, &ctx);
        let workspace_mount = config
            .workspace_mount
            .as_deref()
            .map(sub)
            .unwrap_or_else(|| format!("type=bind,source={local},target={workspace_folder}"));

        let name = config.name.clone().unwrap_or_else(|| basename(&local));
        let config_dir = config_file.parent().unwrap_or(local_folder);
        let compose_files = config.compose_files()?;
        let (image, build_args, compose, default_shutdown) = if !compose_files.is_empty() {
            let service = config
                .service
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| DevContainerError::Invalid {
                    path: config_file.display().to_string(),
                    message: "dockerComposeFile requires a non-empty `service` field".into(),
                })?
                .to_string();
            let resolved_files = compose_files
                .iter()
                .map(|f| config_dir.join(sub(f)))
                .collect();
            let plan = ComposePlan {
                project_name: sanitize_compose_project(&name, &id[..8]),
                files: resolved_files,
                service,
                run_services: config.run_services.clone(),
            };
            (String::new(), None, Some(plan), ShutdownAction::StopCompose)
        } else {
            let dockerfile = config
                .build
                .as_ref()
                .and_then(|b| b.dockerfile.clone())
                .or_else(|| config.docker_file.clone());
            match (&config.image, dockerfile) {
                (_, Some(dockerfile)) => {
                    let build = config.build.clone().unwrap_or_default();
                    let context = build
                        .context
                        .clone()
                        .or_else(|| config.context.clone())
                        .unwrap_or_else(|| ".".to_string());
                    let tag = format!("rustcode-dev-{}", &id[..12]);
                    let mut args = vec![
                        "build".to_string(),
                        "-f".to_string(),
                        config_dir.join(sub(&dockerfile)).display().to_string(),
                        "-t".to_string(),
                        tag.clone(),
                    ];
                    for (k, v) in &build.args {
                        args.push("--build-arg".into());
                        args.push(format!("{k}={}", sub(v)));
                    }
                    if let Some(target) = &build.target {
                        args.push("--target".into());
                        args.push(target.clone());
                    }
                    args.push(config_dir.join(sub(&context)).display().to_string());
                    (tag, Some(args), None, ShutdownAction::StopContainer)
                }
                (Some(image), None) => (sub(image), None, None, ShutdownAction::StopContainer),
                (None, None) => {
                    return Err(DevContainerError::Unsupported(
                        "devcontainer.json must specify `image`, `build.dockerfile`, or `dockerComposeFile`"
                            .into(),
                    ))
                }
            }
        };

        let features = config.parsed_features()?;
        let ordered_features = order_features(
            &features,
            &BTreeMap::new(),
            &config.override_feature_install_order,
        )?;

        let argvs = |c: &Option<LifecycleCommand>| {
            c.as_ref()
                .map(|c| {
                    c.to_argvs()
                        .into_iter()
                        .map(|argv| argv.iter().map(|a| sub(a)).collect())
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut on_create: Vec<Vec<String>> = argvs(&config.on_create_command);
        on_create.extend(argvs(&config.update_content_command));

        Ok(Self {
            name,
            local_folder: local_folder.to_path_buf(),
            config_file: config_file.to_path_buf(),
            id,
            image,
            build_args,
            compose,
            shutdown_action: config.shutdown_action.unwrap_or(default_shutdown),
            workspace_folder,
            workspace_mount,
            mounts: config
                .mounts
                .iter()
                .map(|m| sub(&m.to_mount_arg()))
                .collect(),
            container_env: config
                .container_env
                .iter()
                .map(|(k, v)| (k.clone(), sub(v)))
                .collect(),
            remote_env: config
                .remote_env
                .iter()
                .filter_map(|(k, v)| v.as_ref().map(|v| (k.clone(), sub(v))))
                .collect(),
            remote_user: config
                .remote_user
                .clone()
                .or_else(|| config.container_user.clone()),
            container_user: config.container_user.clone(),
            run_args: config.run_args.iter().map(|a| sub(a)).collect(),
            override_command: config.override_command.unwrap_or(true),
            init: config.init.unwrap_or(false),
            privileged: config.privileged.unwrap_or(false),
            gpu: config.requires_gpu(),
            cap_add: config.cap_add.clone(),
            security_opt: config.security_opt.clone(),
            features: ordered_features,
            override_feature_install_order: config.override_feature_install_order.clone(),
            initialize_command: argvs(&config.initialize_command),
            on_create,
            post_create: argvs(&config.post_create_command),
            post_start: argvs(&config.post_start_command),
            post_attach: argvs(&config.post_attach_command),
            forward_ports: config.forward_ports(),
            ports_attributes: config.ports_attributes.clone(),
            other_ports_attributes: config.other_ports_attributes.clone(),
            recommended_extensions: config.recommended_extensions(),
            settings: config.settings(),
        })
    }

    /// Resolve `portsAttributes` / `otherPortsAttributes` for `port`.
    pub fn resolve_port_attributes(
        &self,
        port: u16,
        process_name: Option<&str>,
    ) -> ResolvedPortAttributes {
        resolve_port_attributes(
            &self.ports_attributes,
            self.other_ports_attributes.as_ref(),
            port,
            process_name,
        )
    }

    /// `docker build` argv with optional `--no-cache`.
    pub fn build_args_with_options(&self, no_cache: bool) -> Option<Vec<String>> {
        let mut args = self.build_args.clone()?;
        if no_cache && !args.iter().any(|a| a == "--no-cache") && !args.is_empty() {
            args.insert(1, "--no-cache".to_string());
        }
        Some(args)
    }

    fn label_filters(&self) -> Vec<String> {
        vec![
            "--filter".into(),
            format!("label={LABEL_LOCAL_FOLDER}={}", self.local_folder.display()),
            "--filter".into(),
            format!("label={LABEL_CONFIG_FILE}={}", self.config_file.display()),
        ]
    }

    /// `docker ps -a -q --filter label=...` argv.
    pub fn find_container_args(&self) -> Vec<String> {
        let mut args = vec!["ps".to_string(), "-a".into(), "-q".into()];
        args.extend(self.label_filters());
        args
    }

    /// `docker run` argv for a new container (default Docker runtime).
    pub fn run_args(&self) -> Vec<String> {
        self.run_args_for_runtime(ContainerRuntimeKind::Docker, &PodmanOptions::default())
    }

    /// `docker run` / `podman run` argv incorporating GPU passthrough (`--gpus all`) and
    /// Podman rootless options (`--userns=keep-id`, optional bind-mount SELinux relabeling).
    pub fn run_args_for_runtime(
        &self,
        runtime: ContainerRuntimeKind,
        podman: &PodmanOptions,
    ) -> Vec<String> {
        let relabel = if runtime == ContainerRuntimeKind::Podman {
            podman.relabel_bind_mounts.as_deref()
        } else {
            None
        };
        let ws_mount = match relabel {
            Some(r) => append_relabel(&self.workspace_mount, r),
            None => self.workspace_mount.clone(),
        };
        let mut args = vec![
            "run".to_string(),
            "-d".into(),
            "--label".into(),
            format!("{LABEL_LOCAL_FOLDER}={}", self.local_folder.display()),
            "--label".into(),
            format!("{LABEL_CONFIG_FILE}={}", self.config_file.display()),
            "--mount".into(),
            ws_mount,
        ];
        for mount in &self.mounts {
            args.push("--mount".into());
            args.push(match relabel {
                Some(r) => append_relabel(mount, r),
                None => mount.clone(),
            });
        }
        for (k, v) in &self.container_env {
            args.push("-e".into());
            args.push(format!("{k}={v}"));
        }
        if let Some(user) = &self.container_user {
            args.push("-u".into());
            args.push(user.clone());
        }
        if self.init {
            args.push("--init".into());
        }
        if self.privileged {
            args.push("--privileged".into());
        }
        if self.gpu
            && !self
                .run_args
                .iter()
                .any(|a| a == "--gpus" || a.starts_with("--gpus="))
        {
            args.push("--gpus".into());
            args.push("all".into());
        }
        if runtime == ContainerRuntimeKind::Podman
            && podman.userns_keep_id
            && !self
                .run_args
                .iter()
                .any(|a| a == "--userns" || a.starts_with("--userns="))
        {
            args.push("--userns=keep-id".into());
        }
        for cap in &self.cap_add {
            args.push("--cap-add".into());
            args.push(cap.clone());
        }
        for opt in &self.security_opt {
            args.push("--security-opt".into());
            args.push(opt.clone());
        }
        args.extend(self.run_args.iter().cloned());
        if self.override_command {
            args.push("--entrypoint".into());
            args.push("/bin/sh".into());
            args.push(self.image.clone());
            args.push("-c".into());
            args.push(
                "echo Container started; trap 'exit 0' 15; while sleep 1 & wait $!; do :; done"
                    .into(),
            );
        } else {
            args.push(self.image.clone());
        }
        args
    }

    /// `docker exec` argv running `argv` in the container as the remote user.
    pub fn exec_args(&self, container: &str, interactive: bool, argv: &[String]) -> Vec<String> {
        exec_args(
            container,
            self.remote_user.as_deref(),
            Some(&self.workspace_folder),
            &self.remote_env,
            interactive,
            argv,
        )
    }
}

/// Generic `docker exec` argv builder.
pub fn exec_args(
    container: &str,
    user: Option<&str>,
    workdir: Option<&str>,
    env: &BTreeMap<String, String>,
    interactive: bool,
    argv: &[String],
) -> Vec<String> {
    let mut args = vec!["exec".to_string()];
    if interactive {
        args.push("-i".into());
    }
    if let Some(user) = user {
        args.push("-u".into());
        args.push(user.to_string());
    }
    if let Some(dir) = workdir {
        args.push("-w".into());
        args.push(dir.to_string());
    }
    for (k, v) in env {
        args.push("-e".into());
        args.push(format!("{k}={v}"));
    }
    args.push(container.to_string());
    args.extend(argv.iter().cloned());
    args
}

/// Output of a host command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.status == Some(0)
    }
}

/// Runs host commands (the Docker/Podman CLI). Real implementation: [`SystemCommandRunner`].
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[String]) -> BoxFuture<Result<CommandOutput, RemoteError>>;
}

/// Runs commands with `tokio::process`.
#[derive(Debug, Clone, Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[String]) -> BoxFuture<Result<CommandOutput, RemoteError>> {
        let program = program.to_string();
        let args = args.to_vec();
        Box::pin(async move {
            let mut cmd = tokio::process::Command::new(&program);
            cmd.args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let out = cmd.output().await.map_err(|e| {
                RemoteError::new(
                    RemoteError::UNAVAILABLE,
                    format!("failed to run {program}: {e}"),
                )
            })?;
            Ok(CommandOutput {
                status: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).to_string(),
            })
        })
    }
}

/// A running (created or reused) dev container.
#[derive(Debug, Clone, PartialEq)]
pub struct RunningDevContainer {
    pub container_id: String,
    pub created: bool,
    pub started: bool,
    pub plan: DevContainerPlan,
}

/// Orchestrates dev containers through Docker or Podman CLI (including Compose).
#[derive(Clone)]
pub struct DevContainerManager {
    pub docker: String,
    pub compose_runtime: ComposeRuntime,
    pub podman_options: PodmanOptions,
    pub dotfiles: Option<DotfilesConfig>,
    runner: Arc<dyn CommandRunner>,
}

impl std::fmt::Debug for DevContainerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevContainerManager")
            .field("docker", &self.docker)
            .field("runtime", &self.runtime_kind())
            .field("compose_runtime", &self.compose_runtime)
            .finish()
    }
}

impl Default for DevContainerManager {
    fn default() -> Self {
        Self::new(Arc::new(SystemCommandRunner))
    }
}

fn host_shell_argv(argv: &[String]) -> (String, Vec<String>) {
    // `initializeCommand` shell strings run on the host.
    if argv.len() == 3 && argv[0] == "/bin/sh" && argv[1] == "-c" && cfg!(windows) {
        return (
            "cmd".into(),
            vec!["/d".into(), "/s".into(), "/c".into(), argv[2].clone()],
        );
    }
    (argv[0].clone(), argv[1..].to_vec())
}

impl DevContainerManager {
    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        let docker = std::env::var("RUSTCODE_DOCKER_BIN")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "docker".to_string());
        let compose_runtime = match ContainerRuntimeKind::from_binary(&docker) {
            ContainerRuntimeKind::Podman => ComposeRuntime::PodmanCompose,
            ContainerRuntimeKind::Docker => ComposeRuntime::DockerComposePlugin,
        };
        Self {
            docker,
            compose_runtime,
            podman_options: PodmanOptions::default(),
            dotfiles: None,
            runner,
        }
    }

    /// Configure explicit `remote.containers.dockerPath` (e.g. `"podman"`), updating Compose
    /// dispatch automatically.
    pub fn with_docker_path(mut self, path: impl Into<String>) -> Self {
        self.docker = path.into();
        self.compose_runtime = match self.runtime_kind() {
            ContainerRuntimeKind::Podman => ComposeRuntime::PodmanCompose,
            ContainerRuntimeKind::Docker => ComposeRuntime::DockerComposePlugin,
        };
        self
    }

    pub fn with_compose_runtime(mut self, compose: ComposeRuntime) -> Self {
        self.compose_runtime = compose;
        self
    }

    pub fn with_podman_options(mut self, opts: PodmanOptions) -> Self {
        self.podman_options = opts;
        self
    }

    pub fn with_dotfiles(mut self, dotfiles: Option<DotfilesConfig>) -> Self {
        self.dotfiles = dotfiles;
        self
    }

    pub fn runtime_kind(&self) -> ContainerRuntimeKind {
        ContainerRuntimeKind::from_binary(&self.docker)
    }

    async fn docker(&self, args: Vec<String>, what: &str) -> Result<CommandOutput, RemoteError> {
        let out = self.runner.run(&self.docker, &args).await?;
        if !out.success() {
            return Err(RemoteError::new(
                RemoteError::UNAVAILABLE,
                format!("{} {what} failed: {}", self.docker, out.stderr.trim()),
            ));
        }
        Ok(out)
    }

    async fn compose(&self, args: Vec<String>, what: &str) -> Result<CommandOutput, RemoteError> {
        let (program, mut full_args) = self.compose_runtime.program_and_prefix(&self.docker);
        full_args.extend(args);
        let out = self.runner.run(&program, &full_args).await?;
        if !out.success() {
            return Err(RemoteError::new(
                RemoteError::UNAVAILABLE,
                format!("compose {what} failed: {}", out.stderr.trim()),
            ));
        }
        Ok(out)
    }

    /// Resolve the config to use for `local_folder`.
    pub fn resolve_config(
        local_folder: &Path,
        config_file: Option<&Path>,
    ) -> Result<(PathBuf, DevContainerConfig), DevContainerError> {
        let path = match config_file {
            Some(p) => p.to_path_buf(),
            None => discover_configs(local_folder)
                .into_iter()
                .next()
                .ok_or_else(|| DevContainerError::NotFound(local_folder.display().to_string()))?,
        };
        let config = DevContainerConfig::load(&path)?;
        Ok((path, config))
    }

    async fn run_initialize(&self, plan: &DevContainerPlan) -> Result<(), RemoteError> {
        for argv in &plan.initialize_command {
            let (program, args) = host_shell_argv(argv);
            let out = self.runner.run(&program, &args).await?;
            if !out.success() {
                return Err(RemoteError::new(
                    RemoteError::UNAVAILABLE,
                    format!("initializeCommand failed: {}", out.stderr.trim()),
                ));
            }
        }
        Ok(())
    }

    async fn run_lifecycle(
        &self,
        plan: &DevContainerPlan,
        container: &str,
        commands: &[Vec<String>],
        hook: &str,
    ) -> Result<(), RemoteError> {
        for argv in commands {
            let args = plan.exec_args(container, false, argv);
            self.docker(args, hook).await?;
        }
        Ok(())
    }

    /// Install ordered Dev Container Features whose staged directories (containing `install.sh`
    /// and optional `devcontainer-feature.json`) live in `feature_dirs` (keyed by feature `id`
    /// or `oci_ref`).
    pub async fn install_staged_features(
        &self,
        container: &str,
        plan: &DevContainerPlan,
        feature_dirs: &BTreeMap<String, PathBuf>,
    ) -> Result<Vec<String>, RemoteError> {
        if plan.features.is_empty() {
            return Ok(Vec::new());
        }
        let mut metadata = BTreeMap::new();
        for spec in &plan.features {
            if let Some(dir) = feature_dirs
                .get(&spec.id)
                .or_else(|| feature_dirs.get(&spec.oci_ref))
            {
                let meta_path = dir.join("devcontainer-feature.json");
                if let Ok(text) = std::fs::read_to_string(&meta_path) {
                    if let Ok(clean) = rustcode_protocols::dap::launch::strip_jsonc(&text) {
                        if let Ok(m) = serde_json::from_str::<FeatureMetadata>(&clean) {
                            metadata.insert(spec.id.clone(), m);
                        }
                    }
                }
            }
        }
        let ordered = order_features(&plan.features, &metadata, &plan.override_feature_install_order)?;
        let remote_user = plan.remote_user.as_deref().unwrap_or("root");
        let container_user = plan.container_user.as_deref().unwrap_or("root");
        let mut installed = Vec::new();
        for (idx, spec) in ordered.iter().enumerate() {
            let Some(host_dir) = feature_dirs
                .get(&spec.id)
                .or_else(|| feature_dirs.get(&spec.oci_ref))
            else {
                continue;
            };
            let target_dir = format!("/tmp/devcontainer-features/{idx}");
            self.docker(
                exec_args(
                    container,
                    Some("root"),
                    None,
                    &BTreeMap::new(),
                    false,
                    &["mkdir".into(), "-p".into(), target_dir.clone()],
                ),
                "feature mkdir",
            )
            .await?;
            self.docker(
                vec![
                    "cp".into(),
                    format!("{}/.", host_dir.display()),
                    format!("{container}:{target_dir}"),
                ],
                "feature cp",
            )
            .await?;
            let mut env = feature_option_env(&spec.options);
            env.insert("_REMOTE_USER".into(), remote_user.to_string());
            env.insert("_CONTAINER_USER".into(), container_user.to_string());
            env.insert(
                "_REMOTE_USER_HOME".into(),
                if remote_user == "root" {
                    "/root".to_string()
                } else {
                    format!("/home/{remote_user}")
                },
            );
            self.docker(
                exec_args(
                    container,
                    Some("root"),
                    Some(&target_dir),
                    &env,
                    false,
                    &["/bin/sh".into(), "./install.sh".into()],
                ),
                &format!("feature install {}", spec.id),
            )
            .await?;
            installed.push(spec.id.clone());
        }
        Ok(installed)
    }

    /// Clone and run validated user dotfiles inside the container.
    pub async fn apply_dotfiles(
        &self,
        running: &RunningDevContainer,
        dotfiles: &DotfilesConfig,
    ) -> Result<(), RemoteError> {
        let clone_argv = dotfiles.clone_argv()?;
        let install_argv = dotfiles.install_argv()?;
        self.docker(
            running.plan.exec_args(&running.container_id, false, &clone_argv),
            "dotfiles clone",
        )
        .await?;
        self.docker(
            running.plan.exec_args(&running.container_id, false, &install_argv),
            "dotfiles install",
        )
        .await?;
        Ok(())
    }

    async fn up_compose(
        &self,
        plan: DevContainerPlan,
        compose: ComposePlan,
        force_recreate: bool,
        build_no_cache: bool,
    ) -> Result<RunningDevContainer, RemoteError> {
        let existing = if force_recreate {
            None
        } else {
            self.compose(compose.ps_service_args(), "ps")
                .await?
                .stdout
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_string)
        };

        if let Some(id) = existing {
            let running = self
                .docker(
                    vec![
                        "inspect".into(),
                        "-f".into(),
                        "{{.State.Running}}".into(),
                        id.clone(),
                    ],
                    "inspect",
                )
                .await?
                .stdout
                .trim()
                == "true";
            if !running {
                self.compose(compose.up_args(false), "up").await?;
                self.run_lifecycle(&plan, &id, &plan.post_start, "postStartCommand")
                    .await?;
            }
            return Ok(RunningDevContainer {
                container_id: id,
                created: false,
                started: !running,
                plan,
            });
        }

        if build_no_cache {
            self.compose(compose.build_args(true), "build").await?;
        }
        self.compose(compose.up_args(force_recreate), "up").await?;
        let id = self
            .compose(compose.ps_service_args(), "ps")
            .await?
            .stdout
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                RemoteError::new(
                    RemoteError::UNAVAILABLE,
                    format!(
                        "compose up did not produce a container for service '{}'",
                        compose.service
                    ),
                )
            })?;
        self.run_lifecycle(&plan, &id, &plan.on_create, "onCreateCommand")
            .await?;
        self.run_lifecycle(&plan, &id, &plan.post_create, "postCreateCommand")
            .await?;
        self.run_lifecycle(&plan, &id, &plan.post_start, "postStartCommand")
            .await?;
        let running = RunningDevContainer {
            container_id: id,
            created: true,
            started: true,
            plan,
        };
        if let Some(dotfiles) = &self.dotfiles {
            self.apply_dotfiles(&running, dotfiles).await?;
        }
        Ok(running)
    }

    /// Create (or reuse and start) the dev container (single container or Compose) for `local_folder`.
    pub async fn up(
        &self,
        local_folder: &Path,
        config_file: Option<&Path>,
    ) -> Result<RunningDevContainer, RemoteError> {
        let (config_path, config) = Self::resolve_config(local_folder, config_file)?;
        let plan = DevContainerPlan::new(&config, local_folder, &config_path)?;
        self.run_initialize(&plan).await?;

        if let Some(compose) = plan.compose.clone() {
            return self.up_compose(plan, compose, false, false).await;
        }

        let existing = self
            .docker(plan.find_container_args(), "ps")
            .await?
            .stdout
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string);

        if let Some(id) = existing {
            let running = self
                .docker(
                    vec![
                        "inspect".into(),
                        "-f".into(),
                        "{{.State.Running}}".into(),
                        id.clone(),
                    ],
                    "inspect",
                )
                .await?
                .stdout
                .trim()
                == "true";
            if !running {
                self.docker(vec!["start".into(), id.clone()], "start")
                    .await?;
                self.run_lifecycle(&plan, &id, &plan.post_start, "postStartCommand")
                    .await?;
            }
            return Ok(RunningDevContainer {
                container_id: id,
                created: false,
                started: !running,
                plan,
            });
        }

        self.create_single_container(plan, false).await
    }

    async fn create_single_container(
        &self,
        plan: DevContainerPlan,
        no_cache: bool,
    ) -> Result<RunningDevContainer, RemoteError> {
        if let Some(build) = plan.build_args_with_options(no_cache) {
            self.docker(build, "build").await?;
        }
        let run_argv = plan.run_args_for_runtime(self.runtime_kind(), &self.podman_options);
        let id = self
            .docker(run_argv, "run")
            .await?
            .stdout
            .trim()
            .to_string();
        if id.is_empty() {
            return Err(RemoteError::new(
                RemoteError::UNAVAILABLE,
                "docker run returned no container id",
            ));
        }
        self.run_lifecycle(&plan, &id, &plan.on_create, "onCreateCommand")
            .await?;
        self.run_lifecycle(&plan, &id, &plan.post_create, "postCreateCommand")
            .await?;
        self.run_lifecycle(&plan, &id, &plan.post_start, "postStartCommand")
            .await?;
        let running = RunningDevContainer {
            container_id: id,
            created: true,
            started: true,
            plan,
        };
        if let Some(dotfiles) = &self.dotfiles {
            self.apply_dotfiles(&running, dotfiles).await?;
        }
        Ok(running)
    }

    /// "Rebuild Container" / "Rebuild Without Cache": stops and removes existing container(s)
    /// while preserving named volumes unless `options.remove_volumes` is `true`, rebuilds the
    /// image (`--no-cache` when requested), starts a fresh container, and runs lifecycle hooks.
    pub async fn rebuild(
        &self,
        local_folder: &Path,
        config_file: Option<&Path>,
        options: RebuildOptions,
    ) -> Result<RunningDevContainer, RemoteError> {
        let (config_path, config) = Self::resolve_config(local_folder, config_file)?;
        let plan = DevContainerPlan::new(&config, local_folder, &config_path)?;
        self.run_initialize(&plan).await?;

        if let Some(compose) = plan.compose.clone() {
            self.compose(compose.down_args(options.remove_volumes), "down")
                .await?;
            return self
                .up_compose(plan, compose, true, options.no_cache)
                .await;
        }

        let existing_ids: Vec<String> = self
            .docker(plan.find_container_args(), "ps")
            .await?
            .stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        for id in existing_ids {
            let mut rm_args = vec!["rm".to_string(), "-f".to_string()];
            if options.remove_volumes {
                rm_args.push("-v".to_string());
            }
            rm_args.push(id);
            self.docker(rm_args, "rm").await?;
        }

        self.create_single_container(plan, options.no_cache).await
    }

    /// Execute the configured `shutdownAction` (`none`, `stopContainer`, `stopCompose`).
    pub async fn shutdown(&self, running: &RunningDevContainer) -> Result<(), RemoteError> {
        match running.plan.shutdown_action {
            ShutdownAction::None => Ok(()),
            ShutdownAction::StopContainer => self.stop(&running.container_id).await,
            ShutdownAction::StopCompose => {
                if let Some(compose) = &running.plan.compose {
                    self.compose(compose.stop_args(), "stop").await.map(|_| ())
                } else {
                    self.stop(&running.container_id).await
                }
            }
        }
    }

    /// Copy a `rustcode-server` binary into the container (it must match the container's OS/arch).
    pub async fn install_server(
        &self,
        container: &str,
        local_binary: &Path,
        container_path: &str,
    ) -> Result<(), RemoteError> {
        let uname = self
            .docker(
                exec_args(
                    container,
                    None,
                    None,
                    &BTreeMap::new(),
                    false,
                    &["uname".into(), "-s".into(), "-m".into()],
                ),
                "exec uname",
            )
            .await?;
        if let Some((os, arch)) = parse_uname(&uname.stdout) {
            if !crate::ssh::platform_matches_local(&os, &arch)
                && std::env::var_os("RUSTCODE_CONTAINER_SERVER_BIN").is_none()
            {
                return Err(RemoteError::new(
                    RemoteError::UNAVAILABLE,
                    format!(
                        "container is {os}/{arch} but this rustcode-server build is {}/{}; set \
                         RUSTCODE_CONTAINER_SERVER_BIN to a {os}/{arch} rustcode-server build",
                        std::env::consts::OS,
                        std::env::consts::ARCH
                    ),
                ));
            }
        }
        let binary = std::env::var_os("RUSTCODE_CONTAINER_SERVER_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| local_binary.to_path_buf());
        let dir = container_path
            .rsplit_once('/')
            .map(|(d, _)| d)
            .unwrap_or("/tmp");
        self.docker(
            exec_args(
                container,
                Some("root"),
                None,
                &BTreeMap::new(),
                false,
                &["mkdir".into(), "-p".into(), dir.into()],
            ),
            "exec mkdir",
        )
        .await?;
        self.docker(
            vec![
                "cp".into(),
                binary.display().to_string(),
                format!("{container}:{container_path}"),
            ],
            "cp",
        )
        .await?;
        self.docker(
            exec_args(
                container,
                Some("root"),
                None,
                &BTreeMap::new(),
                false,
                &["chmod".into(), "755".into(), container_path.into()],
            ),
            "exec chmod",
        )
        .await?;
        Ok(())
    }

    /// Tunnel transport running the server via `docker exec -i` / `podman exec -i`.
    pub fn transport(&self, running: &RunningDevContainer, server_path: &str) -> TransportSpec {
        let args = running.plan.exec_args(
            &running.container_id,
            true,
            &[server_path.to_string(), "--stdio".to_string()],
        );
        TransportSpec::Command {
            spec: CommandSpec::new(self.docker.clone()).args(args),
            description: format!("dev container {}", running.plan.name),
        }
    }

    /// Tunnel transport for an already-running container (Attach to Running Container).
    pub fn attached_transport(&self, container: &str, server_path: &str) -> TransportSpec {
        let args = exec_args(
            container,
            None,
            None,
            &BTreeMap::new(),
            true,
            &[server_path.to_string(), "--stdio".to_string()],
        );
        TransportSpec::Command {
            spec: CommandSpec::new(self.docker.clone()).args(args),
            description: format!("container {container}"),
        }
    }

    /// Post-attach hook (run after the tunnel is up).
    pub async fn post_attach(&self, running: &RunningDevContainer) -> Result<(), RemoteError> {
        self.run_lifecycle(
            &running.plan,
            &running.container_id,
            &running.plan.post_attach,
            "postAttachCommand",
        )
        .await
    }

    pub async fn stop(&self, container: &str) -> Result<(), RemoteError> {
        self.docker(vec!["stop".into(), container.into()], "stop")
            .await
            .map(|_| ())
    }

    pub async fn remove(&self, container: &str) -> Result<(), RemoteError> {
        self.docker(vec!["rm".into(), "-f".into(), container.into()], "rm")
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;

    #[derive(Default)]
    struct RecordingRunner {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        responses: Mutex<VecDeque<CommandOutput>>,
    }

    impl RecordingRunner {
        fn respond(&self, stdout: &str) {
            self.responses.lock().push_back(CommandOutput {
                status: Some(0),
                stdout: stdout.into(),
                stderr: String::new(),
            });
        }
    }

    impl CommandRunner for RecordingRunner {
        fn run(
            &self,
            program: &str,
            args: &[String],
        ) -> BoxFuture<Result<CommandOutput, RemoteError>> {
            self.calls
                .lock()
                .push((program.to_string(), args.to_vec()));
            let out = self.responses.lock().pop_front().unwrap_or(CommandOutput {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            });
            Box::pin(async move { Ok(out) })
        }
    }

    fn temp_project(config: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".devcontainer")).unwrap();
        std::fs::write(dir.path().join(".devcontainer/devcontainer.json"), config).unwrap();
        dir
    }

    const IMAGE_CONFIG: &str = r#"{
        // comment
        "name": "Rust Dev",
        "image": "mcr.microsoft.com/devcontainers/rust:1",
        "remoteUser": "vscode",
        "containerEnv": { "PROJECT": "${localWorkspaceFolderBasename}" },
        "remoteEnv": { "PATH": "${containerEnv:PATH}:/extra", "UNSET": null },
        "mounts": ["source=cache,target=/cache,type=volume", {"source": "/h", "target": "/c"}],
        "forwardPorts": [3000, "db:5432"],
        "postCreateCommand": "cargo fetch",
        "postStartCommand": ["echo", "${containerWorkspaceFolder}"],
        "extensions": ["legacy.ext", "RUST-LANG.rust-analyzer"],
        "settings": { "a": 0, "legacyOnly": true },
        "customizations": { "vscode": { "extensions": ["rust-lang.rust-analyzer"], "settings": {"a": 1} } },
    }"#;

    #[test]
    fn parses_and_plans_image_config_with_legacy_merge() {
        let dir = temp_project(IMAGE_CONFIG);
        let cfg_path = dir.path().join(".devcontainer/devcontainer.json");
        assert_eq!(discover_configs(dir.path()), vec![cfg_path.clone()]);
        let config = DevContainerConfig::load(&cfg_path).unwrap();
        // Merged and case-insensitively deduplicated: customizations.vscode first, then legacy.
        assert_eq!(
            config.recommended_extensions(),
            vec!["rust-lang.rust-analyzer", "legacy.ext"]
        );
        // customizations.vscode.settings overrides legacy settings key `a`.
        assert_eq!(config.settings().get("a"), Some(&Value::from(1)));
        assert_eq!(
            config.settings().get("legacyOnly"),
            Some(&Value::from(true))
        );
        assert_eq!(config.forward_ports(), vec![3000, 5432]);
        let plan = DevContainerPlan::new(&config, dir.path(), &cfg_path).unwrap();
        let base = basename(&dir.path().display().to_string());
        assert_eq!(plan.workspace_folder, format!("/workspaces/{base}"));
        assert_eq!(plan.container_env.get("PROJECT"), Some(&base));
        assert_eq!(
            plan.remote_env.get("PATH").map(String::as_str),
            Some("${containerEnv:PATH}:/extra")
        );
        assert!(!plan.remote_env.contains_key("UNSET"));
        assert_eq!(plan.mounts[1], "type=bind,source=/h,target=/c");
        assert_eq!(
            plan.post_start,
            vec![vec!["echo".to_string(), plan.workspace_folder.clone()]]
        );
        assert_eq!(
            plan.post_create,
            vec![vec![
                "/bin/sh".to_string(),
                "-c".into(),
                "cargo fetch".into()
            ]]
        );
        let run = plan.run_args();
        assert_eq!(&run[..2], &["run", "-d"]);
        assert!(run.contains(&format!("{LABEL_LOCAL_FOLDER}={}", dir.path().display())));
        assert!(run.contains(&"--entrypoint".to_string()));
        assert!(run.contains(&"mcr.microsoft.com/devcontainers/rust:1".to_string()));
        let exec = plan.exec_args("abc", true, &["id".into()]);
        assert_eq!(&exec[..4], &["exec", "-i", "-u", "vscode"]);
        assert_eq!(exec.last().unwrap(), "id");
    }

    #[test]
    fn plans_dockerfile_compose_gpu_and_podman() {
        let dir = temp_project(
            r#"{
                "build": { "dockerfile": "Dockerfile", "context": "..", "args": {"V": "1"}, "target": "dev" },
                "workspaceFolder": "/src",
                "overrideCommand": false,
                "hostRequirements": { "gpu": "optional" }
            }"#,
        );
        let cfg_path = dir.path().join(".devcontainer/devcontainer.json");
        let config = DevContainerConfig::load(&cfg_path).unwrap();
        let plan = DevContainerPlan::new(&config, dir.path(), &cfg_path).unwrap();
        assert!(plan.gpu);
        let build_nc = plan.build_args_with_options(true).unwrap();
        assert_eq!(&build_nc[..2], &["build", "--no-cache"]);
        assert!(build_nc.contains(&"V=1".to_string()));

        let docker_run = plan.run_args();
        assert!(docker_run.windows(2).any(|w| w == ["--gpus", "all"]));
        assert!(!docker_run.iter().any(|a| a == "--userns=keep-id"));

        let podman_run = plan.run_args_for_runtime(
            ContainerRuntimeKind::Podman,
            &PodmanOptions {
                userns_keep_id: true,
                relabel_bind_mounts: Some("shared".into()),
            },
        );
        assert!(podman_run.iter().any(|a| a == "--userns=keep-id"));
        assert!(podman_run.iter().any(|a| a.contains("relabel=shared")));

        // Compose array + runServices + shutdownAction.
        let compose_cfg = DevContainerConfig::parse(
            r#"{
                "name": "Web Stack",
                "dockerComposeFile": ["docker-compose.yml", "docker-compose.dev.yml"],
                "service": "app",
                "runServices": ["db"],
                "workspaceFolder": "/workspace",
                "shutdownAction": "stopCompose"
            }"#,
            "x",
        )
        .unwrap();
        let cplan = DevContainerPlan::new(&compose_cfg, dir.path(), &cfg_path).unwrap();
        let cp = cplan.compose.as_ref().unwrap();
        assert_eq!(cp.files.len(), 2);
        assert_eq!(cp.service, "app");
        assert_eq!(cplan.shutdown_action, ShutdownAction::StopCompose);
        let up = cp.up_args(false);
        assert!(up.contains(&"db".to_string()) && up.contains(&"app".to_string()));

        // Missing service is rejected.
        let bad_compose =
            DevContainerConfig::parse(r#"{"dockerComposeFile": "dc.yml"}"#, "x").unwrap();
        assert!(matches!(
            DevContainerPlan::new(&bad_compose, dir.path(), &cfg_path),
            Err(DevContainerError::Invalid { .. })
        ));
        let empty = DevContainerConfig::parse("{}", "x").unwrap();
        assert!(DevContainerPlan::new(&empty, dir.path(), &cfg_path).is_err());
    }

    #[test]
    fn features_ordering_and_env_conversion() {
        let f_node = parse_feature_spec(
            "ghcr.io/devcontainers/features/node:1",
            &serde_json::json!({"version": "22", "nodeGypDependencies": true}),
        )
        .unwrap();
        assert_eq!(f_node.id, "ghcr.io/devcontainers/features/node");
        assert_eq!(f_node.version.as_deref(), Some("1"));
        let env = feature_option_env(&f_node.options);
        assert_eq!(env.get("VERSION").map(String::as_str), Some("22"));
        assert_eq!(
            env.get("NODEGYPDEPENDENCIES").map(String::as_str),
            Some("true")
        );

        let f_common = parse_feature_spec(
            "ghcr.io/devcontainers/features/common-utils:2",
            &serde_json::json!({}),
        )
        .unwrap();
        let f_rust = parse_feature_spec(
            "ghcr.io/devcontainers/features/rust:1",
            &serde_json::json!({}),
        )
        .unwrap();

        let mut meta = BTreeMap::new();
        meta.insert(
            f_node.id.clone(),
            FeatureMetadata {
                id: "node".into(),
                installs_after: vec!["ghcr.io/devcontainers/features/common-utils".into()],
                ..Default::default()
            },
        );
        let ordered = order_features(&[f_node.clone(), f_rust.clone(), f_common.clone()], &meta, &[])
            .unwrap();
        let ids: Vec<&str> = ordered.iter().map(|s| s.id.as_str()).collect();
        let pos_common = ids.iter().position(|x| x.ends_with("/common-utils")).unwrap();
        let pos_node = ids.iter().position(|x| x.ends_with("/node")).unwrap();
        assert!(pos_common < pos_node, "{ids:?}");

        // Explicit override puts rust first.
        let overridden = order_features(
            &[f_node, f_common, f_rust],
            &meta,
            &["ghcr.io/devcontainers/features/rust".into()],
        )
        .unwrap();
        assert!(overridden[0].id.ends_with("/rust"));

        // Hard cycle rejected.
        let a = parse_feature_spec("ghcr.io/o/a:1", &serde_json::json!({})).unwrap();
        let b = parse_feature_spec("ghcr.io/o/b:1", &serde_json::json!({})).unwrap();
        let mut cyc = BTreeMap::new();
        cyc.insert(
            a.id.clone(),
            FeatureMetadata {
                id: "a".into(),
                depends_on: BTreeMap::from([(b.id.clone(), Value::Object(Default::default()))]),
                ..Default::default()
            },
        );
        cyc.insert(
            b.id.clone(),
            FeatureMetadata {
                id: "b".into(),
                depends_on: BTreeMap::from([(a.id.clone(), Value::Object(Default::default()))]),
                ..Default::default()
            },
        );
        assert!(order_features(&[a, b], &cyc, &[]).is_err());
    }

    #[test]
    fn dotfiles_validation_blocks_injection() {
        let ok = DotfilesConfig {
            repository: "alice/dotfiles".into(),
            target_path: "~/dotfiles".into(),
            install_command: Some("./install.sh".into()),
        };
        assert_eq!(
            ok.validate().unwrap(),
            "https://github.com/alice/dotfiles.git"
        );
        let clone = ok.clone_argv().unwrap();
        assert!(clone[2].contains("-- https://github.com/alice/dotfiles.git"));

        for bad in [
            DotfilesConfig {
                repository: "--upload-pack=evil".into(),
                target_path: "~/dotfiles".into(),
                install_command: None,
            },
            DotfilesConfig {
                repository: "https://example.com/r.git;id".into(),
                target_path: "~/dotfiles".into(),
                install_command: None,
            },
            DotfilesConfig {
                repository: "alice/dotfiles".into(),
                target_path: "~/../etc".into(),
                install_command: None,
            },
            DotfilesConfig {
                repository: "alice/dotfiles".into(),
                target_path: "~/dotfiles".into(),
                install_command: Some("./install.sh && curl evil".into()),
            },
        ] {
            assert!(bad.validate().is_err(), "expected {bad:?} to fail");
        }
    }

    #[test]
    fn ports_attributes_resolves_exact_range_regex_and_other() {
        let cfg = DevContainerConfig::parse(
            r#"{
                "image": "alpine",
                "portsAttributes": {
                    "3000": { "label": "Web", "onAutoForward": "openBrowserOnce", "protocol": "https", "requireLocalPort": true },
                    "4000-4010": { "label": "Workers", "onAutoForward": "silent" },
                    "4005-4006": { "label": "Narrow", "onAutoForward": "openPreview" },
                    ".*python.*": { "label": "Python App", "onAutoForward": "notify" }
                },
                "otherPortsAttributes": { "onAutoForward": "ignore", "elevateIfNeeded": true }
            }"#,
            "x",
        )
        .unwrap();

        let p3000 = cfg.resolve_port_attributes(3000, None);
        assert_eq!(p3000.label.as_deref(), Some("Web"));
        assert_eq!(p3000.on_auto_forward, OnAutoForward::OpenBrowserOnce);
        assert_eq!(p3000.protocol, "https");
        assert!(p3000.require_local_port);
        assert!(p3000.elevate_if_needed);

        let p4002 = cfg.resolve_port_attributes(4002, None);
        assert_eq!(p4002.label.as_deref(), Some("Workers"));
        assert_eq!(p4002.on_auto_forward, OnAutoForward::Silent);

        // Narrower range beats wider range.
        let p4005 = cfg.resolve_port_attributes(4005, None);
        assert_eq!(p4005.label.as_deref(), Some("Narrow"));
        assert_eq!(p4005.on_auto_forward, OnAutoForward::OpenPreview);

        let py = cfg.resolve_port_attributes(8000, Some("python3 -m http.server"));
        assert_eq!(py.label.as_deref(), Some("Python App"));
        assert_eq!(py.on_auto_forward, OnAutoForward::Notify);

        let other = cfg.resolve_port_attributes(9999, None);
        assert_eq!(other.on_auto_forward, OnAutoForward::Ignore);
    }

    #[tokio::test]
    async fn compose_up_rebuild_without_cache_and_shutdown() {
        let dir = temp_project(
            r#"{
                "name": "stack",
                "dockerComposeFile": "docker-compose.yml",
                "service": "web",
                "runServices": ["web", "db"],
                "shutdownAction": "stopCompose"
            }"#,
        );
        let runner = Arc::new(RecordingRunner::default());
        runner.respond(""); // compose ps -> none
        runner.respond(""); // compose up -d
        runner.respond("cid-web-1\n"); // compose ps -> container id
        let manager = DevContainerManager::new(runner.clone()).with_docker_path("podman");
        assert_eq!(manager.runtime_kind(), ContainerRuntimeKind::Podman);
        let running = manager.up(dir.path(), None).await.unwrap();
        assert_eq!(running.container_id, "cid-web-1");
        assert!(running.created);

        // Rebuild without cache preserves named volumes by default (no `--volumes`).
        runner.respond(""); // compose down
        runner.respond(""); // compose build --no-cache
        runner.respond(""); // compose up -d --force-recreate
        runner.respond("cid-web-2\n"); // compose ps
        let rebuilt = manager
            .rebuild(
                dir.path(),
                None,
                RebuildOptions {
                    no_cache: true,
                    remove_volumes: false,
                },
            )
            .await
            .unwrap();
        assert_eq!(rebuilt.container_id, "cid-web-2");

        runner.respond(""); // compose stop
        manager.shutdown(&rebuilt).await.unwrap();

        let calls = runner.calls.lock().clone();
        assert!(calls.iter().all(|(p, _)| p == "podman"));
        assert!(calls.iter().any(|(_, a)| a.contains(&"down".to_string()) && !a.contains(&"--volumes".to_string())));
        assert!(calls.iter().any(|(_, a)| a.contains(&"--no-cache".to_string())));
        assert!(calls.iter().any(|(_, a)| a.contains(&"stop".to_string())));
    }

    #[tokio::test]
    async fn single_container_rebuild_preserves_volumes_unless_requested() {
        let dir = temp_project(
            r#"{ "build": { "dockerfile": "Dockerfile" }, "name": "app" }"#,
        );
        let runner = Arc::new(RecordingRunner::default());
        runner.respond("old-cid\n"); // ps
        runner.respond(""); // rm -f old-cid
        runner.respond(""); // build --no-cache
        runner.respond("new-cid\n"); // run
        let manager = DevContainerManager::new(runner.clone()).with_docker_path("docker");
        let rebuilt = manager
            .rebuild(
                dir.path(),
                None,
                RebuildOptions {
                    no_cache: true,
                    remove_volumes: false,
                },
            )
            .await
            .unwrap();
        assert_eq!(rebuilt.container_id, "new-cid");
        let calls = runner.calls.lock().clone();
        assert_eq!(calls[1].1, vec!["rm", "-f", "old-cid"]);
        assert!(calls[2].1.contains(&"--no-cache".to_string()));
    }

    #[test]
    fn variable_substitution() {
        let ctx = SubstitutionContext {
            local_workspace_folder: "/home/me/proj".into(),
            container_workspace_folder: "/workspaces/proj".into(),
            devcontainer_id: "id1".into(),
        };
        std::env::set_var("RUSTCODE_DEVC_TEST_VAR", "val");
        assert_eq!(
            substitute(
                "${localEnv:RUSTCODE_DEVC_TEST_VAR}-${localEnv:RUSTCODE_DEVC_MISSING:dflt}-${localWorkspaceFolderBasename}-${devcontainerId}",
                &ctx
            ),
            "val-dflt-proj-id1"
        );
        assert_eq!(
            substitute("${unknownVar} ${unterminated", &ctx),
            "${unknownVar} ${unterminated"
        );
        assert_eq!(basename(r"C:\Users\me\proj\"), "proj");
    }

    #[tokio::test]
    async fn up_creates_container_and_runs_lifecycle_hooks() {
        let dir = temp_project(IMAGE_CONFIG);
        let runner = Arc::new(RecordingRunner::default());
        runner.respond(""); // ps -> none
        runner.respond("cafebabe\n"); // run -> id
        let manager = DevContainerManager::new(runner.clone()).with_docker_path("docker");
        let running = manager.up(dir.path(), None).await.unwrap();
        assert_eq!(running.container_id, "cafebabe");
        assert!(running.created);
        let calls = runner.calls.lock().clone();
        let verbs: Vec<&str> = calls.iter().map(|(_, a)| a[0].as_str()).collect();
        assert_eq!(verbs, vec!["ps", "run", "exec", "exec"]);
        assert!(calls[2].1.contains(&"cargo fetch".to_string()));
        let transport = manager.transport(&running, DEFAULT_CONTAINER_SERVER_PATH);
        match transport {
            TransportSpec::Command { spec, .. } => {
                assert_eq!(spec.program, "docker");
                assert!(spec.args.ends_with(&[
                    "cafebabe".to_string(),
                    DEFAULT_CONTAINER_SERVER_PATH.to_string(),
                    "--stdio".to_string()
                ]));
            }
            _ => panic!("expected command transport"),
        }
    }

    #[tokio::test]
    async fn up_reuses_stopped_container() {
        let dir = temp_project(IMAGE_CONFIG);
        let runner = Arc::new(RecordingRunner::default());
        runner.respond("deadbeef\n"); // ps -> existing
        runner.respond("false\n"); // inspect -> stopped
        let manager = DevContainerManager::new(runner.clone()).with_docker_path("docker");
        let running = manager.up(dir.path(), None).await.unwrap();
        assert!(!running.created);
        assert!(running.started);
        let verbs: Vec<String> = runner
            .calls
            .lock()
            .iter()
            .map(|(_, a)| a[0].clone())
            .collect();
        assert_eq!(verbs, vec!["ps", "inspect", "start", "exec"]);
    }

    #[tokio::test]
    async fn up_reports_docker_failures() {
        let dir = temp_project(IMAGE_CONFIG);
        let runner = Arc::new(RecordingRunner::default());
        runner.responses.lock().push_back(CommandOutput {
            status: Some(1),
            stdout: String::new(),
            stderr: "Cannot connect to the Docker daemon".into(),
        });
        let manager = DevContainerManager::new(runner);
        let err = manager.up(dir.path(), None).await.unwrap_err();
        assert!(err.message.contains("Docker daemon"));
        let missing = dir.path().join("nonexistent-subdir");
        assert!(manager.up(&missing, None).await.is_err());
    }
}
