//! TCP port forwarding over the tunnel: a local listener whose connections are carried to
//! a port on the remote host.

use crate::mux::{ChannelReader, Mux};
use crate::protocol::RemoteError;
use serde_json::json;
use std::collections::BTreeSet;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// Ports in `/proc/net/tcp` or `/proc/net/tcp6` text that listen on a loopback or
/// wildcard address.
pub fn parse_proc_net_tcp(text: &str) -> Vec<u16> {
    const LISTEN: &str = "0A";
    const REACHABLE: [&str; 5] = [
        "00000000",
        "0100007F",
        "00000000000000000000000000000000",
        "00000000000000000000000001000000",
        "0000000000000000FFFF00000100007F",
    ];
    text.lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace().skip(1);
            let local = columns.next()?;
            let _remote = columns.next()?;
            if columns.next()? != LISTEN {
                return None;
            }
            let (address, port) = local.split_once(':')?;
            if !REACHABLE.contains(&address) {
                return None;
            }
            u16::from_str_radix(port, 16).ok().filter(|port| *port != 0)
        })
        .collect()
}

/// Ports listening on this machine, read from `/proc`; empty where there is none.
pub fn listening_ports() -> Vec<u16> {
    let ports: BTreeSet<u16> = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .flat_map(|text| parse_proc_net_tcp(&text))
        .collect();
    ports.into_iter().collect()
}

/// Tells which remote ports started or stopped listening since the connection was made.
#[derive(Debug, Default)]
pub struct PortWatcher {
    seen: Option<BTreeSet<u16>>,
}

impl PortWatcher {
    /// Returns `(appeared, gone)`. The first call only records what already listens.
    pub fn update(&mut self, listening: &[u16]) -> (Vec<u16>, Vec<u16>) {
        let now: BTreeSet<u16> = listening.iter().copied().collect();
        let Some(before) = self.seen.replace(now.clone()) else {
            return (Vec::new(), Vec::new());
        };
        (
            now.difference(&before).copied().collect(),
            before.difference(&now).copied().collect(),
        )
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_proc_net_tcp_lists_reachable_listeners_only() {
        let table = "\
  sl  local_address rem_address   st tx_queue
   0: 0100007F:0BB8 00000000:0000 0A 00000000
   1: 00000000:1F90 00000000:0000 0A 00000000
   2: 0100007F:C350 0100007F:0BB8 01 00000000
   3: 0500A8C0:0050 00000000:0000 0A 00000000
   4: 00000000000000000000000001000000:1435 00000000000000000000000000000000:0000 0A 0
";
        assert_eq!(parse_proc_net_tcp(table), vec![3000, 8080, 5173]);
    }

    #[test]
    fn test_port_watcher_reports_changes_after_the_first_look() {
        let mut watcher = PortWatcher::default();
        assert_eq!(watcher.update(&[22, 80]), (vec![], vec![]));
        assert_eq!(watcher.update(&[22, 80, 3000]), (vec![3000], vec![]));
        assert_eq!(watcher.update(&[22, 3000]), (vec![], vec![80]));
    }
}
