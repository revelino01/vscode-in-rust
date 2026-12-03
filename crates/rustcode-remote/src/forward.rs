//! TCP port forwarding over the tunnel: a local listener whose connections are carried to
//! a port on the remote host.

use crate::mux::{ChannelReader, Mux};
use crate::protocol::RemoteError;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// A local port that tunnels to a remote port. Dropping it stops listening.
#[derive(Debug)]
pub struct PortForward {
    pub local_port: u16,
    pub remote_port: u16,
    task: JoinHandle<()>,
}

impl Drop for PortForward {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Copy bytes both ways between a socket and a channel until both sides finish.
pub(crate) async fn pipe_tcp(mux: Mux, channel: u32, mut inbound: ChannelReader, stream: TcpStream) {
    let (mut read, mut write) = stream.into_split();
    let to_tunnel = async {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if mux.send_data(channel, &buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = mux.send_eof(channel);
    };
    let from_tunnel = async {
        while let Some(chunk) = inbound.read_chunk().await {
            if write.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = write.shutdown().await;
    };
    tokio::select! {
        _ = async { tokio::join!(to_tunnel, from_tunnel) } => {}
        _ = mux.closed() => {}
    }
    mux.close_channel(channel);
}

/// Listen on `remote_port` locally (or any free port when it is taken) and forward every
/// connection to `remote_port` on the remote host.
pub async fn forward_port(mux: Mux, remote_port: u16) -> Result<PortForward, RemoteError> {
    let listener = match TcpListener::bind(("127.0.0.1", remote_port)).await {
        Ok(listener) => listener,
        Err(_) => TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| RemoteError::from_io(&e, "listen on a local port"))?,
    };
    let local_port = listener
        .local_addr()
        .map_err(|e| RemoteError::from_io(&e, "listen on a local port"))?
        .port();
    let task = tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                _ = mux.closed() => break,
            };
            let Ok((stream, _)) = accepted else {
                break;
            };
            let mux = mux.clone();
            tokio::spawn(async move {
                let (channel, inbound) = mux.open_channel();
                let params = json!({ "channel": channel, "port": remote_port });
                if mux.request("tcp.connect", params).await.is_ok() {
                    pipe_tcp(mux, channel, inbound, stream).await;
                } else {
                    mux.close_channel(channel);
                }
            });
        }
    });
    Ok(PortForward {
        local_port,
        remote_port,
        task,
    })
}
