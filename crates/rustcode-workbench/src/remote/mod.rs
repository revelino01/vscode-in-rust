//! Remote development commands and pickers (Phase 11 M1).
//!
//! The workbench only *requests* remote operations; the app runtime owns the tunnel
//! (`rustcode-app::remote`) and drains [`RemoteRequest`]s from the window each tick so
//! long-running connects (SSH handshakes, dev container builds) never block the UI.

pub mod views;
pub use views::{ForwardedPort, PortsView, RemoteExplorerView, RemoteViewAction};

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// A remote operation requested from the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteRequest {
    /// `ssh-remote+<host>` where host is `[user@]host[:port]` or an `~/.ssh/config` alias.
    ConnectSsh { host: String },
    /// Build/start the dev container for a local folder and reopen it inside.
    ReopenInContainer { folder: PathBuf },
    /// Attach to an already running container by name.
    AttachContainer { container: String },
    /// Connect to `rustcode-server --listen` at host:port.
    ConnectTunnel { host: String, port: u16 },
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
            Self::ReopenInContainer { .. } => None,
            Self::AttachContainer { container } => Some(format!(
                "attached-container+{}",
                hex(json!({ "containerName": format!("/{container}") }).to_string().as_bytes())
            )),
            Self::ConnectTunnel { host, port } => Some(format!("tcp+{host}:{port}")),
            Self::Close | Self::ForwardPort { .. } | Self::StopForwarding { .. } => None,
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Remote commands and their Command Palette titles.
pub const REMOTE_COMMANDS: &[(&str, &str)] = &[
    ("workbench.action.remote.showMenu", "Remote: Show Remote Menu"),
    ("remote-ssh.connectToHost", "Remote-SSH: Connect to Host..."),
    ("remote-containers.reopenInContainer", "Dev Containers: Reopen in Container"),
    (
        "remote-containers.attachToRunningContainer",
        "Dev Containers: Attach to Running Container...",
    ),
    ("workbench.action.remote.connectToTunnel", "Remote: Connect to Tunnel..."),
    ("workbench.action.remote.close", "Remote: Close Remote Connection"),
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
    let mut items = vec![
        json!({"label": "Connect to Host...", "description": "Remote-SSH", "command": "remote-ssh.connectToHost"}),
    ];
    if has_devcontainer {
        items.push(json!({"label": "Reopen in Container", "description": "Dev Containers", "command": "remote-containers.reopenInContainer"}));
    }
    items.push(json!({"label": "Attach to Running Container...", "description": "Dev Containers", "command": "remote-containers.attachToRunningContainer"}));
    items.push(json!({"label": "Connect to Tunnel...", "description": "rustcode-server --listen", "command": "workbench.action.remote.connectToTunnel"}));
    if let Some(label) = remote_label {
        items.push(json!({"label": "Close Remote Connection", "description": label, "command": "workbench.action.remote.close"}));
    }
    items
}

/// Host picker items from `~/.ssh/config` aliases, plus a free-form entry.
pub fn ssh_host_items(hosts: &[String]) -> Vec<Value> {
    let mut items: Vec<Value> = hosts
        .iter()
        .map(|h| json!({"label": h, "description": "~/.ssh/config", "host": h}))
        .collect();
    items.push(json!({"label": "+ Add New SSH Host...", "description": "user@host[:port]", "kind": "input"}));
    items
}

/// Container picker items.
pub fn container_items(names: &[String]) -> Vec<Value> {
    names
        .iter()
        .map(|n| json!({"label": n, "description": "running container", "container": n}))
        .collect()
}

/// Concrete host aliases from the user's OpenSSH config.
pub fn configured_ssh_hosts() -> Vec<String> {
    rustcode_remote::SshConfig::load_default().host_aliases()
}

/// Whether `folder` has a `devcontainer.json`.
pub fn has_devcontainer(folder: &Path) -> bool {
    !rustcode_remote::discover_configs(folder).is_empty()
}

/// Names of running containers (`docker ps`).
pub fn list_running_containers() -> Result<Vec<String>, String> {
    let docker = std::env::var("RUSTCODE_DOCKER_BIN")
        .ok()
        .filter(|s| !s.is_empty())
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
                // Flags with a value we do not map (e.g. -i key) consume the next word.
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

    #[test]
    fn menu_items_reflect_state() {
        let local = remote_menu_items(None, false);
        let cmds: Vec<&str> = local.iter().filter_map(|i| i["command"].as_str()).collect();
        assert_eq!(
            cmds,
            vec![
                "remote-ssh.connectToHost",
                "remote-containers.attachToRunningContainer",
                "workbench.action.remote.connectToTunnel"
            ]
        );
        let remote = remote_menu_items(Some("SSH: box"), true);
        let cmds: Vec<&str> = remote.iter().filter_map(|i| i["command"].as_str()).collect();
        assert!(cmds.contains(&"remote-containers.reopenInContainer"));
        assert_eq!(cmds.last(), Some(&"workbench.action.remote.close"));
        assert_eq!(remote_command_title("remote-ssh.connectToHost"), Some("Remote-SSH: Connect to Host..."));
        assert_eq!(remote_command_title("nope"), None);
    }

    #[test]
    fn ssh_destination_parsing() {
        assert_eq!(parse_ssh_destination("me@box").as_deref(), Some("me@box"));
        assert_eq!(parse_ssh_destination("ssh me@box -p 2222").as_deref(), Some("me@box:2222"));
        assert_eq!(parse_ssh_destination("ssh -i ~/.ssh/k me@box").as_deref(), Some("me@box"));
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
        assert_eq!(parse_tunnel_target("devbox:9000"), Some(("devbox".into(), 9000)));
        assert_eq!(parse_tunnel_target("[::1]:9000"), Some(("::1".into(), 9000)));
        assert_eq!(parse_tunnel_target("devbox"), None);
        assert_eq!(
            RemoteRequest::ConnectSsh { host: "me@box".into() }.authority().as_deref(),
            Some("ssh-remote+me@box")
        );
        assert_eq!(
            RemoteRequest::ConnectTunnel { host: "h".into(), port: 1 }.authority().as_deref(),
            Some("tcp+h:1")
        );
        let attached = RemoteRequest::AttachContainer { container: "web".into() }
            .authority()
            .unwrap();
        let parsed = rustcode_remote::RemoteAuthority::parse(&attached).unwrap();
        assert_eq!(
            parsed,
            rustcode_remote::RemoteAuthority::AttachedContainer { container: "web".into() }
        );
        assert_eq!(container_items(&["db".into()])[0]["container"], "db");
    }
}
