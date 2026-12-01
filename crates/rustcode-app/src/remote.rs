//! Remote windows (Phase 11 M1): resolve `--remote` / `--folder-uri` targets,
//! connect through `rustcode-remote`, mount the remote workspace filesystem, and
//! point the workbench (Explorer, editors, integrated terminal, status bar remote
//! indicator) at the remote host.

use crate::cli::CliOptions;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::workspace_fs;
use rustcode_remote::workspace::block_on_handle;
use rustcode_remote::{
    mount_prefix, workspace_path, RemoteAuthority, RemoteConnection, RemoteConnectionState,
    RemotePtySpawner, RemoteSettings, RemoteUri, RemoteWorkspaceFs,
};
use rustcode_workbench::statusbar::{StatusBarAlignment, StatusBarItem};
use rustcode_workbench::WorkbenchWindow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Status bar id of the remote indicator (bottom-left, like VS Code's `><` item).
pub const STATUS_REMOTE_ID: &str = "workbench.status.remoteIndicator";
/// Command the remote indicator runs.
pub const REMOTE_MENU_COMMAND: &str = "workbench.action.remote.showMenu";
/// Connecting may build a dev container image, so allow a generous timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// What the CLI asked to open remotely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTarget {
    pub authority: RemoteAuthority,
    /// Remote folders/files (remote filesystem paths). Empty = the server's default folder.
    pub paths: Vec<String>,
}

/// Resolve `--remote <authority> [paths]` and `--folder-uri vscode-remote://...` into one target.
pub fn remote_target(opts: &CliOptions) -> Result<Option<RemoteTarget>, String> {
    let mut authority: Option<RemoteAuthority> = match &opts.remote {
        Some(raw) => Some(RemoteAuthority::parse(raw).map_err(|e| e.to_string())?),
        None => None,
    };
    let mut paths = Vec::new();
    for uri in &opts.folder_uris {
        let parsed = RemoteUri::parse(uri).map_err(|e| e.to_string())?;
        match &authority {
            Some(a) if *a != parsed.authority => {
                return Err(format!(
                    "--folder-uri {uri} targets a different remote than {}",
                    a.to_authority_string()
                ))
            }
            Some(_) => {}
            None => authority = Some(parsed.authority.clone()),
        }
        paths.push(parsed.remote_path());
    }
    let Some(authority) = authority else {
        return Ok(None);
    };
    if opts.remote.is_some() {
        paths.extend(
            opts.paths
                .iter()
                .map(|p| p.to_string_lossy().replace('\\', "/")),
        );
    }
    Ok(Some(RemoteTarget { authority, paths }))
}

/// Read `remote.*` settings.
pub fn remote_settings(config: &ConfigurationService) -> RemoteSettings {
    let mut settings = RemoteSettings::default();
    if let Some(path) = config
        .get::<String>("remote.SSH.serverPath")
        .filter(|s| !s.trim().is_empty())
    {
        settings.ssh_server_path = Some(path);
    }
    if let Some(dir) = config
        .get::<String>("remote.SSH.serverInstallPath")
        .filter(|s| !s.trim().is_empty())
    {
        settings.ssh_install_dir = dir;
    }
    if let Some(auto) = config.get::<bool>("remote.SSH.autoInstallServer") {
        settings.auto_install = auto;
    }
    if let Some(cfg) = config
        .get::<String>("remote.SSH.configFile")
        .filter(|s| !s.trim().is_empty())
    {
        settings.ssh_config_file = Some(PathBuf::from(cfg));
    }
    if let Some(opts) = config.get::<Vec<String>>("remote.SSH.extraOptions") {
        settings.ssh_options = opts;
    }
    if let Some(path) = config
        .get::<String>("dev.containers.serverPath")
        .filter(|s| !s.trim().is_empty())
    {
        settings.container_server_path = path;
    }
    settings.connection_token = config
        .get::<String>("remote.tunnel.connectionToken")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("RUSTCODE_REMOTE_CONNECTION_TOKEN").ok());
    settings
}

/// A live remote window session.
pub struct RemoteSession {
    pub connection: RemoteConnection,
    pub mount_prefix: String,
    handle: tokio::runtime::Handle,
}

impl std::fmt::Debug for RemoteSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteSession")
            .field("authority", &self.connection.authority)
            .field("mount_prefix", &self.mount_prefix)
            .finish()
    }
}

impl RemoteSession {
    /// Connect (blocking the caller, which must not be a current-thread runtime) and mount
    /// the remote filesystem.
    pub fn connect(
        handle: &tokio::runtime::Handle,
        authority: &RemoteAuthority,
        settings: &RemoteSettings,
    ) -> Result<Self, String> {
        let authority_owned = authority.clone();
        let settings = settings.clone();
        let connection = block_on_handle(handle, CONNECT_TIMEOUT, async move {
            rustcode_remote::connect(&authority_owned, &settings).await
        })
        .map_err(|e| format!("Could not connect to {}: {}", authority.label(), e))?;
        Ok(Self::from_connection(handle.clone(), connection))
    }

    /// Wrap an existing connection and mount its filesystem.
    pub fn from_connection(handle: tokio::runtime::Handle, connection: RemoteConnection) -> Self {
        let fs = RemoteWorkspaceFs::new(
            connection.authority.clone(),
            Arc::clone(&connection.client),
            handle.clone(),
        );
        let prefix = mount_prefix(&connection.authority);
        workspace_fs::mount(prefix.clone(), Arc::new(fs));
        Self {
            connection,
            mount_prefix: prefix,
            handle,
        }
    }

