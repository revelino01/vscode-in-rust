//! Remote windows: resolve `--remote` / `--folder-uri` targets (SSH, WSL, Dev Containers,
//! Attached Containers, TCP, TLS, loopback), connect through `rustcode-remote`, mount the
//! non-blocking remote workspace filesystem, sync dual Local-UI vs Remote-Workspace extension
//! host placement & remote `.vsix` installs, apply `portsAttributes` metadata, and point the
//! workbench at the remote host.

use crate::cli::CliOptions;
use rustcode_ext_host::ExtensionManifest;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::workspace_fs;
use rustcode_remote::workspace::block_on_handle;
use rustcode_remote::{
    mount_prefix, parse_extension_kind_overrides, partition_extensions,
    resolve_extension_placement, resolve_port_attributes, workspace_path, DotfilesConfig,
    ExtHostPlacement, ExtensionPlacementInput, PortAttributes, RebuildOptions, RemoteAuthority,
    RemoteConnection, RemoteConnectionState, RemoteExtensionInfo, RemotePtySpawner, RemoteSettings,
    RemoteUri, RemoteWorkspaceFs, ResolvedPortAttributes, SshAuthPrompter, TlsClientConfig,
};
use rustcode_workbench::remote::{ExtensionPlacementBadge, PortDisplayMetadata};
use rustcode_workbench::statusbar::{StatusBarAlignment, StatusBarItem};
use rustcode_workbench::WorkbenchWindow;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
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

/// Read `remote.*`, `dev.containers.*`, `dotfiles.*` settings.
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
    if let Some(timeout) = config.get::<u64>("remote.SSH.connectTimeout") {
        if timeout > 0 && timeout <= u64::from(u32::MAX) {
            settings.ssh_connect_timeout_secs = timeout as u32;
        }
    }
    if let Some(use_cm) = config.get::<bool>("remote.SSH.useControlMaster") {
        settings.ssh_use_control_master = use_cm;
    }
    if let Some(persist) = config
        .get::<String>("remote.SSH.controlPersist")
        .filter(|s| !s.trim().is_empty())
    {
        settings.ssh_control_persist = persist;
    }
    if let Some(url) = config
        .get::<String>("remote.SSH.serverDownloadUrl")
        .filter(|s| !s.trim().is_empty())
    {
        settings.ssh_release_base_url = Some(url);
    }
    if let Some(commit) = config
        .get::<String>("remote.SSH.serverCommit")
        .filter(|s| !s.trim().is_empty())
    {
        settings.ssh_server_commit = Some(commit);
    }
    if let Some(sha) = config
        .get::<String>("remote.SSH.serverReleaseSha256")
        .filter(|s| !s.trim().is_empty())
    {
        settings.ssh_release_sha256 = Some(sha);
    }

    // Remote - WSL
    if let Some(path) = config
        .get::<String>("remote.WSL.serverPath")
        .filter(|s| !s.trim().is_empty())
    {
        settings.wsl_server_path = Some(path);
    }
    if let Some(user) = config
        .get::<String>("remote.WSL.user")
        .filter(|s| !s.trim().is_empty())
    {
        settings.wsl_user = Some(user);
    }

    // Dev Containers / Podman
    if let Some(docker_path) = config
        .get::<String>("remote.containers.dockerPath")
        .or_else(|| config.get::<String>("dev.containers.dockerPath"))
        .filter(|s| !s.trim().is_empty())
    {
        settings.docker_path = Some(docker_path);
    }
    if let Some(keep_id) = config.get::<bool>("dev.containers.usernsKeepId") {
        settings.podman_options.userns_keep_id = keep_id;
    }
    if let Some(relabel) = config
        .get::<String>("dev.containers.podmanRelabelBindMounts")
        .filter(|s| !s.trim().is_empty())
    {
        settings.podman_options.relabel_bind_mounts = Some(relabel);
    }
    if let Some(path) = config
        .get::<String>("dev.containers.serverPath")
        .filter(|s| !s.trim().is_empty())
    {
        settings.container_server_path = path;
    }

    // Dotfiles
    if let Some(repo) = config
        .get::<String>("dotfiles.repository")
        .filter(|s| !s.trim().is_empty())
    {
        let target_path = config
            .get::<String>("dotfiles.targetPath")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| rustcode_remote::devcontainer::DEFAULT_DOTFILES_TARGET_PATH.to_string());
        let install_command = config
            .get::<String>("dotfiles.installCommand")
            .filter(|s| !s.trim().is_empty());
        settings.dotfiles = Some(DotfilesConfig {
            repository: repo,
            target_path,
            install_command,
        });
    }

    // Tunnel token & TLS
    settings.connection_token = config
        .get::<String>("remote.tunnel.connectionToken")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("RUSTCODE_REMOTE_CONNECTION_TOKEN").ok());
    let ca_cert_path = config
        .get::<String>("remote.tunnel.tlsCaCert")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let pinned_sha256 = config
        .get::<String>("remote.tunnel.tlsPinnedSha256")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("RUSTCODE_REMOTE_TLS_SHA256").ok());
    let server_name_override = config
        .get::<String>("remote.tunnel.tlsServerName")
        .filter(|s| !s.trim().is_empty());
    if ca_cert_path.is_some() || pinned_sha256.is_some() || server_name_override.is_some() {
        settings.tls = Some(TlsClientConfig {
            ca_cert_path,
            ca_cert_pem: None,
            pinned_sha256,
            server_name_override,
        });
    }

    // Extension host placement overrides & port attributes
    if let Some(ext_kind_val) = config.get::<Value>("remote.extensionKind") {
        settings.extension_kind_overrides = parse_extension_kind_overrides(&ext_kind_val);
    }
    if let Some(pa) = config.get::<BTreeMap<String, PortAttributes>>("remote.portsAttributes") {
        settings.ports_attributes = pa;
    }
    if let Some(other) = config.get::<PortAttributes>("remote.otherPortsAttributes") {
        settings.other_ports_attributes = Some(other);
    }

    settings
}

