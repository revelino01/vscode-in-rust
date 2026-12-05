//! Remote development commands, pickers, and interactive auth prompt models.
//!
//! The workbench only *requests* remote operations; the app runtime owns the tunnel
//! (`rustcode-app::remote`) and drains [`RemoteRequest`]s from the window each tick so
//! long-running connects (SSH handshakes, WSL startup, dev container builds) never block the UI.

pub mod views;
pub use views::{
    ComposeTargetEntry, ExtensionPlacementBadge, ForwardedPort, PortDisplayMetadata, PortsView,
    RemoteExplorerView, RemoteViewAction, WslDistroEntry,
};

use rustcode_remote::{
    SshAuthPrompt, SshAuthPromptKind, WslDistro,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// A remote operation requested from the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteRequest {
    /// `ssh-remote+<host>` where host is `[user@]host[:port]` or an `~/.ssh/config` alias.
    ConnectSsh { host: String },
    /// `wsl+<distro>` (`None` connects to the default WSL distribution).
    ConnectWsl { distro: Option<String> },
    /// Build/start the dev container for a local folder and reopen it inside.
    ReopenInContainer { folder: PathBuf },
    /// Rebuild the dev container for `folder` (preserving named volumes; optional `--no-cache`).
    RebuildContainer { folder: PathBuf, no_cache: bool },
    /// Open a specific `dockerComposeFile` service for `folder`.
    OpenComposeContainer {
        folder: PathBuf,
        config_file: PathBuf,
        service: String,
    },
    /// Attach to an already running container by name.
    AttachContainer { container: String },
    /// Connect to `rustcode-server --listen` at host:port.
    ConnectTunnel { host: String, port: u16 },
    /// Connect to `rustcode-server --listen` over TLS (`tls+<host>:<port>`).
    ConnectTlsTunnel {
        host: String,
        port: u16,
        pinned_sha256: Option<String>,
    },
    /// Install a local `.vsix` inside the currently connected remote server.
    InstallRemoteExtension { vsix_path: PathBuf, force: bool },
    /// Uninstall an extension (`<publisher>.<name>`) from the connected remote server.
    UninstallRemoteExtension { extension_id: String },
    /// Close the remote connection and return to a local window.
    Close,
    /// Make a port of the connected remote reachable on this machine.
    ForwardPort { port: u16 },
    StopForwarding { port: u16 },
}

