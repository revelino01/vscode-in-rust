//! RustCode Remote Development (Phase 11 M1).
//!
//! - [`protocol`] / [`mux`]: one framed (`Content-Length` + MessagePack) tunnel multiplexing
//!   RPC, notifications and byte channels.
//! - [`server`]: the headless `rustcode-server` (filesystem, exec, processes, PTYs,
//!   remote extension host).
//! - [`client`]: remote `FileSystemProvider` operations, remote processes feeding
//!   `LspClient` / `DapClient` / `NodeExtHostProcess`, and [`client::RemotePty`]
//!   implementing [`rustcode_terminal::PtyBackend`].
//! - [`ssh`], [`devcontainer`], [`transport`], [`connection`]: how the tunnel is carried
//!   (OpenSSH stdio, `docker exec`, TCP, local loopback) and the end-to-end connect flow.
//! - [`authority`]: `vscode-remote://` URIs and authorities.

pub mod authority;
pub mod cli;
pub mod client;
pub mod connection;
pub mod devcontainer;
pub mod forward;
pub mod lsp;
pub mod mux;
pub mod protocol;
pub mod server;
pub mod ssh;
pub mod transport;
pub mod workspace;

pub use authority::{AuthorityParseError, RemoteAuthority, RemoteUri, REMOTE_SCHEME};
pub use client::{
    RemoteChild, RemoteClient, RemoteCommand, RemoteExtHostOptions, RemoteFileSystem, RemotePty,
    RemotePtyOptions, RemoteWatchId,
};
pub use connection::{connect, RemoteConnection, RemoteConnectionState, RemoteSettings};
pub use devcontainer::{
    discover_configs, DevContainerConfig, DevContainerManager, DevContainerPlan, RunningDevContainer,
};
pub use forward::{forward_port, PortForward, PortWatcher};
pub use lsp::RemoteLspLauncher;
pub use mux::{ChannelReader, ChannelWriter, Mux, MuxRole};
pub use protocol::{
    ExecOutput, RemoteDirEntry, RemoteError, RemoteFileChange, RemoteFileChangeType, RemoteFileStat,
    RemoteFileType, ServerInfo, PROTOCOL_VERSION, SERVER_VERSION,
};
pub use server::{RemoteServer, ServerConfig, ServerSession};
pub use ssh::{SshConfig, SshTarget};
pub use transport::{locate_server_binary, open_transport, CommandSpec, OpenedTransport, TransportSpec};
pub use workspace::{mount_prefix, workspace_path, RemotePtySpawner, RemoteWorkspaceFs};
