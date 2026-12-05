//! High-level "open a remote" flow used by the app/workbench: resolve the
//! authority to a transport (SSH, WSL, Dev Container, attached container, TCP, TLS,
//! local loopback), install `rustcode-server` when needed, attach interactive SSH
//! askpass brokers, and handshake.

#![forbid(unsafe_code)]

use crate::authority::RemoteAuthority;
use crate::client::RemoteClient;
use crate::devcontainer::{
    DevContainerManager, DotfilesConfig, PodmanOptions, PortAttributes, RebuildOptions,
    RunningDevContainer, DEFAULT_CONTAINER_SERVER_PATH,
};
use crate::protocol::{RemoteError, SERVER_VERSION};
use crate::ssh::{
    self, ControlMasterConfig, RemoteOs, ServerReleaseSpec, SshAskpassBroker, SshAuthPrompter,
    SshTarget, DEFAULT_REMOTE_INSTALL_DIR,
};
use crate::tls::TlsClientConfig;
use crate::transport::{local_server_spec, locate_server_binary, open_transport, TransportSpec};
use crate::wsl::WslTransport;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// User-facing remote settings (`remote.SSH.*`, `remote.WSL.*`, `remote.containers.*`,
/// `dev.containers.*`, `dotfiles.*`, `remote.tunnel.*`, `remote.extensionKind`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSettings {
    /// `remote.SSH.serverPath`: explicit server path on SSH hosts.
    pub ssh_server_path: Option<String>,
    /// `remote.SSH.serverInstallPath`: install dir used for auto-install.
    pub ssh_install_dir: String,
    /// `remote.SSH.autoInstallServer`: upload/download the server build when missing/outdated.
    pub auto_install: bool,
    /// Extra `ssh -o` options.
    pub ssh_options: Vec<String>,
    /// `remote.SSH.configFile`.
    pub ssh_config_file: Option<PathBuf>,
    /// `remote.SSH.connectTimeout` (seconds).
    pub ssh_connect_timeout_secs: u32,
    /// `remote.SSH.useControlMaster` (Unix OpenSSH multiplexing; cleanly skipped on Windows).
    pub ssh_use_control_master: bool,
    /// `remote.SSH.controlPersist` (e.g. `"10m"`).
    pub ssh_control_persist: String,
    /// Optional base URL for cross-OS/cross-arch prebuilt `rustcode-server` release downloads.
    pub ssh_release_base_url: Option<String>,
    /// Optional commit / version tag used for `~/.rustcode-server/bin/<commit>/`.
    pub ssh_server_commit: Option<String>,
    /// Optional expected SHA-256 checksum for remote release downloads.
    pub ssh_release_sha256: Option<String>,
    /// `remote.WSL.serverPath`: explicit server path inside WSL distributions.
    pub wsl_server_path: Option<String>,
    /// Optional Linux user passed to `wsl.exe -u`.
    pub wsl_user: Option<String>,
    /// `remote.containers.dockerPath` / `dev.containers.dockerPath` (e.g. `"docker"` or `"podman"`).
    pub docker_path: Option<String>,
    /// Rootless Podman options (`--userns=keep-id`, SELinux relabeling).
    pub podman_options: PodmanOptions,
    /// Optional `dotfiles.*` configuration cloned into newly created Dev Containers.
    pub dotfiles: Option<DotfilesConfig>,
    /// In-container server path.
    pub container_server_path: String,
    /// Local `rustcode-server` binary (auto-detected when `None`).
    pub local_server_binary: Option<PathBuf>,
    /// Connection token for `tcp+` / `tls+` authorities.
    pub connection_token: Option<String>,
    /// Optional TLS verification config (`tls+` always enables TLS; `tcp+` uses TLS when set).
    pub tls: Option<TlsClientConfig>,
    /// `remote.extensionKind` placement overrides (`id` -> `["ui"]` / `["workspace"]`).
    pub extension_kind_overrides: BTreeMap<String, Vec<String>>,
    /// Global user `remote.portsAttributes`.
    pub ports_attributes: BTreeMap<String, PortAttributes>,
    /// Global user `remote.otherPortsAttributes`.
    pub other_ports_attributes: Option<PortAttributes>,
}

