//! RustCode Remote Development.
//!
//! - [`protocol`] / [`mux`]: one framed (`Content-Length` + MessagePack) tunnel multiplexing
//!   RPC, notifications and byte channels.
//! - [`server`]: the headless `rustcode-server` (filesystem, exec, processes, PTYs,
//!   remote extension host, remote `.vsix` install/uninstall/list, TLS listener).
//! - [`client`]: remote `FileSystemProvider` operations, remote processes feeding
//!   `LspClient` / `DapClient` / `NodeExtHostProcess`, remote extension management, and
//!   [`client::RemotePty`] implementing [`rustcode_terminal::PtyBackend`].
//! - [`ssh`], [`ssh_config`], [`wsl`], [`devcontainer`], [`tls`], [`transport`], [`connection`]:
//!   how the tunnel is carried (OpenSSH stdio with interactive `SSH_ASKPASS` & `ControlMaster`,
//!   WSL `wsl.exe`, Docker/Podman & Compose `exec`, TLS/TCP, local loopback).
//! - [`authority`]: `vscode-remote://` URIs and authorities (`ssh-remote+`, `wsl+`,
//!   `dev-container+`, `attached-container+`, `tcp+`, `tls+`, `local-server`).
//! - [`extensions`]: dual Local-UI vs Remote-Workspace extension host split and `.vsix` install.

pub mod authority;
pub mod cli;
pub mod client;
pub mod connection;
pub mod devcontainer;
pub mod extensions;
pub mod forward;
pub mod lsp;
pub mod mux;
pub mod protocol;
pub mod server;
pub mod ssh;
pub mod ssh_config;
pub mod tls;
pub mod transport;
pub mod workspace;
pub mod wsl;

pub use authority::{
    validate_wsl_distro_name, AuthorityParseError, RemoteAuthority, RemoteUri, REMOTE_SCHEME,
};
pub use client::{
    RemoteChild, RemoteClient, RemoteCommand, RemoteExtHostOptions, RemoteFileSystem, RemotePty,
    RemotePtyOptions, RemoteWatchId,
};
pub use connection::{
    connect, connect_with_prompter, rebuild_dev_container, shutdown_dev_container,
    RemoteConnection, RemoteConnectionState, RemoteSettings,
};
pub use devcontainer::{
    discover_configs, order_features, parse_feature_spec, resolve_port_attributes, ComposePlan,
    ComposeRuntime, ContainerRuntimeKind, DevContainerConfig, DevContainerManager,
    DevContainerPlan, DotfilesConfig, FeatureMetadata, FeatureSpec, GpuRequirement,
    HostRequirements, OnAutoForward, PodmanOptions, PortAttributes, RebuildOptions,
    ResolvedPortAttributes, RunningDevContainer, ShutdownAction,
};
pub use extensions::{
    parse_extension_kind_overrides, partition_extensions, resolve_extension_placement,
    ExtHostPlacement, ExtensionPlacementInput,
};
pub use forward::{
    evaluate_port_auto_forward, filter_auto_forward_ports, forward_port,
    forward_port_with_options, listening_ports, DetectedPort, PortAutoForwardDecision,
    PortFilterConfig, PortForward, PortWatcher,
};
pub use lsp::RemoteLspLauncher;
pub use mux::{ChannelReader, ChannelWriter, Mux, MuxRole};
pub use protocol::{
    ExecOutput, RemoteDirEntry, RemoteError, RemoteExtensionInfo, RemoteFileChange,
    RemoteFileChangeType, RemoteFileStat, RemoteFileType, ServerInfo, PROTOCOL_VERSION,
    SERVER_VERSION,
};
pub use server::{RemoteServer, ServerConfig, ServerSession};
pub use ssh::{
    ControlMasterConfig, HostKeyChallenge, HostKeyDecision, KnownHostEntry, ReleaseFetcher,
    RemoteArch, RemoteLibc, RemoteOs, RemotePlatform, ServerReleaseSpec, SshAskpassBroker,
    SshAuthPrompt, SshAuthPromptKind, SshAuthPrompter, SshAuthResponse, SshConfig, SshTarget,
};
pub use ssh_config::SshResolvedConfig;
pub use tls::{
    build_tls_acceptor, build_tls_connector, constant_time_token_eq, generate_connection_token,
    generate_self_signed_cert, is_loopback_bind_addr, TlsClientConfig, TlsServerConfig,
};
pub use transport::{
    locate_server_binary, open_transport, CommandSpec, OpenedTransport, TransportSpec,
};
pub use workspace::{
    mount_prefix, workspace_path, FsCancelToken, PendingFsOp, RemotePtySpawner, RemoteWorkspaceFs,
};
pub use wsl::{
    decode_wsl_output, default_distro, discover_distros, discover_distros_sync,
    parse_wsl_list_verbose, parse_wsl_unc_path, windows_to_wsl_path, wsl_to_unc_path,
    wsl_to_windows_path, WslDistro, WslDistroState, WslRunner, WslTransport,
};