/// A live remote window session.
pub struct RemoteSession {
    pub connection: RemoteConnection,
    pub mount_prefix: String,
    workspace_fs: Arc<RemoteWorkspaceFs>,
    settings: RemoteSettings,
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
    /// Connect and mount the non-blocking remote filesystem.
    pub fn connect(
        handle: &tokio::runtime::Handle,
        authority: &RemoteAuthority,
        settings: &RemoteSettings,
    ) -> Result<Self, String> {
        Self::connect_with_prompter(handle, authority, settings, None)
    }

    /// Connect with an optional interactive [`SshAuthPrompter`] (password, 2FA, key passphrase,
    /// and strict host-key verification prompt via `SSH_ASKPASS`).
    pub fn connect_with_prompter(
        handle: &tokio::runtime::Handle,
        authority: &RemoteAuthority,
        settings: &RemoteSettings,
        prompter: Option<Arc<dyn SshAuthPrompter>>,
    ) -> Result<Self, String> {
        let authority_owned = authority.clone();
        let settings_owned = settings.clone();
        let connection = block_on_handle(handle, CONNECT_TIMEOUT, async move {
            rustcode_remote::connect_with_prompter(&authority_owned, &settings_owned, prompter)
                .await
        })
        .map_err(|e| format!("Could not connect to {}: {}", authority.label(), e))?;
        let mut session = Self::from_connection(handle.clone(), connection);
        session.settings = settings.clone();
        Ok(session)
    }

    /// Rebuild a Dev Container (`no_cache` for "Rebuild Without Cache") and mount the new session.
    pub fn rebuild_dev_container(
        handle: &tokio::runtime::Handle,
        local_folder: &Path,
        config_file: Option<&Path>,
        options: RebuildOptions,
        settings: &RemoteSettings,
    ) -> Result<Self, String> {
        let folder = local_folder.to_path_buf();
        let cfg = config_file.map(Path::to_path_buf);
        let settings_owned = settings.clone();
        let connection = block_on_handle(handle, CONNECT_TIMEOUT, async move {
            rustcode_remote::rebuild_dev_container(&folder, cfg.as_deref(), options, &settings_owned)
                .await
        })
        .map_err(|e| format!("Could not rebuild dev container: {e}"))?;
        let mut session = Self::from_connection(handle.clone(), connection);
        session.settings = settings.clone();
        Ok(session)
    }

    /// Wrap an existing connection and mount its non-blocking filesystem.
    pub fn from_connection(handle: tokio::runtime::Handle, connection: RemoteConnection) -> Self {
        let fs = Arc::new(RemoteWorkspaceFs::new(
            connection.authority.clone(),
            Arc::clone(&connection.client),
            handle.clone(),
        ));
        let prefix = mount_prefix(&connection.authority);
        workspace_fs::mount(prefix.clone(), Arc::clone(&fs) as Arc<dyn workspace_fs::WorkspaceFileSystem>);
        Self {
            connection,
            mount_prefix: prefix,
            workspace_fs: fs,
            settings: RemoteSettings::default(),
            handle,
        }
    }

