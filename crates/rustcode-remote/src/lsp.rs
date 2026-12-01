//! Remote language servers: an [`LspServerLauncher`] that starts language servers on the
//! remote host and translates document URIs between the workbench's
//! `vscode-remote://<authority>/path` form and the `file:///path` form the remote
//! server understands.

use crate::authority::{RemoteAuthority, RemoteUri};
use crate::client::{RemoteClient, RemoteCommand};
use crate::workspace::mount_prefix;
use rustcode_protocols::codec::{read_framed_message, write_framed_message};
use rustcode_protocols::lsp::{LspClient, LspError, LspLaunchFuture, LspServerConfig, LspServerLauncher};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};

/// Replace every occurrence of `from` with `to` in `haystack`.
pub fn replace_bytes(haystack: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    if from.is_empty() || haystack.len() < from.len() {
        return haystack.to_vec();
    }
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out
}

/// Workbench → remote server: `vscode-remote://<authority>/x` → `file:///x`.
pub fn to_remote_uris(body: &[u8], prefix: &str) -> Vec<u8> {
    replace_bytes(body, prefix.as_bytes(), b"file://")
}

/// Remote server → workbench: `file:///x` → `vscode-remote://<authority>/x`.
pub fn to_workbench_uris(body: &[u8], prefix: &str) -> Vec<u8> {
    replace_bytes(body, b"file:///", format!("{prefix}/").as_bytes())
}

async fn pump<R, W>(mut reader: R, mut writer: W, prefix: String, outbound: bool)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = Vec::new();
    while let Ok(Some(body)) = read_framed_message(&mut reader, &mut buffer).await {
        let translated = if outbound {
            to_remote_uris(&body, &prefix)
        } else {
            to_workbench_uris(&body, &prefix)
        };
        if write_framed_message(&mut writer, &translated).await.is_err() {
            break;
        }
    }
}

/// Launches language servers on the remote host.
pub struct RemoteLspLauncher {
    authority: RemoteAuthority,
    client: Arc<RemoteClient>,
}

impl RemoteLspLauncher {
    pub fn new(authority: RemoteAuthority, client: Arc<RemoteClient>) -> Self {
        Self { authority, client }
    }
}

impl LspServerLauncher for RemoteLspLauncher {
    fn launch(&self, config: &LspServerConfig, cwd: Option<PathBuf>) -> LspLaunchFuture {
        let client = Arc::clone(&self.client);
        let prefix = mount_prefix(&self.authority);
        let mut command = RemoteCommand::new(config.command.clone()).args(config.args.iter().cloned());
        if let Some(remote_cwd) = cwd
            .map(|p| p.to_string_lossy().to_string())
            .and_then(|p| RemoteUri::parse_workspace_path(&p).ok())
            .map(|u| u.remote_path())
        {
            command = command.cwd(remote_cwd);
        }
        Box::pin(async move {
            let mut child = client.spawn_process(command).await.map_err(|e| LspError::ServerError {
                code: -1,
                message: format!("failed to start remote language server: {e}"),
            })?;
            let (remote_out, remote_in) = child.take_stdio().map_err(|e| LspError::ServerError {
                code: -1,
                message: e.to_string(),
            })?;
            let (lsp_side, proxy_side) = tokio::io::duplex(1 << 20);
            let (proxy_read, proxy_write) = tokio::io::split(proxy_side);
            tokio::spawn(pump(proxy_read, remote_in, prefix.clone(), true));
            tokio::spawn(pump(remote_out, proxy_write, prefix, false));
            // Keep the remote child handle alive until the server exits.
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            let (reader, writer) = tokio::io::split(lsp_side);
            Ok(LspClient::from_io(reader, writer))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_translation_roundtrips() {
        let prefix = "vscode-remote://ssh-remote+box";
        let out = br#"{"textDocument":{"uri":"vscode-remote://ssh-remote+box/home/me/a.rs"},"rootUri":"vscode-remote://ssh-remote+box/home/me"}"#;
        let remote = to_remote_uris(out, prefix);
        assert_eq!(
            String::from_utf8(remote.clone()).unwrap(),
            r#"{"textDocument":{"uri":"file:///home/me/a.rs"},"rootUri":"file:///home/me"}"#
        );
        let back = to_workbench_uris(&remote, prefix);
        assert_eq!(back, out.to_vec());
        assert_eq!(replace_bytes(b"abc", b"", b"x"), b"abc");
        assert_eq!(replace_bytes(b"aaa", b"aa", b"b"), b"ba");
    }
}