impl RemoteRequest {
    /// The `vscode-remote` authority string this request targets, if any.
    pub fn authority(&self) -> Option<String> {
        match self {
            Self::ConnectSsh { host } => Some(format!("ssh-remote+{host}")),
            Self::ConnectWsl { distro: Some(d) } => Some(format!("wsl+{d}")),
            Self::ConnectWsl { distro: None } => None,
            Self::ReopenInContainer { .. }
            | Self::RebuildContainer { .. }
            | Self::OpenComposeContainer { .. } => None,
            Self::AttachContainer { container } => Some(format!(
                "attached-container+{}",
                hex(json!({ "containerName": format!("/{container}") })
                    .to_string()
                    .as_bytes())
            )),
            Self::ConnectTunnel { host, port } => Some(format!("tcp+{host}:{port}")),
            Self::ConnectTlsTunnel { host, port, .. } => Some(format!("tls+{host}:{port}")),
            Self::InstallRemoteExtension { .. }
            | Self::UninstallRemoteExtension { .. }
            | Self::Close
            | Self::ForwardPort { .. }
            | Self::StopForwarding { .. } => None,
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// UI-ready view descriptor for an active interactive SSH authentication / host-key prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshAuthPromptView {
    pub title: String,
    pub message: String,
    pub masked: bool,
    pub is_host_key: bool,
    pub host: Option<String>,
    pub key_type: Option<String>,
    pub fingerprint: Option<String>,
    /// Quick-pick/modal choices for host-key confirmation (`["Yes", "No", "Cancel"]`).
    pub choices: Vec<String>,
}

/// Convert a parsed [`SshAuthPrompt`] from `rustcode-remote` into a UI descriptor suitable for
/// QuickInput or a modal confirmation dialog.
pub fn ssh_auth_prompt_view(prompt: &SshAuthPrompt) -> SshAuthPromptView {
    match &prompt.kind {
        SshAuthPromptKind::HostKeyVerification(challenge) => SshAuthPromptView {
            title: format!("Verify SSH Host Key: {}", challenge.host),
            message: format!(
                "{} fingerprint {} — continue connecting and add to known_hosts?",
                challenge.key_type, challenge.fingerprint
            ),
            masked: false,
            is_host_key: true,
            host: Some(challenge.host.clone()),
            key_type: Some(challenge.key_type.clone()),
            fingerprint: Some(challenge.fingerprint.clone()),
            choices: vec!["Yes".into(), "No".into(), "Cancel".into()],
        },
        SshAuthPromptKind::KeyPassphrase { key_path } => SshAuthPromptView {
            title: match key_path {
                Some(p) => format!("SSH Key Passphrase ({p})"),
                None => "SSH Key Passphrase".to_string(),
            },
            message: prompt.message.clone(),
            masked: true,
            is_host_key: false,
            host: None,
            key_type: None,
            fingerprint: None,
            choices: Vec::new(),
        },
        SshAuthPromptKind::KeyboardInteractive => SshAuthPromptView {
            title: "SSH Verification Code (2FA)".to_string(),
            message: prompt.message.clone(),
            masked: !prompt.echo,
            is_host_key: false,
            host: None,
            key_type: None,
            fingerprint: None,
            choices: Vec::new(),
        },
        SshAuthPromptKind::Password => SshAuthPromptView {
            title: "SSH Password".to_string(),
            message: prompt.message.clone(),
            masked: true,
            is_host_key: false,
            host: None,
            key_type: None,
            fingerprint: None,
            choices: Vec::new(),
        },
    }
}

/// Extended context for building the Remote Indicator menu.
#[derive(Debug, Clone, Default)]
pub struct RemoteMenuContext {
    pub remote_label: Option<String>,
    pub has_devcontainer: bool,
    pub has_compose_devcontainer: bool,
    pub is_in_devcontainer: bool,
    pub default_wsl_distro: Option<String>,
    pub has_pending_ssh_prompt: bool,
}

/// Remote commands and their Command Palette titles.
pub const REMOTE_COMMANDS: &[(&str, &str)] = &[
    ("workbench.action.remote.showMenu", "Remote: Show Remote Menu"),
    ("remote-wsl.connect", "WSL: Connect to WSL"),
    (
        "remote-wsl.connectUsingDistro",
        "WSL: Connect to WSL using Distro...",
    ),
    (
        "remote-wsl.reopenFolderInWsl",
        "WSL: Reopen Folder in WSL",
    ),
    ("remote-ssh.connectToHost", "Remote-SSH: Connect to Host..."),
    (
        "remote-ssh.respondAuthPrompt",
        "Remote-SSH: Respond to Authentication Prompt",
    ),
    (
        "remote-containers.reopenInContainer",
        "Dev Containers: Reopen in Container",
    ),
    (
        "remote-containers.rebuildContainer",
        "Dev Containers: Rebuild Container",
    ),
    (
        "remote-containers.rebuildContainerWithoutCache",
        "Dev Containers: Rebuild Container Without Cache",
    ),
    (
        "remote-containers.openCompose",
        "Dev Containers: Open Compose Service...",
    ),
    (
        "remote-containers.attachToRunningContainer",
        "Dev Containers: Attach to Running Container...",
    ),
    (
        "workbench.action.remote.connectToTunnel",
        "Remote: Connect to Tunnel...",
    ),
    (
        "remote.extensions.installRemote",
        "Remote: Install Local VSIX in Remote...",
    ),
    (
        "workbench.action.remote.close",
        "Remote: Close Remote Connection",
    ),
    ("remote.tunnel.forwardCommandPalette", "Ports: Forward a Port"),
    ("~remote.forwardedPorts.focus", "Ports: Focus on Ports View"),
];

/// Palette title for a remote command id.
pub fn remote_command_title(command_id: &str) -> Option<&'static str> {
    REMOTE_COMMANDS
        .iter()
        .find(|(id, _)| *id == command_id)
        .map(|(_, title)| *title)
}

/// Items of the remote indicator menu (`workbench.action.remote.showMenu`).
pub fn remote_menu_items(remote_label: Option<&str>, has_devcontainer: bool) -> Vec<Value> {
    let ctx = RemoteMenuContext {
        remote_label: remote_label.map(str::to_string),
        has_devcontainer,
        is_in_devcontainer: remote_label.is_some_and(|l| l.starts_with("Dev Container:")),
        ..Default::default()
    };
    remote_menu_items_extended(&ctx)
}

/// Rich remote indicator menu items including WSL, SSH auth prompt hooks, Dev Containers
/// (Compose + Rebuild Container / Rebuild Without Cache), remote extension install, and close.
pub fn remote_menu_items_extended(ctx: &RemoteMenuContext) -> Vec<Value> {
    let mut items = Vec::new();
    if ctx.has_pending_ssh_prompt {
        items.push(json!({
            "label": "$(shield) Respond to SSH Authentication Prompt...",
            "description": "Remote-SSH",
            "command": "remote-ssh.respondAuthPrompt"
        }));
    }
    let wsl_desc = match &ctx.default_wsl_distro {
        Some(d) => format!("WSL ({d})"),
        None => "Remote - WSL".to_string(),
    };
    items.push(json!({
        "label": "Connect to WSL",
        "description": wsl_desc,
        "command": "remote-wsl.connect"
    }));
    items.push(json!({
        "label": "Connect to WSL using Distro...",
        "description": "Remote - WSL",
        "command": "remote-wsl.connectUsingDistro"
    }));
    items.push(json!({
        "label": "Connect to Host...",
        "description": "Remote-SSH",
        "command": "remote-ssh.connectToHost"
    }));
    if ctx.has_devcontainer {
        items.push(json!({
            "label": "Reopen in Container",
            "description": "Dev Containers",
            "command": "remote-containers.reopenInContainer"
        }));
    }
    if ctx.has_compose_devcontainer {
        items.push(json!({
            "label": "Open Compose Service...",
            "description": "Dev Containers",
            "command": "remote-containers.openCompose"
        }));
    }
    if ctx.has_devcontainer || ctx.is_in_devcontainer {
        items.push(json!({
            "label": "Rebuild Container",
            "description": "Dev Containers",
            "command": "remote-containers.rebuildContainer"
        }));
        items.push(json!({
            "label": "Rebuild Container Without Cache",
            "description": "Dev Containers (--no-cache)",
            "command": "remote-containers.rebuildContainerWithoutCache"
        }));
    }
    items.push(json!({
        "label": "Attach to Running Container...",
        "description": "Dev Containers",
        "command": "remote-containers.attachToRunningContainer"
    }));
    items.push(json!({
        "label": "Connect to Tunnel...",
        "description": "rustcode-server --listen (TCP / TLS)",
        "command": "workbench.action.remote.connectToTunnel"
    }));
    if let Some(label) = &ctx.remote_label {
        items.push(json!({
            "label": "Install Local VSIX in Remote...",
            "description": label,
            "command": "remote.extensions.installRemote"
        }));
        items.push(json!({
            "label": "Close Remote Connection",
            "description": label,
            "command": "workbench.action.remote.close"
        }));
    }
    items
}

/// Host picker items from `~/.ssh/config` aliases, plus a free-form entry.
pub fn ssh_host_items(hosts: &[String]) -> Vec<Value> {
    let mut items: Vec<Value> = hosts
        .iter()
        .map(|h| json!({"label": h, "description": "~/.ssh/config", "host": h}))
        .collect();
    items.push(json!({
        "label": "+ Add New SSH Host...",
        "description": "user@host[:port]",
        "kind": "input"
    }));
    items
}

/// WSL distribution picker items from `wsl.exe --list --verbose`.
pub fn wsl_distro_items(distros: &[WslDistro]) -> Vec<Value> {
    distros
        .iter()
        .filter(|d| !d.is_internal())
        .map(|d| {
            let mut desc = format!("WSL{} · {}", d.version, d.state.as_label());
            if d.is_default {
                desc.push_str(" (Default)");
            }
            json!({
                "label": d.name,
                "description": desc,
                "distro": d.name,
                "isDefault": d.is_default,
                "version": d.version,
                "state": d.state.as_label(),
            })
        })
        .collect()
}

/// Container picker items.
pub fn container_items(names: &[String]) -> Vec<Value> {
    names
        .iter()
        .map(|n| json!({"label": n, "description": "running container", "container": n}))
        .collect()
}

/// Discover `dockerComposeFile` Dev Container targets under `folder`.
pub fn discover_compose_targets(folder: &Path) -> Vec<ComposeTargetEntry> {
    let mut out = Vec::new();
    for cfg_path in rustcode_remote::discover_configs(folder) {
        let Ok(cfg) = rustcode_remote::DevContainerConfig::load(&cfg_path) else {
            continue;
        };
        if cfg.docker_compose_file.is_some() {
            if let Some(service) = cfg.service.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let name = cfg.name.unwrap_or_else(|| service.to_string());
                out.push(ComposeTargetEntry {
                    name,
                    folder: folder.to_path_buf(),
                    config_file: cfg_path,
                    service: service.to_string(),
                });
            }
        }
    }
    out
}