impl Default for RemoteSettings {
    fn default() -> Self {
        Self {
            ssh_server_path: None,
            ssh_install_dir: DEFAULT_REMOTE_INSTALL_DIR.to_string(),
            auto_install: true,
            ssh_options: Vec::new(),
            ssh_config_file: None,
            ssh_connect_timeout_secs: 15,
            ssh_use_control_master: false,
            ssh_control_persist: "10m".to_string(),
            ssh_release_base_url: None,
            ssh_server_commit: None,
            ssh_release_sha256: None,
            wsl_server_path: None,
            wsl_user: None,
            docker_path: None,
            podman_options: PodmanOptions::default(),
            dotfiles: None,
            container_server_path: DEFAULT_CONTAINER_SERVER_PATH.to_string(),
            local_server_binary: None,
            connection_token: None,
            tls: None,
            extension_kind_overrides: BTreeMap::new(),
            ports_attributes: BTreeMap::new(),
            other_ports_attributes: None,
        }
    }
}

impl RemoteSettings {
    fn local_binary(&self) -> Option<PathBuf> {
        self.local_server_binary
            .clone()
            .or_else(locate_server_binary)
    }

    /// Build a [`DevContainerManager`] configured with `docker_path`, `podman_options`, and `dotfiles`.
    pub fn devcontainer_manager(&self) -> DevContainerManager {
        let mut manager = DevContainerManager::default()
            .with_podman_options(self.podman_options.clone())
            .with_dotfiles(self.dotfiles.clone());
        if let Some(path) = self.docker_path.as_deref().filter(|s| !s.trim().is_empty()) {
            manager = manager.with_docker_path(path);
        }
        manager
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

struct AskpassGuard {
    _broker: SshAskpassBroker,
    wrapper_dir: PathBuf,
}

impl Drop for AskpassGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.wrapper_dir);
    }
}

async fn ensure_ssh_server(
    target: &SshTarget,
    settings: &RemoteSettings,
) -> Result<(String, RemoteOs), RemoteError> {
    if let Some(path) = &settings.ssh_server_path {
        // Explicit serverPath is invoked directly (`<path> --stdio`) across POSIX, Windows
        // OpenSSH, and test stand-ins such as `fake-ssh`.
        return Ok((path.clone(), RemoteOs::Linux));
    }
    if !settings.auto_install {
        return Ok((
            ssh::remote_server_path(&settings.ssh_install_dir),
            RemoteOs::Linux,
        ));
    }

    // When a release URL or commit id is configured, use full cross-OS/cross-arch + Windows
    // OpenSSH probing and commit-scoped `~/.rustcode-server/bin/<commit>/` bootstrap.
    if settings.ssh_release_base_url.is_some() || settings.ssh_server_commit.is_some() {
        let platform = ssh::probe_remote_platform_full(target).await?;
        let commit = settings
            .ssh_server_commit
            .clone()
            .unwrap_or_else(|| SERVER_VERSION.to_string());
        let server_path = ssh::commit_server_path(&settings.ssh_install_dir, &commit, platform.os)?;
        let installed =
            ssh::installed_server_version_for_os(target, &server_path, platform.os).await;
        let up_to_date = installed
            .as_deref()
            .is_some_and(|v| v.contains(SERVER_VERSION));
        if !up_to_date {
            let base_url = settings
                .ssh_release_base_url
                .clone()
                .unwrap_or_else(|| ssh::DEFAULT_SERVER_RELEASE_BASE_URL.to_string());
            let spec = ServerReleaseSpec {
                base_url,
                version: SERVER_VERSION.to_string(),
                commit,
                platform,
                expected_sha256: settings.ssh_release_sha256.clone(),
            };
            let local = settings.local_binary();
            ssh::install_server_release(target, &settings.ssh_install_dir, &spec, local.as_deref())
                .await?;
        }
        return Ok((server_path, platform.os));
    }

    let server_path = ssh::remote_server_path(&settings.ssh_install_dir);
    let installed = ssh::installed_server_version(target, &server_path).await;
    let up_to_date = installed
        .as_deref()
        .is_some_and(|v| v.contains(SERVER_VERSION));
    if !up_to_date {
        let local = settings.local_binary().ok_or_else(|| {
            RemoteError::new(
                RemoteError::UNAVAILABLE,
                "rustcode-server is not installed on the remote host and no local build was found to upload",
            )
        })?;
        ssh::install_server(target, &local, &settings.ssh_install_dir).await?;
    }
    Ok((server_path, RemoteOs::Linux))
}

