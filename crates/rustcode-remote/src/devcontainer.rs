//! Dev Containers: `devcontainer.json` discovery/parsing, variable
//! substitution, Docker CLI orchestration (build / run / reuse / lifecycle
//! hooks), `rustcode-server` installation, and the `docker exec` tunnel.

use crate::mux::BoxFuture;
use crate::protocol::RemoteError;
use crate::ssh::parse_uname;
use crate::transport::{CommandSpec, TransportSpec};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

/// Label recording the host folder a container was created for (VS Code compatible).
pub const LABEL_LOCAL_FOLDER: &str = "devcontainer.local_folder";
/// Label recording the config file a container was created from (VS Code compatible).
pub const LABEL_CONFIG_FILE: &str = "devcontainer.config_file";
/// Default in-container install path of the server.
pub const DEFAULT_CONTAINER_SERVER_PATH: &str = "/tmp/.rustcode-server/bin/rustcode-server";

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

/// Parsed `devcontainer.json` (the subset RustCode orchestrates).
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
    pub docker_compose_file: Option<Value>,
    pub service: Option<String>,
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
    pub run_args: Vec<String>,
    pub override_command: Option<bool>,
    pub init: Option<bool>,
    pub privileged: Option<bool>,
    #[serde(default)]
    pub cap_add: Vec<String>,
    #[serde(default)]
    pub security_opt: Vec<String>,
    pub initialize_command: Option<LifecycleCommand>,
    pub on_create_command: Option<LifecycleCommand>,
    pub update_content_command: Option<LifecycleCommand>,
    pub post_create_command: Option<LifecycleCommand>,
    pub post_start_command: Option<LifecycleCommand>,
    pub post_attach_command: Option<LifecycleCommand>,
    #[serde(default)]
    pub features: BTreeMap<String, Value>,
    pub customizations: Option<Value>,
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
        let clean = rustcode_protocols::dap::launch::strip_jsonc(text).map_err(|e| DevContainerError::Invalid {
            path: path_for_errors.to_string(),
            message: e.to_string(),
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

    /// Extension ids from `customizations.vscode.extensions`.
    pub fn recommended_extensions(&self) -> Vec<String> {
        self.customizations
            .as_ref()
            .and_then(|c| c.pointer("/vscode/extensions"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    }

    /// Settings from `customizations.vscode.settings`.
    pub fn settings(&self) -> serde_json::Map<String, Value> {
        self.customizations
            .as_ref()
            .and_then(|c| c.pointer("/vscode/settings"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    }

    /// Ports from `forwardPorts` (numbers or `"host:port"` strings → port part).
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

/// Fully-resolved plan for creating/attaching a dev container.
#[derive(Debug, Clone, PartialEq)]
pub struct DevContainerPlan {
    pub name: String,
    pub local_folder: PathBuf,
    pub config_file: PathBuf,
    pub id: String,
    /// Image to run (pulled or built).
    pub image: String,
    /// `docker build` argv (without the docker binary) when a Dockerfile is used.
    pub build_args: Option<Vec<String>>,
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
    pub cap_add: Vec<String>,
    pub security_opt: Vec<String>,
    pub initialize_command: Vec<Vec<String>>,
    pub on_create: Vec<Vec<String>>,
    pub post_create: Vec<Vec<String>>,
    pub post_start: Vec<Vec<String>>,
    pub post_attach: Vec<Vec<String>>,
    pub forward_ports: Vec<u16>,
    pub recommended_extensions: Vec<String>,
}

impl DevContainerPlan {
    pub fn new(
        config: &DevContainerConfig,
        local_folder: &Path,
        config_file: &Path,
    ) -> Result<Self, DevContainerError> {
        if config.docker_compose_file.is_some() {
            return Err(DevContainerError::Unsupported(
                "dockerComposeFile-based dev containers are not supported yet; use `image` or `build`".into(),
            ));
        }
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

        let config_dir = config_file.parent().unwrap_or(local_folder);
        let dockerfile = config
            .build
            .as_ref()
            .and_then(|b| b.dockerfile.clone())
            .or_else(|| config.docker_file.clone());
        let (image, build_args) = match (&config.image, dockerfile) {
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
                (tag, Some(args))
            }
            (Some(image), None) => (sub(image), None),
            (None, None) => {
                return Err(DevContainerError::Unsupported(
                    "devcontainer.json must specify `image` or `build.dockerfile`".into(),
                ))
            }
        };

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
            name: config
                .name
                .clone()
                .unwrap_or_else(|| basename(&local)),
            local_folder: local_folder.to_path_buf(),
            config_file: config_file.to_path_buf(),
            id,
            image,
            build_args,
            workspace_folder,
            workspace_mount,
            mounts: config.mounts.iter().map(|m| sub(&m.to_mount_arg())).collect(),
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
            remote_user: config.remote_user.clone().or_else(|| config.container_user.clone()),
            container_user: config.container_user.clone(),
            run_args: config.run_args.iter().map(|a| sub(a)).collect(),
            override_command: config.override_command.unwrap_or(true),
            init: config.init.unwrap_or(false),
            privileged: config.privileged.unwrap_or(false),
            cap_add: config.cap_add.clone(),
            security_opt: config.security_opt.clone(),
            initialize_command: argvs(&config.initialize_command),
            on_create,
            post_create: argvs(&config.post_create_command),
            post_start: argvs(&config.post_start_command),
            post_attach: argvs(&config.post_attach_command),
            forward_ports: config.forward_ports(),
            recommended_extensions: config.recommended_extensions(),
        })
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

    /// `docker run` argv for a new container.
    pub fn run_args(&self) -> Vec<String> {
        let mut args = vec![
            "run".to_string(),
            "-d".into(),
            "--label".into(),
            format!("{LABEL_LOCAL_FOLDER}={}", self.local_folder.display()),
            "--label".into(),
            format!("{LABEL_CONFIG_FILE}={}", self.config_file.display()),
            "--mount".into(),
            self.workspace_mount.clone(),
        ];
        for mount in &self.mounts {
            args.push("--mount".into());
            args.push(mount.clone());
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
            args.push("echo Container started; trap 'exit 0' 15; while sleep 1 & wait $!; do :; done".into());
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

/// Runs host commands (the Docker CLI). Real implementation: [`SystemCommandRunner`].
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
                RemoteError::new(RemoteError::UNAVAILABLE, format!("failed to run {program}: {e}"))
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

/// Orchestrates dev containers through the Docker CLI.
#[derive(Clone)]
pub struct DevContainerManager {
    pub docker: String,
    runner: Arc<dyn CommandRunner>,
}

impl std::fmt::Debug for DevContainerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevContainerManager").field("docker", &self.docker).finish()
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
        return ("cmd".into(), vec!["/d".into(), "/s".into(), "/c".into(), argv[2].clone()]);
    }
    (argv[0].clone(), argv[1..].to_vec())
}

impl DevContainerManager {
    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            docker: std::env::var("RUSTCODE_DOCKER_BIN")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "docker".to_string()),
            runner,
        }
    }

    async fn docker(&self, args: Vec<String>, what: &str) -> Result<CommandOutput, RemoteError> {
        let out = self.runner.run(&self.docker, &args).await?;
        if !out.success() {
            return Err(RemoteError::new(
                RemoteError::UNAVAILABLE,
                format!("docker {what} failed: {}", out.stderr.trim()),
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

    async fn run_lifecycle(&self, plan: &DevContainerPlan, container: &str, commands: &[Vec<String>], hook: &str) -> Result<(), RemoteError> {
        for argv in commands {
            let args = plan.exec_args(container, false, argv);
            self.docker(args, hook).await?;
        }
        Ok(())
    }

    /// Create (or reuse and start) the dev container for `local_folder`.
    pub async fn up(
        &self,
        local_folder: &Path,
        config_file: Option<&Path>,
    ) -> Result<RunningDevContainer, RemoteError> {
        let (config_path, config) = Self::resolve_config(local_folder, config_file)?;
        let plan = DevContainerPlan::new(&config, local_folder, &config_path)?;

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
                    vec!["inspect".into(), "-f".into(), "{{.State.Running}}".into(), id.clone()],
                    "inspect",
                )
                .await?
                .stdout
                .trim()
                == "true";
            if !running {
                self.docker(vec!["start".into(), id.clone()], "start").await?;
                self.run_lifecycle(&plan, &id, &plan.post_start, "postStartCommand").await?;
            }
            return Ok(RunningDevContainer {
                container_id: id,
                created: false,
                started: !running,
                plan,
            });
        }

        if let Some(build) = &plan.build_args {
            self.docker(build.clone(), "build").await?;
        }
        let id = self
            .docker(plan.run_args(), "run")
            .await?
            .stdout
            .trim()
            .to_string();
        if id.is_empty() {
            return Err(RemoteError::new(RemoteError::UNAVAILABLE, "docker run returned no container id"));
        }
        self.run_lifecycle(&plan, &id, &plan.on_create, "onCreateCommand").await?;
        self.run_lifecycle(&plan, &id, &plan.post_create, "postCreateCommand").await?;
        self.run_lifecycle(&plan, &id, &plan.post_start, "postStartCommand").await?;
        Ok(RunningDevContainer {
            container_id: id,
            created: true,
            started: true,
            plan,
        })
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
                exec_args(container, None, None, &BTreeMap::new(), false, &["uname".into(), "-s".into(), "-m".into()]),
                "exec uname",
            )
            .await?;
        if let Some((os, arch)) = parse_uname(&uname.stdout) {
            if !crate::ssh::platform_matches_local(&os, &arch) && std::env::var_os("RUSTCODE_CONTAINER_SERVER_BIN").is_none() {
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
        let dir = container_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("/tmp");
        self.docker(
            exec_args(container, Some("root"), None, &BTreeMap::new(), false, &["mkdir".into(), "-p".into(), dir.into()]),
            "exec mkdir",
        )
        .await?;
        self.docker(
            vec!["cp".into(), binary.display().to_string(), format!("{container}:{container_path}")],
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

    /// Tunnel transport running the server via `docker exec -i`.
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
        self.run_lifecycle(&running.plan, &running.container_id, &running.plan.post_attach, "postAttachCommand")
            .await
    }

    pub async fn stop(&self, container: &str) -> Result<(), RemoteError> {
        self.docker(vec!["stop".into(), container.into()], "stop").await.map(|_| ())
    }

    pub async fn remove(&self, container: &str) -> Result<(), RemoteError> {
        self.docker(vec!["rm".into(), "-f".into(), container.into()], "rm").await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::VecDeque;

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
        fn run(&self, program: &str, args: &[String]) -> BoxFuture<Result<CommandOutput, RemoteError>> {
            self.calls.lock().push((program.to_string(), args.to_vec()));
            let out = self.responses.lock().pop_front().unwrap_or(CommandOutput {
                status: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            });
            Box::pin(async move { Ok(out) })
        }
    }

    fn temp_project(name: &str, config: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustcode-devc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".devcontainer")).unwrap();
        std::fs::write(dir.join(".devcontainer/devcontainer.json"), config).unwrap();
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
        "customizations": { "vscode": { "extensions": ["rust-lang.rust-analyzer"], "settings": {"a": 1} } },
    }"#;

    #[test]
    fn parses_and_plans_image_config() {
        let dir = temp_project("image", IMAGE_CONFIG);
        let cfg_path = dir.join(".devcontainer/devcontainer.json");
        assert_eq!(discover_configs(&dir), vec![cfg_path.clone()]);
        let config = DevContainerConfig::load(&cfg_path).unwrap();
        assert_eq!(config.recommended_extensions(), vec!["rust-lang.rust-analyzer"]);
        assert_eq!(config.settings().get("a"), Some(&Value::from(1)));
        assert_eq!(config.forward_ports(), vec![3000, 5432]);
        let plan = DevContainerPlan::new(&config, &dir, &cfg_path).unwrap();
        let base = basename(&dir.display().to_string());
        assert_eq!(plan.workspace_folder, format!("/workspaces/{base}"));
        assert_eq!(plan.container_env.get("PROJECT"), Some(&base));
        assert_eq!(
            plan.remote_env.get("PATH").map(String::as_str),
            Some("${containerEnv:PATH}:/extra")
        );
        assert!(!plan.remote_env.contains_key("UNSET"));
        assert_eq!(plan.mounts[1], "type=bind,source=/h,target=/c");
        assert_eq!(plan.post_start, vec![vec!["echo".to_string(), plan.workspace_folder.clone()]]);
        assert_eq!(plan.post_create, vec![vec!["/bin/sh".to_string(), "-c".into(), "cargo fetch".into()]]);
        let run = plan.run_args();
        assert_eq!(&run[..2], &["run", "-d"]);
        assert!(run.contains(&format!("{LABEL_LOCAL_FOLDER}={}", dir.display())));
        assert!(run.contains(&"--entrypoint".to_string()));
        assert!(run.contains(&"mcr.microsoft.com/devcontainers/rust:1".to_string()));
        let exec = plan.exec_args("abc", true, &["id".into()]);
        assert_eq!(&exec[..4], &["exec", "-i", "-u", "vscode"]);
        assert_eq!(exec.last().unwrap(), "id");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plans_dockerfile_builds_and_rejects_compose() {
        let dir = temp_project(
            "build",
            r#"{ "build": { "dockerfile": "Dockerfile", "context": "..", "args": {"V": "1"}, "target": "dev" },
                 "workspaceFolder": "/src", "overrideCommand": false }"#,
        );
        let cfg_path = dir.join(".devcontainer/devcontainer.json");
        let config = DevContainerConfig::load(&cfg_path).unwrap();
        let plan = DevContainerPlan::new(&config, &dir, &cfg_path).unwrap();
        let build = plan.build_args.clone().unwrap();
        assert_eq!(build[0], "build");
        assert!(build.contains(&"--build-arg".to_string()) && build.contains(&"V=1".to_string()));
        assert!(build.contains(&"dev".to_string()));
        assert!(plan.image.starts_with("rustcode-dev-"));
        assert_eq!(plan.workspace_folder, "/src");
        assert!(plan.workspace_mount.ends_with("target=/src"));
        assert_eq!(plan.run_args().last().unwrap(), &plan.image);

        let compose = DevContainerConfig::parse(r#"{"dockerComposeFile": "dc.yml", "service": "app"}"#, "x").unwrap();
        assert!(matches!(
            DevContainerPlan::new(&compose, &dir, &cfg_path),
            Err(DevContainerError::Unsupported(_))
        ));
        let empty = DevContainerConfig::parse("{}", "x").unwrap();
        assert!(DevContainerPlan::new(&empty, &dir, &cfg_path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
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
            substitute("${localEnv:RUSTCODE_DEVC_TEST_VAR}-${localEnv:RUSTCODE_DEVC_MISSING:dflt}-${localWorkspaceFolderBasename}-${devcontainerId}", &ctx),
            "val-dflt-proj-id1"
        );
        assert_eq!(substitute("${unknownVar} ${unterminated", &ctx), "${unknownVar} ${unterminated");
        assert_eq!(basename(r"C:\Users\me\proj\"), "proj");
    }

    #[tokio::test]
    async fn up_creates_container_and_runs_lifecycle_hooks() {
        let dir = temp_project("up", IMAGE_CONFIG);
        let runner = Arc::new(RecordingRunner::default());
        runner.respond(""); // ps -> none
        runner.respond("cafebabe\n"); // run -> id
        let mut manager = DevContainerManager::new(runner.clone());
        manager.docker = "docker".into();
        let running = manager.up(&dir, None).await.unwrap();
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn up_reuses_stopped_container() {
        let dir = temp_project("reuse", IMAGE_CONFIG);
        let runner = Arc::new(RecordingRunner::default());
        runner.respond("deadbeef\n"); // ps -> existing
        runner.respond("false\n"); // inspect -> stopped
        let mut manager = DevContainerManager::new(runner.clone());
        manager.docker = "docker".into();
        let running = manager.up(&dir, None).await.unwrap();
        assert!(!running.created);
        assert!(running.started);
        let verbs: Vec<String> = runner.calls.lock().iter().map(|(_, a)| a[0].clone()).collect();
        assert_eq!(verbs, vec!["ps", "inspect", "start", "exec"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn up_reports_docker_failures() {
        let dir = temp_project("fail", IMAGE_CONFIG);
        let runner = Arc::new(RecordingRunner::default());
        runner.responses.lock().push_back(CommandOutput {
            status: Some(1),
            stdout: String::new(),
            stderr: "Cannot connect to the Docker daemon".into(),
        });
        let manager = DevContainerManager::new(runner);
        let err = manager.up(&dir, None).await.unwrap_err();
        assert!(err.message.contains("Docker daemon"));
        let missing = std::env::temp_dir().join("rustcode-devc-none-xyz");
        assert!(manager.up(&missing, None).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