/// Concrete host aliases from the user's OpenSSH config.
pub fn configured_ssh_hosts() -> Vec<String> {
    rustcode_remote::SshConfig::load_default().host_aliases()
}

/// Installed WSL distributions discovered synchronously via `wsl.exe --list --verbose`.
pub fn configured_wsl_distros() -> Result<Vec<WslDistro>, String> {
    rustcode_remote::discover_distros_sync()
}

/// Whether `folder` has a `devcontainer.json`.
pub fn has_devcontainer(folder: &Path) -> bool {
    !rustcode_remote::discover_configs(folder).is_empty()
}

/// Names of running containers (`docker ps` or configured Podman path).
pub fn list_running_containers() -> Result<Vec<String>, String> {
    list_running_containers_with_runtime(None)
}

/// Names of running containers using `docker_path` (`docker` / `podman` / `$RUSTCODE_DOCKER_BIN`).
pub fn list_running_containers_with_runtime(
    docker_path: Option<&str>,
) -> Result<Vec<String>, String> {
    let docker = docker_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("RUSTCODE_DOCKER_BIN")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "docker".to_string());
    let mut cmd = std::process::Command::new(&docker);
    cmd.args(["ps", "--format", "{{.Names}}"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("Could not run '{docker} ps': {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// Parse a typed SSH destination: `user@host`, `host:2222`, or `ssh user@host -p 2222`.
/// Returns `[user@]host[:port]`.
pub fn parse_ssh_destination(text: &str) -> Option<String> {
    let mut words = text.split_whitespace().peekable();
    if words.peek() == Some(&"ssh") {
        words.next();
    }
    let mut dest: Option<String> = None;
    let mut port: Option<u16> = None;
    while let Some(word) = words.next() {
        match word {
            "-p" => port = words.next().and_then(|p| p.parse().ok()),
            w if w.starts_with('-') => {
                if matches!(w, "-i" | "-l" | "-F" | "-o" | "-J") {
                    words.next();
                }
            }
            w => {
                if dest.is_none() {
                    dest = Some(w.to_string());
                }
            }
        }
    }
    let dest = dest?;
    if dest.contains(['/', ' ']) || dest.ends_with('@') || dest.starts_with('@') {
        return None;
    }
    Some(match port {
        Some(p) if !dest.contains(':') => format!("{dest}:{p}"),
        _ => dest,
    })
}

/// Parse a tunnel target `host:port` (host defaults to 127.0.0.1 for a bare port).
pub fn parse_tunnel_target(text: &str) -> Option<(String, u16)> {
    let text = text.trim();
    let text = text
        .strip_prefix("tls://")
        .or_else(|| text.strip_prefix("tcp://"))
        .unwrap_or(text);
    if let Ok(port) = text.parse::<u16>() {
        return Some(("127.0.0.1".to_string(), port));
    }
    let (host, port) = text.rsplit_once(':')?;
    let port = port.parse::<u16>().ok()?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    (!host.is_empty()).then(|| (host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_remote::{HostKeyChallenge, WslDistroState};

    #[test]
    fn menu_items_reflect_state_including_wsl_and_rebuild() {
        let local = remote_menu_items(None, false);
        let cmds: Vec<&str> = local.iter().filter_map(|i| i["command"].as_str()).collect();
        assert!(cmds.contains(&"remote-wsl.connect"));
        assert!(cmds.contains(&"remote-wsl.connectUsingDistro"));
        assert!(cmds.contains(&"remote-ssh.connectToHost"));
        assert!(cmds.contains(&"remote-containers.attachToRunningContainer"));
        assert!(cmds.contains(&"workbench.action.remote.connectToTunnel"));
        assert!(!cmds.contains(&"remote-containers.rebuildContainer"));

        let remote = remote_menu_items(Some("SSH: box"), true);
        let cmds: Vec<&str> = remote.iter().filter_map(|i| i["command"].as_str()).collect();
        assert!(cmds.contains(&"remote-containers.reopenInContainer"));
        assert!(cmds.contains(&"remote-containers.rebuildContainer"));
        assert!(cmds.contains(&"remote-containers.rebuildContainerWithoutCache"));
        assert!(cmds.contains(&"remote.extensions.installRemote"));
        assert_eq!(cmds.last(), Some(&"workbench.action.remote.close"));
        assert_eq!(
            remote_command_title("remote-ssh.connectToHost"),
            Some("Remote-SSH: Connect to Host...")
        );
        assert_eq!(
            remote_command_title("remote-wsl.connect"),
            Some("WSL: Connect to WSL")
        );
        assert_eq!(remote_command_title("nope"), None);
    }

    #[test]
    fn wsl_picker_and_ssh_prompt_views() {
        let distros = vec![
            WslDistro {
                name: "Ubuntu-22.04".into(),
                state: WslDistroState::Running,
                version: 2,
                is_default: true,
            },
            WslDistro {
                name: "docker-desktop".into(),
                state: WslDistroState::Running,
                version: 2,
                is_default: false,
            },
        ];
        let items = wsl_distro_items(&distros);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["distro"], "Ubuntu-22.04");
        assert!(items[0]["description"]
            .as_str()
            .unwrap()
            .contains("Default"));

        let view = ssh_auth_prompt_view(&SshAuthPrompt {
            kind: SshAuthPromptKind::HostKeyVerification(HostKeyChallenge {
                host: "prod".into(),
                address: Some("10.0.0.2".into()),
                key_type: "ED25519".into(),
                fingerprint: "SHA256:abc".into(),
                raw_prompt: String::new(),
            }),
            message: String::new(),
            echo: true,
        });
        assert!(view.is_host_key);
        assert_eq!(view.choices, vec!["Yes", "No", "Cancel"]);
        assert_eq!(view.fingerprint.as_deref(), Some("SHA256:abc"));
    }

    #[test]
    fn ssh_destination_parsing() {
        assert_eq!(parse_ssh_destination("me@box").as_deref(), Some("me@box"));
        assert_eq!(
            parse_ssh_destination("ssh me@box -p 2222").as_deref(),
            Some("me@box:2222")
        );
        assert_eq!(
            parse_ssh_destination("ssh -i ~/.ssh/k me@box").as_deref(),
            Some("me@box")
        );
        assert_eq!(parse_ssh_destination("box:22").as_deref(), Some("box:22"));
        assert_eq!(parse_ssh_destination(""), None);
        assert_eq!(parse_ssh_destination("me@"), None);
        let items = ssh_host_items(&["a".into()]);
        assert_eq!(items[0]["host"], "a");
        assert_eq!(items.last().unwrap()["kind"], "input");
    }

    #[test]
    fn tunnel_target_parsing_and_authorities() {
        assert_eq!(parse_tunnel_target("8123"), Some(("127.0.0.1".into(), 8123)));
        assert_eq!(
            parse_tunnel_target("devbox:9000"),
            Some(("devbox".into(), 9000))
        );
        assert_eq!(
            parse_tunnel_target("tls://devbox:8443"),
            Some(("devbox".into(), 8443))
        );
        assert_eq!(
            parse_tunnel_target("[::1]:9000"),
            Some(("::1".into(), 9000))
        );
        assert_eq!(parse_tunnel_target("devbox"), None);
        assert_eq!(
            RemoteRequest::ConnectSsh {
                host: "me@box".into()
            }
            .authority()
            .as_deref(),
            Some("ssh-remote+me@box")
        );
        assert_eq!(
            RemoteRequest::ConnectWsl {
                distro: Some("Ubuntu".into())
            }
            .authority()
            .as_deref(),
            Some("wsl+Ubuntu")
        );
        assert_eq!(
            RemoteRequest::ConnectTunnel {
                host: "h".into(),
                port: 1
            }
            .authority()
            .as_deref(),
            Some("tcp+h:1")
        );
        assert_eq!(
            RemoteRequest::ConnectTlsTunnel {
                host: "h".into(),
                port: 8443,
                pinned_sha256: None
            }
            .authority()
            .as_deref(),
            Some("tls+h:8443")
        );
        let attached = RemoteRequest::AttachContainer {
            container: "web".into(),
        }
        .authority()
        .unwrap();
        let parsed = rustcode_remote::RemoteAuthority::parse(&attached).unwrap();
        assert_eq!(
            parsed,
            rustcode_remote::RemoteAuthority::AttachedContainer {
                container: "web".into()
            }
        );
        assert_eq!(container_items(&["db".into()])[0]["container"], "db");
    }
}