    pub fn authority(&self) -> &RemoteAuthority {
        &self.connection.authority
    }

    /// Workbench path for a remote folder (`vscode-remote://<authority>/<path>`).
    pub fn workspace_path(&self, remote_path: &str) -> PathBuf {
        workspace_path(&self.connection.authority, remote_path)
    }

    pub fn state(&self) -> RemoteConnectionState {
        if self.connection.client.is_connected() {
            RemoteConnectionState::Connected {
                label: self.connection.label(),
                server_version: self.connection.client.info().server_version.clone(),
            }
        } else {
            RemoteConnectionState::Disconnected {
                label: self.connection.label(),
                reason: "connection lost".to_string(),
            }
        }
    }

    /// Point the window at the remote host: terminal spawner, workspace folders,
    /// files to open, and the status bar remote indicator.
    pub fn attach(&self, window: &mut WorkbenchWindow, paths: &[String]) {
        let default_folder = self.connection.default_folder.clone();
        window
            .view
            .terminal_panel
            .manager
            .set_pty_spawner(Some(Arc::new(RemotePtySpawner::new(
                self.connection.authority.clone(),
                Arc::clone(&self.connection.client),
                self.handle.clone(),
                default_folder.clone(),
            ))));
        if let Some(bridge) = &window.language_bridge {
            bridge
                .lsp_manager
                .set_launcher(Some(Arc::new(rustcode_remote::RemoteLspLauncher::new(
                    self.connection.authority.clone(),
                    Arc::clone(&self.connection.client),
                ))));
        }

        let mut folders = Vec::new();
        let mut files = Vec::new();
        let requested: Vec<String> = if paths.is_empty() {
            default_folder.into_iter().collect()
        } else {
            paths.to_vec()
        };
        for p in requested {
            let wp = self.workspace_path(&p);
            if workspace_fs::is_dir(&wp) {
                folders.push(wp);
            } else {
                files.push(wp);
            }
        }
        if let Some(first) = folders.first() {
            window.open_workspace(first);
            for extra in folders.iter().skip(1) {
                window.view.workspace.add_folder(extra.clone(), None);
            }
            if folders.len() > 1 {
                window
                    .view
                    .explorer
                    .model
                    .sync_from_workspace(&window.view.workspace);
            }
        }
        for file in files {
            window.open_path(&file, false);
        }
        set_remote_indicator(window, &self.state());
    }

    /// Refresh the indicator (e.g. after the tunnel drops).
    pub fn refresh_indicator(&self, window: &mut WorkbenchWindow) {
        set_remote_indicator(window, &self.state());
    }

    /// Disconnect: restore local terminals, unmount, and close the tunnel.
    pub fn close(self, window: &mut WorkbenchWindow) {
        window.view.terminal_panel.manager.set_pty_spawner(None);
        if let Some(bridge) = &window.language_bridge {
            bridge.lsp_manager.set_launcher(None);
        }
        workspace_fs::unmount(&self.mount_prefix);
        set_remote_indicator(window, &RemoteConnectionState::Local);
        let client = Arc::clone(&self.connection.client);
        let _ = block_on_handle(&self.handle, Duration::from_secs(5), async move {
            client.shutdown().await;
            Ok(())
        });
    }
}

/// Update the bottom-left remote indicator.
pub fn set_remote_indicator(window: &mut WorkbenchWindow, state: &RemoteConnectionState) {
    window.view.status_bar.model.set_item(StatusBarItem {
        id: STATUS_REMOTE_ID.to_string(),
        text: state.indicator_text(),
        tooltip: Some(state.tooltip()),
        command: Some(REMOTE_MENU_COMMAND.to_string()),
        alignment: StatusBarAlignment::Left,
        priority: i32::MAX,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{parse_cli_args, CliAction};

    fn opts(args: &[&str]) -> CliOptions {
        match parse_cli_args(args.iter().copied()).unwrap() {
            CliAction::Run(o) => o,
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn resolves_remote_targets_from_cli() {
        assert_eq!(remote_target(&opts(&["foo.rs"])).unwrap(), None);
        let t = remote_target(&opts(&["--remote", "ssh-remote+box", "/srv/app", "/srv/lib"]))
            .unwrap()
            .unwrap();
        assert_eq!(t.authority, RemoteAuthority::parse("ssh-remote+box").unwrap());
        assert_eq!(t.paths, vec!["/srv/app", "/srv/lib"]);
        let t = remote_target(&opts(&["--folder-uri", "vscode-remote://ssh-remote%2Bbox/home/me/x"]))
            .unwrap()
            .unwrap();
        assert_eq!(t.paths, vec!["/home/me/x"]);
        assert!(remote_target(&opts(&[
            "--remote",
            "ssh-remote+a",
            "--folder-uri",
            "vscode-remote://ssh-remote+b/x"
        ]))
        .is_err());
        assert!(remote_target(&opts(&["--remote", "bogus"])).is_err());
    }

    #[test]
    fn reads_remote_settings() {
        let config = ConfigurationService::new();
        let defaults = remote_settings(&config);
        assert!(defaults.auto_install);
        assert_eq!(defaults.ssh_install_dir, "~/.rustcode-server");
    }
}
