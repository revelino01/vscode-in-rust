//! High-level "open a remote" flow used by the app/workbench: resolve the
//! authority to a transport (SSH, Dev Container, attached container, TCP,
//! local loopback), install `rustcode-server` when needed, and handshake.

use crate::authority::RemoteAuthority;
use crate::client::RemoteClient;
use crate::devcontainer::{DevContainerManager, RunningDevContainer, DEFAULT_CONTAINER_SERVER_PATH};
use crate::protocol::{RemoteError, SERVER_VERSION};
use crate::ssh::{self, SshTarget, DEFAULT_REMOTE_INSTALL_DIR};
use crate::transport::{local_server_spec, locate_server_binary, open_transport, TransportSpec};
use std::path::PathBuf;
use std::sync::Arc;

/// User-facing remote settings (`remote.SSH.*`, `dev.containers.*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSettings {
    /// `remote.SSH.serverPath`: explicit server path on SSH hosts.
    pub ssh_server_path: Option<String>,
    /// `remote.SSH.serverInstallPath`: install dir used for auto-install.
    pub ssh_install_dir: String,
    /// `remote.SSH.autoInstallServer`: upload the local server build when missing/outdated.
    pub auto_install: bool,
    /// Extra `ssh -o` options.
    pub ssh_options: Vec<String>,
    /// `remote.SSH.configFile`.
    pub ssh_config_file: Option<PathBuf>,
    /// In-container server path.
    pub container_server_path: String,
    /// Local `rustcode-server` binary (auto-detected when `None`).
    pub local_server_binary: Option<PathBuf>,
    /// Connection token for `tcp+` authorities.
    pub connection_token: Option<String>,
}

impl Default for RemoteSettings {
    fn default() -> Self {
        Self {
            ssh_server_path: None,
            ssh_install_dir: DEFAULT_REMOTE_INSTALL_DIR.to_string(),
            auto_install: true,
            ssh_options: Vec::new(),
            ssh_config_file: None,
            container_server_path: DEFAULT_CONTAINER_SERVER_PATH.to_string(),
            local_server_binary: None,
            connection_token: None,
        }
    }
}

impl RemoteSettings {
    fn local_binary(&self) -> Option<PathBuf> {
        self.local_server_binary.clone().or_else(locate_server_binary)
    }
}

/// An established remote connection.
#[derive(Debug, Clone)]
pub struct RemoteConnection {
    pub authority: RemoteAuthority,
    pub client: Arc<RemoteClient>,
    pub dev_container: Option<RunningDevContainer>,
    /// Folder to open by default (dev container workspace folder, remote home, ...).
    pub default_folder: Option<String>,
}

impl RemoteConnection {
    pub fn label(&self) -> String {
        self.authority.label()
    }
}

/// Connection lifecycle state shown by the status bar remote indicator.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RemoteConnectionState {
    #[default]
    Local,
    Connecting { label: String },
    Connected { label: String, server_version: String },
    Disconnected { label: String, reason: String },
}

impl RemoteConnectionState {
    /// Text for the bottom-left remote indicator (`$(remote)` codicon + label).
    pub fn indicator_text(&self) -> String {
        match self {
            Self::Local => "$(remote)".to_string(),
            Self::Connecting { label } => format!("$(sync~spin) Opening Remote: {label}"),
            Self::Connected { label, .. } => format!("$(remote) {label}"),
            Self::Disconnected { label, .. } => format!("$(warning) Disconnected: {label}"),
        }
    }

    pub fn tooltip(&self) -> String {
        match self {
            Self::Local => "Open a Remote Window".to_string(),
            Self::Connecting { label } => format!("Connecting to {label}..."),
            Self::Connected {
                label,
                server_version,
            } => format!("{label} (rustcode-server {server_version})"),
            Self::Disconnected { label, reason } => format!("{label}: {reason}"),
        }
    }

    pub fn is_remote(&self) -> bool {
        !matches!(self, Self::Local)
    }
}

