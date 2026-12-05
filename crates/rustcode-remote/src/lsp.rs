//! Remote language servers: an [`LspServerLauncher`] that starts language servers on the
//! remote host and performs **JSON-aware** URI translation between the workbench's
//! `vscode-remote://<authority>/path` form and the `file:///path` form the remote server
//! understands, powered by the verbatim lifted [`crate::ssh_config`] engine.
//!
//! String contents inside non-URI fields (`text`, `newText`, `contents`, `documentation`,
//! `message`, etc.) are preserved untouched so code literals are never corrupted.

#![forbid(unsafe_code)]

use crate::authority::{RemoteAuthority, RemoteUri};
use crate::client::{RemoteClient, RemoteCommand};
use crate::ssh_config::{translate_lsp_json_uris, translate_lsp_value_uris};
use crate::workspace::mount_prefix;
use rustcode_protocols::codec::{read_framed_message, write_framed_message};
use rustcode_protocols::lsp::{
    LspClient, LspError, LspLaunchFuture, LspServerConfig, LspServerLauncher,
};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};

fn authority_from_prefix(prefix: &str) -> &str {
    prefix
        .trim()
        .strip_prefix("vscode-remote://")
        .unwrap_or(prefix.trim())
        .trim_end_matches('/')
}

/// Workbench -> remote server: JSON-aware translation of URI-valued fields and `changes` keys
/// from `vscode-remote://<authority>/x` to `file:///x`.
///
/// Accepts both raw `+` (`ssh-remote+box`) and percent-encoded `%2B` (`ssh-remote%2Bbox`)
/// forms of `authority`. Invalid UTF-8 or non-JSON payloads are returned unchanged rather than
/// running destructive raw-byte substitution.
pub fn to_remote_uris(body: &[u8], prefix: &str) -> Vec<u8> {
    let authority = authority_from_prefix(prefix);
    if authority.is_empty() {
        return body.to_vec();
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return body.to_vec();
    };
    let encoded_authority = authority.replace('+', "%2B");
    if encoded_authority == authority {
        return translate_lsp_json_uris(text, "toLocal", authority)
            .map(String::into_bytes)
            .unwrap_or_else(|_| body.to_vec());
    }
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return body.to_vec();
    };
    let Ok(pass1) = translate_lsp_value_uris(parsed, "toLocal", authority) else {
        return body.to_vec();
    };
    let Ok(pass2) = translate_lsp_value_uris(pass1, "toLocal", &encoded_authority) else {
        return body.to_vec();
    };
    serde_json::to_vec(&pass2).unwrap_or_else(|_| body.to_vec())
}

/// Remote server -> workbench: JSON-aware translation of URI-valued fields and `changes` keys
/// from `file:///x` to `vscode-remote://<authority>/x`.
///
/// Leaves string literals inside `text`, `newText`, `contents`, `documentation`, `message`, etc.
/// completely untouched. Invalid UTF-8 or non-JSON payloads are returned unchanged.
pub fn to_workbench_uris(body: &[u8], prefix: &str) -> Vec<u8> {
    let authority = authority_from_prefix(prefix);
    if authority.is_empty() {
        return body.to_vec();
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return body.to_vec();
    };
    translate_lsp_json_uris(text, "toRemote", authority)
        .map(String::into_bytes)
        .unwrap_or_else(|_| body.to_vec())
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
        let mut command =
            RemoteCommand::new(config.command.clone()).args(config.args.iter().cloned());
        if let Some(remote_cwd) = cwd
            .map(|p| p.to_string_lossy().to_string())
            .and_then(|p| RemoteUri::parse_workspace_path(&p).ok())
            .map(|u| u.remote_path())
        {
            command = command.cwd(remote_cwd);
        }
        Box::pin(async move {
            let mut child = client
                .spawn_process(command)
                .await
                .map_err(|e| LspError::ServerError {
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
    use serde_json::json;

    #[test]
    fn json_aware_uri_translation_roundtrips_and_preserves_code_literals() {
        let prefix = "vscode-remote://ssh-remote+box";
        let outbound = json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "rootUri": "vscode-remote://ssh-remote+box/home/me",
                "textDocument": {
                    "uri": "vscode-remote://ssh-remote+box/home/me/a.rs",
                    "text": "let s = \"vscode-remote://ssh-remote+box/do-not-touch\";"
                },
                "message": "see vscode-remote://ssh-remote+box/literal"
            }
        });
        let raw = serde_json::to_vec(&outbound).unwrap();
        let remote_bytes = to_remote_uris(&raw, prefix);
        let remote_val: Value = serde_json::from_slice(&remote_bytes).unwrap();
        assert_eq!(remote_val["params"]["rootUri"], "file:///home/me");
        assert_eq!(
            remote_val["params"]["textDocument"]["uri"],
            "file:///home/me/a.rs"
        );
        // Literal text and message fields MUST NOT be rewritten.
        assert_eq!(
            remote_val["params"]["textDocument"]["text"],
            "let s = \"vscode-remote://ssh-remote+box/do-not-touch\";"
        );
        assert_eq!(
            remote_val["params"]["message"],
            "see vscode-remote://ssh-remote+box/literal"
        );

        let inbound = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "targetUri": "file:///home/me/b.rs",
                "contents": "Hover mentioning file:///home/me/b.rs literally",
                "documentation": "Docs with file:///etc/hosts",
                "changes": {
                    "file:///c%3A/proj/lib.rs": [
                        { "newText": "const URL: &str = \"file:///stay/here\";" }
                    ]
                }
            }
        });
        let wb_bytes = to_workbench_uris(&serde_json::to_vec(&inbound).unwrap(), prefix);
        let wb_val: Value = serde_json::from_slice(&wb_bytes).unwrap();
        assert_eq!(
            wb_val["result"]["targetUri"],
            "vscode-remote://ssh-remote+box/home/me/b.rs"
        );
        assert_eq!(
            wb_val["result"]["contents"],
            "Hover mentioning file:///home/me/b.rs literally"
        );
        assert_eq!(
            wb_val["result"]["documentation"],
            "Docs with file:///etc/hosts"
        );
        let edits = wb_val["result"]["changes"]
            .get("vscode-remote://ssh-remote+box/c%3A/proj/lib.rs")
            .expect("translated changes map key");
        assert_eq!(
            edits[0]["newText"],
            "const URL: &str = \"file:///stay/here\";"
        );
    }

    #[test]
    fn handles_percent_encoded_authority_and_invalid_json_safely() {
        let prefix = "vscode-remote://wsl+Ubuntu";
        let payload = br#"{"uri":"vscode-remote://wsl%2BUbuntu/home/dev/x.rs","text":"vscode-remote://wsl%2BUbuntu/keep"}"#;
        let out: Value = serde_json::from_slice(&to_remote_uris(payload, prefix)).unwrap();
        assert_eq!(out["uri"], "file:///home/dev/x.rs");
        assert_eq!(out["text"], "vscode-remote://wsl%2BUbuntu/keep");

        let garbage = b"not valid json file:///must/stay";
        assert_eq!(to_workbench_uris(garbage, prefix), garbage.to_vec());
        assert_eq!(to_remote_uris(garbage, prefix), garbage.to_vec());
    }
}