    /// Access the underlying non-blocking [`RemoteWorkspaceFs`] (for async/cancellable I/O).
    pub fn remote_fs(&self) -> &Arc<RemoteWorkspaceFs> {
        &self.workspace_fs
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

    /// Resolve whether `manifest` should run on the Local UI or Remote Workspace extension host.
    pub fn extension_placement(&self, manifest: &ExtensionManifest) -> ExtHostPlacement {
        let input = ExtensionPlacementInput::from_manifest(manifest);
        resolve_extension_placement(&input, &self.settings.extension_kind_overrides, true)
    }

    /// Partition `manifests` into `(local_ui_ids, remote_workspace_ids)`.
    pub fn partition_extensions(&self, manifests: &[ExtensionManifest]) -> (Vec<String>, Vec<String>) {
        let inputs: Vec<ExtensionPlacementInput> = manifests
            .iter()
            .map(ExtensionPlacementInput::from_manifest)
            .collect();
        partition_extensions(&inputs, &self.settings.extension_kind_overrides, true)
    }

    /// Populate Remote Explorer's Local UI vs Remote extension placement badges.
    pub fn sync_extension_badges(
        &self,
        window: &mut WorkbenchWindow,
        manifests: &[ExtensionManifest],
    ) {
        window.view.remote_explorer.extension_badges = manifests
            .iter()
            .map(|m| {
                let placement = self.extension_placement(m);
                let id = if m.publisher.is_empty() {
                    m.name.clone()
                } else {
                    format!("{}.{}", m.publisher, m.name)
                };
                ExtensionPlacementBadge {
                    label: m.display_name.clone().unwrap_or_else(|| id.clone()),
                    id,
                    version: m.version.clone(),
                    placement,
                }
            })
            .collect();
    }

    /// Install a local `.vsix` package on the remote `rustcode-server`.
    pub fn install_remote_extension(
        &self,
        vsix_path: &Path,
        force: bool,
        expected_sha256: Option<&str>,
    ) -> Result<RemoteExtensionInfo, String> {
        let client = Arc::clone(&self.connection.client);
        let path = vsix_path.to_path_buf();
        let sha = expected_sha256.map(str::to_string);
        block_on_handle(&self.handle, Duration::from_secs(120), async move {
            client
                .install_extension_file(&path, force, sha.as_deref())
                .await
        })
        .map_err(|e| e.to_string())
    }

    /// Uninstall an extension (`<publisher>.<name>`) from the remote `rustcode-server`.
    pub fn uninstall_remote_extension(&self, extension_id: &str) -> Result<Vec<String>, String> {
        let client = Arc::clone(&self.connection.client);
        let id = extension_id.to_string();
        block_on_handle(&self.handle, Duration::from_secs(30), async move {
            client.uninstall_extension(&id).await
        })
        .map_err(|e| e.to_string())
    }

    /// List extensions currently installed on the remote `rustcode-server`.
    pub fn list_remote_extensions(&self) -> Result<Vec<RemoteExtensionInfo>, String> {
        let client = Arc::clone(&self.connection.client);
        block_on_handle(&self.handle, Duration::from_secs(30), async move {
            client.list_extensions().await
        })
        .map_err(|e| e.to_string())
    }

    /// Resolve merged `portsAttributes` (Dev Container config overrides global user settings).
    pub fn resolve_port_attributes(
        &self,
        port: u16,
        process_name: Option<&str>,
    ) -> ResolvedPortAttributes {
        let mut attrs = self.settings.ports_attributes.clone();
        let mut other = self.settings.other_ports_attributes.clone();
        if let Some(dc) = &self.connection.dev_container {
            for (k, v) in &dc.plan.ports_attributes {
                attrs.insert(k.clone(), v.clone());
            }
            if dc.plan.other_ports_attributes.is_some() {
                other = dc.plan.other_ports_attributes.clone();
            }
        }
        resolve_port_attributes(&attrs, other.as_ref(), port, process_name)
    }

    /// Publish resolved `portsAttributes` metadata for `remote_port` into the Ports panel.
    pub fn publish_port_metadata(
        &self,
        window: &mut WorkbenchWindow,
        remote_port: u16,
        auto_forwarded: bool,
        process_name: Option<&str>,
    ) {
        let resolved = self.resolve_port_attributes(remote_port, process_name);
        let mut info = PortDisplayMetadata::from_resolved(&resolved, auto_forwarded);
        info.process_name = process_name.map(str::to_string);
        window.view.ports_view.set_port_metadata(remote_port, info);
    }

    /// Point the window at the remote host: terminal spawner, JSON-aware LSP launcher,
    /// workspace folders, files to open, Dev Container rebuild target, and status bar indicator.
    pub fn attach(&self, window: &mut WorkbenchWindow, paths: &[String]) {
        let default_folder = self.connection.default_folder.clone();
        window
            .view
            .terminal_panel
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
        window.view.remote_explorer.active_devcontainer_folder = self
            .connection
            .dev_container
            .as_ref()
            .map(|dc| dc.plan.local_folder.clone());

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

    /// Disconnect: cancel pending FS calls, restore local terminals, unmount, clear UI badges,
    /// close the tunnel, and execute any Dev Container `shutdownAction`.
    pub fn close(self, window: &mut WorkbenchWindow) {
        self.workspace_fs.cancel_all();
        window.view.terminal_panel.set_pty_spawner(None);
        if let Some(bridge) = &window.language_bridge {
            bridge.lsp_manager.set_launcher(None);
        }
        window.view.remote_explorer.active_devcontainer_folder = None;
        window.view.remote_explorer.extension_badges.clear();
        window.view.ports_view.metadata.clear();
        workspace_fs::unmount(&self.mount_prefix);
        set_remote_indicator(window, &RemoteConnectionState::Local);
        let connection = self.connection;
        let settings = self.settings;
        let _ = block_on_handle(&self.handle, Duration::from_secs(10), async move {
            connection.client.shutdown().await;
            let _ = rustcode_remote::shutdown_dev_container(&connection, &settings).await;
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
    use rustcode_platform::configuration::ConfigurationTarget;
    use serde_json::json;

    fn opts(args: &[&str]) -> CliOptions {
        match parse_cli_args(args.iter().copied()).unwrap() {
            CliAction::Run(o) => o,
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn resolves_remote_targets_from_cli_including_wsl_and_tls() {
        assert_eq!(remote_target(&opts(&["foo.rs"])).unwrap(), None);
        let t = remote_target(&opts(&["--remote", "ssh-remote+box", "/srv/app", "/srv/lib"]))
            .unwrap()
            .unwrap();
        assert_eq!(t.authority, RemoteAuthority::parse("ssh-remote+box").unwrap());
        assert_eq!(t.paths, vec!["/srv/app", "/srv/lib"]);

        let wsl = remote_target(&opts(&[
            "--folder-uri",
            "vscode-remote://wsl+Ubuntu/home/user/proj",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(
            wsl.authority,
            RemoteAuthority::Wsl {
                distro: "Ubuntu".into()
            }
        );
        assert_eq!(wsl.paths, vec!["/home/user/proj"]);

        let tls = remote_target(&opts(&["--remote", "tls+dev.example:8443", "/work"]))
            .unwrap()
            .unwrap();
        assert_eq!(
            tls.authority,
            RemoteAuthority::Tls {
                host: "dev.example".into(),
                port: 8443
            }
        );

        assert!(remote_target(&opts(&[
            "--remote",
            "ssh-remote+a",
            "--folder-uri",
            "vscode-remote://ssh-remote+b/x"
        ]))
        .is_err());
        assert!(remote_target(&opts(&["--remote", "wsl+-inject"])).is_err());
        assert!(remote_target(&opts(&["--remote", "bogus"])).is_err());
    }

    #[test]
    fn reads_extended_remote_settings() {
        let config = ConfigurationService::new();
        let defaults = remote_settings(&config);
        assert!(defaults.auto_install);
        assert_eq!(defaults.ssh_install_dir, "~/.rustcode-server");

        config
            .update("remote.containers.dockerPath", json!("podman"), ConfigurationTarget::User)
            .unwrap();
        config
            .update("remote.SSH.useControlMaster", json!(true), ConfigurationTarget::User)
            .unwrap();
        config
            .update("dotfiles.repository", json!("alice/dotfiles"), ConfigurationTarget::User)
            .unwrap();
        config
            .update(
                "remote.extensionKind",
                json!({ "acme.tool": ["ui", "workspace"] }),
                ConfigurationTarget::User,
            )
            .unwrap();
        let loaded = remote_settings(&config);
        assert_eq!(loaded.docker_path.as_deref(), Some("podman"));
        assert!(loaded.ssh_use_control_master);
        assert_eq!(
            loaded.dotfiles.as_ref().map(|d| d.repository.as_str()),
            Some("alice/dotfiles")
        );
        assert_eq!(
            loaded.extension_kind_overrides.get("acme.tool"),
            Some(&vec!["ui".to_string(), "workspace".to_string()])
        );
    }
}