/// Open a remote connection for `authority` (non-interactive SSH `BatchMode=yes` by default).
pub async fn connect(
    authority: &RemoteAuthority,
    settings: &RemoteSettings,
) -> Result<RemoteConnection, RemoteError> {
    connect_with_prompter(authority, settings, None).await
}

/// Open a remote connection for `authority`, optionally attaching an interactive
/// [`SshAuthPrompter`] (password, 2FA/keyboard-interactive, key passphrase, host-key prompt)
/// via a CSPRNG-authenticated loopback `SSH_ASKPASS` broker (`SSH_ASKPASS_REQUIRE=force`).
pub async fn connect_with_prompter(
    authority: &RemoteAuthority,
    settings: &RemoteSettings,
    prompter: Option<Arc<dyn SshAuthPrompter>>,
) -> Result<RemoteConnection, RemoteError> {
    let mut dev_container = None;
    let mut askpass_guard: Option<AskpassGuard> = None;

    let spec: TransportSpec = match authority {
        RemoteAuthority::SshRemote { .. } => {
            let mut target = SshTarget::from_authority(authority)
                .ok_or_else(|| RemoteError::internal("not an ssh authority"))?;
            target.options = settings.ssh_options.clone();
            target.config_file = settings.ssh_config_file.clone();
            target.connect_timeout_secs = settings.ssh_connect_timeout_secs;
            if settings.ssh_use_control_master {
                target.control_master = Some(ControlMasterConfig {
                    enabled: true,
                    persist: settings.ssh_control_persist.clone(),
                    socket_dir: None,
                });
            }
            if let Some(prompter) = prompter {
                let server_bin = settings.local_binary().ok_or_else(|| {
                    RemoteError::new(
                        RemoteError::UNAVAILABLE,
                        "interactive SSH authentication requires rustcode-server binary for SSH_ASKPASS",
                    )
                })?;
                let broker = SshAskpassBroker::start(prompter).await?;
                let mut nonce = [0u8; 8];
                let _ = getrandom::getrandom(&mut nonce);
                let wrapper_dir = std::env::temp_dir().join(format!(
                    "rustcode-askpass-{}",
                    crate::authority::hex_encode(&nonce)
                ));
                let wrapper_path = ssh::write_askpass_wrapper(&wrapper_dir, &server_bin)?;
                target.enable_interactive_askpass(broker.env_vars(&wrapper_path));
                askpass_guard = Some(AskpassGuard {
                    _broker: broker,
                    wrapper_dir,
                });
            }
            let (server_path, remote_os) = ensure_ssh_server(&target, settings).await?;
            target.transport(&ssh::remote_server_command_for_os(
                &server_path,
                remote_os,
                &[],
            ))
        }
        RemoteAuthority::Wsl { distro } => {
            let mut wsl = WslTransport::new(distro.clone())?;
            if let Some(path) = &settings.wsl_server_path {
                wsl = wsl.with_server_path(path.clone());
            }
            wsl = wsl.with_user(settings.wsl_user.clone())?;
            TransportSpec::Wsl(wsl)
        }
        RemoteAuthority::DevContainer {
            local_folder,
            config_file,
        } => {
            let manager = settings.devcontainer_manager();
            let running = manager.up(local_folder, config_file.as_deref()).await?;
            let local = settings.local_binary().ok_or_else(|| {
                RemoteError::new(
                    RemoteError::UNAVAILABLE,
                    "no local rustcode-server build found to install",
                )
            })?;
            manager
                .install_server(
                    &running.container_id,
                    &local,
                    &settings.container_server_path,
                )
                .await?;
            let spec = manager.transport(&running, &settings.container_server_path);
            dev_container = Some(running);
            spec
        }
        RemoteAuthority::AttachedContainer { container } => {
            let manager = settings.devcontainer_manager();
            let local = settings.local_binary().ok_or_else(|| {
                RemoteError::new(
                    RemoteError::UNAVAILABLE,
                    "no local rustcode-server build found to install",
                )
            })?;
            manager
                .install_server(container, &local, &settings.container_server_path)
                .await?;
            manager.attached_transport(container, &settings.container_server_path)
        }
        RemoteAuthority::Tcp { host, port } => {
            if let Some(tls) = &settings.tls {
                TransportSpec::Tls {
                    host: host.clone(),
                    port: *port,
                    connection_token: settings.connection_token.clone(),
                    tls: tls.clone(),
                }
            } else {
                TransportSpec::Tcp {
                    host: host.clone(),
                    port: *port,
                    connection_token: settings.connection_token.clone(),
                }
            }
        }
        RemoteAuthority::Tls { host, port } => TransportSpec::Tls {
            host: host.clone(),
            port: *port,
            connection_token: settings.connection_token.clone(),
            tls: settings.tls.clone().unwrap_or_default(),
        },
        RemoteAuthority::LocalServer => {
            let local = settings.local_binary().ok_or_else(|| {
                RemoteError::new(
                    RemoteError::UNAVAILABLE,
                    "rustcode-server binary not found (set RUSTCODE_SERVER_BIN)",
                )
            })?;
            local_server_spec(&local, &[])
        }
    };
    let mut transport = open_transport(&spec).await?;
    if let Some(guard) = askpass_guard {
        transport.attach_guard(guard);
    }
    let client = Arc::new(RemoteClient::connect_transport(transport).await?);
    if let Some(running) = &dev_container {
        settings
            .devcontainer_manager()
            .post_attach(running)
            .await?;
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

/// Rebuild a Dev Container (with optional `--no-cache` and volume preservation by default),
/// install `rustcode-server`, and reconnect.
pub async fn rebuild_dev_container(
    local_folder: &Path,
    config_file: Option<&Path>,
    options: RebuildOptions,
    settings: &RemoteSettings,
) -> Result<RemoteConnection, RemoteError> {
    let manager = settings.devcontainer_manager();
    let running = manager.rebuild(local_folder, config_file, options).await?;
    let local = settings.local_binary().ok_or_else(|| {
        RemoteError::new(
            RemoteError::UNAVAILABLE,
            "no local rustcode-server build found to install",
        )
    })?;
    manager
        .install_server(
            &running.container_id,
            &local,
            &settings.container_server_path,
        )
        .await?;
    let spec = manager.transport(&running, &settings.container_server_path);
    let transport = open_transport(&spec).await?;
    let client = Arc::new(RemoteClient::connect_transport(transport).await?);
    manager.post_attach(&running).await?;
    let default_folder = Some(running.plan.workspace_folder.clone());
    Ok(RemoteConnection {
        authority: RemoteAuthority::DevContainer {
            local_folder: local_folder.to_path_buf(),
            config_file: config_file.map(Path::to_path_buf),
        },
        client,
        dev_container: Some(running),
        default_folder,
    })
}

/// Run the configured `shutdownAction` (`none`, `stopContainer`, `stopCompose`) when closing
/// a Dev Container connection.
pub async fn shutdown_dev_container(
    connection: &RemoteConnection,
    settings: &RemoteSettings,
) -> Result<(), RemoteError> {
    if let Some(running) = &connection.dev_container {
        settings.devcontainer_manager().shutdown(running).await?;
    }
    Ok(())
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