async fn ensure_ssh_server(target: &SshTarget, settings: &RemoteSettings) -> Result<String, RemoteError> {
    if let Some(path) = &settings.ssh_server_path {
        return Ok(path.clone());
    }
    let server_path = ssh::remote_server_path(&settings.ssh_install_dir);
    if !settings.auto_install {
        return Ok(server_path);
    }
    let installed = ssh::installed_server_version(target, &server_path).await;
    let up_to_date = installed
        .as_deref()
        .map(|v| v.contains(SERVER_VERSION))
        .unwrap_or(false);
    if !up_to_date {
        let local = settings.local_binary().ok_or_else(|| {
            RemoteError::new(
                RemoteError::UNAVAILABLE,
                "rustcode-server is not installed on the remote host and no local build was found to upload",
            )
        })?;
        ssh::install_server(target, &local, &settings.ssh_install_dir).await?;
    }
    Ok(server_path)
}

/// Open a remote connection for `authority`.
pub async fn connect(
    authority: &RemoteAuthority,
    settings: &RemoteSettings,
) -> Result<RemoteConnection, RemoteError> {
    let mut dev_container = None;
    let spec: TransportSpec = match authority {
        RemoteAuthority::SshRemote { .. } => {
            let mut target = SshTarget::from_authority(authority)
                .ok_or_else(|| RemoteError::internal("not an ssh authority"))?;
            target.options = settings.ssh_options.clone();
            target.config_file = settings.ssh_config_file.clone();
            let server_path = ensure_ssh_server(&target, settings).await?;
            target.transport(&ssh::remote_server_command(&server_path, &[]))
        }
        RemoteAuthority::DevContainer {
            local_folder,
            config_file,
        } => {
            let manager = DevContainerManager::default();
            let running = manager.up(local_folder, config_file.as_deref()).await?;
            let local = settings.local_binary().ok_or_else(|| {
                RemoteError::new(RemoteError::UNAVAILABLE, "no local rustcode-server build found to install")
            })?;
            manager
                .install_server(&running.container_id, &local, &settings.container_server_path)
                .await?;
            let spec = manager.transport(&running, &settings.container_server_path);
            dev_container = Some(running);
            spec
        }
        RemoteAuthority::AttachedContainer { container } => {
            let manager = DevContainerManager::default();
            let local = settings.local_binary().ok_or_else(|| {
                RemoteError::new(RemoteError::UNAVAILABLE, "no local rustcode-server build found to install")
            })?;
            manager
                .install_server(container, &local, &settings.container_server_path)
                .await?;
            manager.attached_transport(container, &settings.container_server_path)
        }
        RemoteAuthority::Tcp { host, port } => TransportSpec::Tcp {
            host: host.clone(),
            port: *port,
            connection_token: settings.connection_token.clone(),
        },
        RemoteAuthority::LocalServer => {
            let local = settings.local_binary().ok_or_else(|| {
                RemoteError::new(RemoteError::UNAVAILABLE, "rustcode-server binary not found (set RUSTCODE_SERVER_BIN)")
            })?;
            local_server_spec(&local, &[])
        }
    };
    let transport = open_transport(&spec).await?;
    let client = Arc::new(RemoteClient::connect_transport(transport).await?);
    if let Some(running) = &dev_container {
        DevContainerManager::default().post_attach(running).await?;
    }
    let default_folder = dev_container
        .as_ref()
        .map(|d| d.plan.workspace_folder.clone())
        .or_else(|| client.info().home_dir.clone());
    Ok(RemoteConnection {
        authority: authority.clone(),
        client,
        dev_container,
        default_folder,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indicator_text_tracks_state() {
        assert_eq!(RemoteConnectionState::Local.indicator_text(), "$(remote)");
        assert!(!RemoteConnectionState::Local.is_remote());
        let c = RemoteConnectionState::Connected {
            label: "SSH: box".into(),
            server_version: "0.1.0".into(),
        };
        assert_eq!(c.indicator_text(), "$(remote) SSH: box");
        assert!(c.tooltip().contains("0.1.0"));
        let d = RemoteConnectionState::Disconnected {
            label: "SSH: box".into(),
            reason: "timeout".into(),
        };
        assert!(d.indicator_text().starts_with("$(warning)"));
    }

    #[tokio::test]
    async fn tcp_connect_to_closed_port_fails_cleanly() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let err = connect(
            &RemoteAuthority::Tcp {
                host: "127.0.0.1".into(),
                port,
            },
            &RemoteSettings::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, RemoteError::UNAVAILABLE);
    }
}
