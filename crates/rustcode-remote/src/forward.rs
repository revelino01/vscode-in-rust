//! TCP port forwarding over the tunnel and cross-platform listening-port auto-detection
//! (Linux `/proc/net/tcp{,6}`, macOS `lsof`/`netstat`, Windows `netstat -ano`), with ephemeral /
//! ignored port filtering and `portsAttributes` `onAutoForward` policy evaluation.

#![forbid(unsafe_code)]

use crate::devcontainer::{
    resolve_port_attributes, OnAutoForward, PortAttributes, ResolvedPortAttributes,
};
use crate::mux::{ChannelReader, Mux};
use crate::protocol::RemoteError;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// Default start of IANA / Windows / macOS dynamic ephemeral TCP port range.
pub const DEFAULT_EPHEMERAL_PORT_START: u16 = 49152;

/// Detailed record for a listening port discovered on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedPort {
    pub port: u16,
    pub pid: Option<u32>,
    pub process_name: Option<String>,
}

/// Filter controlling which newly listening ports are eligible for auto-forwarding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortFilterConfig {
    /// Exclude ports `>= ephemeral_start` (set to `None` to allow all ports).
    pub ephemeral_start: Option<u16>,
    /// Explicit set of ports never auto-forwarded (default includes SSH port 22).
    pub ignored_ports: BTreeSet<u16>,
    /// Minimum port eligible for auto-forwarding (default 1).
    pub min_port: u16,
}

impl Default for PortFilterConfig {
    fn default() -> Self {
        Self {
            ephemeral_start: Some(DEFAULT_EPHEMERAL_PORT_START),
            ignored_ports: BTreeSet::from([22]),
            min_port: 1,
        }
    }
}

impl PortFilterConfig {
    pub fn should_ignore(&self, port: u16) -> bool {
        if port == 0 || port < self.min_port {
            return true;
        }
        if self.ignored_ports.contains(&port) {
            return true;
        }
        if self.ephemeral_start.is_some_and(|start| port >= start) {
            return true;
        }
        false
    }
}

/// Concrete auto-forward action produced after applying [`PortFilterConfig`] and
/// `portsAttributes` / `otherPortsAttributes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortAutoForwardDecision {
    pub port: u16,
    pub should_forward: bool,
    pub action: OnAutoForward,
    pub attributes: ResolvedPortAttributes,
}

/// Check whether an IP/host token refers to loopback or wildcard (reachable via `localhost`).
fn is_reachable_bind_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    matches!(
        trimmed,
        "*" | "0.0.0.0" | "::" | "::1" | "127.0.0.1" | "::ffff:127.0.0.1" | "::ffff:0.0.0.0" | "localhost"
    ) || trimmed.starts_with("127.")
}

/// Ports in `/proc/net/tcp` or `/proc/net/tcp6` text that listen on a loopback or
/// wildcard address.
pub fn parse_proc_net_tcp(text: &str) -> Vec<u16> {
    const LISTEN: &str = "0A";
    const REACHABLE: [&str; 6] = [
        "00000000",
        "0100007F",
        "00000000000000000000000000000000",
        "00000000000000000000000001000000",
        "0000000000000000FFFF00000100007F",
        "0000000000000000FFFF000000000000",
    ];
    text.lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace().skip(1);
            let local = columns.next()?;
            let _remote = columns.next()?;
            if !columns.next()?.eq_ignore_ascii_case(LISTEN) {
                return None;
            }
            let (address, port) = local.split_once(':')?;
            let addr_upper = address.to_ascii_uppercase();
            if !REACHABLE.contains(&addr_upper.as_str()) {
                return None;
            }
            u16::from_str_radix(port, 16).ok().filter(|port| *port != 0)
        })
        .collect()
}

/// Parse macOS / BSD `lsof -nP -iTCP -sTCP:LISTEN` output into deduplicated listening ports
/// (plus process name & PID).
pub fn parse_lsof_tcp_detailed(text: &str) -> Vec<DetectedPort> {
    let mut by_port: BTreeMap<u16, DetectedPort> = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("COMMAND") {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 9 {
            continue;
        }
        let proc_name = cols[0].to_string();
        let pid = cols[1].parse::<u32>().ok();
        let (addr_token, is_listen) = if cols.last().copied() == Some("(LISTEN)") && cols.len() >= 10
        {
            (cols[cols.len() - 2], true)
        } else {
            (cols[cols.len() - 1], trimmed.contains("(LISTEN)"))
        };
        if !is_listen {
            continue;
        }
        let Some((host, port_str)) = addr_token.rsplit_once(':') else {
            continue;
        };
        if !is_reachable_bind_host(host) {
            continue;
        }
        let Ok(port) = port_str.parse::<u16>() else {
            continue;
        };
        if port == 0 {
            continue;
        }
        by_port.entry(port).or_insert(DetectedPort {
            port,
            pid,
            process_name: Some(proc_name),
        });
    }
    by_port.into_values().collect()
}

/// Parse macOS `lsof -nP -iTCP -sTCP:LISTEN` output into sorted, deduplicated ports.
pub fn parse_lsof_tcp(text: &str) -> Vec<u16> {
    parse_lsof_tcp_detailed(text)
        .into_iter()
        .map(|d| d.port)
        .collect()
}

/// Parse macOS / BSD `netstat -an -p tcp` output (e.g. `127.0.0.1.3000`, `*.8080`, `::1.5173`).
pub fn parse_macos_netstat(text: &str) -> Vec<u16> {
    let mut ports = BTreeSet::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 6 {
            continue;
        }
        let proto = cols[0].to_ascii_lowercase();
        if !proto.starts_with("tcp") {
            continue;
        }
        if !cols.iter().any(|c| c.eq_ignore_ascii_case("LISTEN")) {
            continue;
        }
        let local = cols[3];
        let Some((host, port_str)) = local.rsplit_once('.') else {
            continue;
        };
        let normalized_host = if host == "*" || host == "*:*" {
            "*"
        } else {
            host
        };
        if !is_reachable_bind_host(normalized_host) {
            continue;
        }
        if let Some(port) = port_str.parse::<u16>().ok().filter(|&p| p != 0) {
            ports.insert(port);
        }
    }
    ports.into_iter().collect()
}

/// Parse Windows `netstat -ano` (`-p TCP` / `-p TCPv6`) output into deduplicated listening ports
/// with owning PIDs.
pub fn parse_windows_netstat_detailed(text: &str) -> Vec<DetectedPort> {
    let mut by_port: BTreeMap<u16, DetectedPort> = BTreeMap::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        if !cols[0].eq_ignore_ascii_case("TCP") {
            continue;
        }
        if !cols[3].eq_ignore_ascii_case("LISTENING") {
            continue;
        }
        let local = cols[1];
        let Some((host, port_str)) = local.rsplit_once(':') else {
            continue;
        };
        if !is_reachable_bind_host(host) {
            continue;
        }
        let Ok(port) = port_str.parse::<u16>() else {
            continue;
        };
        if port == 0 {
            continue;
        }
        let pid = cols.get(4).and_then(|s| s.parse::<u32>().ok());
        by_port.entry(port).or_insert(DetectedPort {
            port,
            pid,
            process_name: None,
        });
    }
    by_port.into_values().collect()
}

/// Parse Windows `netstat -ano` output into sorted, deduplicated listening ports.
pub fn parse_windows_netstat(text: &str) -> Vec<u16> {
    parse_windows_netstat_detailed(text)
        .into_iter()
        .map(|d| d.port)
        .collect()
}

/// Filter raw listening ports by removing duplicates, ignored ports, and ephemeral ports.
pub fn filter_auto_forward_ports(ports: &[u16], filter: &PortFilterConfig) -> Vec<u16> {
    ports
        .iter()
        .copied()
        .filter(|&p| !filter.should_ignore(p))
        .collect::<BTreeSet<u16>>()
        .into_iter()
        .collect()
}

/// Evaluate `portsAttributes` and `otherPortsAttributes` along with [`PortFilterConfig`] for
/// a newly detected listening port.
pub fn evaluate_port_auto_forward(
    port: u16,
    process_name: Option<&str>,
    ports_attributes: &BTreeMap<String, PortAttributes>,
    other_ports_attributes: Option<&PortAttributes>,
    filter: &PortFilterConfig,
) -> PortAutoForwardDecision {
    let has_explicit_attr = ports_attributes.keys().any(|k| {
        let t = k.trim();
        t == port.to_string()
            || t.rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
                == Some(port)
    });
    let attributes =
        resolve_port_attributes(ports_attributes, other_ports_attributes, port, process_name);
    // Explicitly configured exact ports bypass the ephemeral range filter (but still respect `ignore`).
    if !has_explicit_attr && filter.should_ignore(port) {
        return PortAutoForwardDecision {
            port,
            should_forward: false,
            action: OnAutoForward::Ignore,
            attributes,
        };
    }
    let should_forward = attributes.on_auto_forward != OnAutoForward::Ignore;
    PortAutoForwardDecision {
        port,
        should_forward,
        action: attributes.on_auto_forward,
        attributes,
    }
}

/// Ports listening on loopback or wildcard on this machine (Linux `/proc/net/tcp{,6}`,
/// macOS `lsof` / `netstat`, Windows `netstat -ano`). Deduplicated and sorted.
pub fn listening_ports() -> Vec<u16> {
    #[cfg(target_os = "linux")]
    {
        let ports: BTreeSet<u16> = ["/proc/net/tcp", "/proc/net/tcp6"]
            .iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .flat_map(|text| parse_proc_net_tcp(&text))
            .collect();
        ports.into_iter().collect()
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("lsof")
            .args(["-nP", "-iTCP", "-sTCP:LISTEN"])
            .output()
        {
            if out.status.success() {
                return parse_lsof_tcp(&String::from_utf8_lossy(&out.stdout));
            }
        }
        if let Ok(out) = std::process::Command::new("netstat")
            .args(["-an", "-p", "tcp"])
            .output()
        {
            if out.status.success() {
                return parse_macos_netstat(&String::from_utf8_lossy(&out.stdout));
            }
        }
        Vec::new()
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut ports = BTreeSet::new();
        for proto in ["TCP", "TCPv6"] {
            if let Ok(out) = std::process::Command::new("netstat")
                .args(["-ano", "-p", proto])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                if out.status.success() {
                    ports.extend(parse_windows_netstat(&String::from_utf8_lossy(&out.stdout)));
                }
            }
        }
        ports.into_iter().collect()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Vec::new()
    }
}

/// Tells which remote ports started or stopped listening since the connection was made, and
/// tracks `openBrowserOnce` notifications.
#[derive(Debug, Default)]
pub struct PortWatcher {
    seen: Option<BTreeSet<u16>>,
    browser_opened_once: BTreeSet<u16>,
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

    /// Update with policy filtering and `portsAttributes` resolution, returning decisions for
    /// newly appeared ports alongside ports that stopped listening.
    pub fn update_with_policy(
        &mut self,
        listening: &[DetectedPort],
        ports_attributes: &BTreeMap<String, PortAttributes>,
        other_ports_attributes: Option<&PortAttributes>,
        filter: &PortFilterConfig,
    ) -> (Vec<PortAutoForwardDecision>, Vec<u16>) {
        let raw_ports: Vec<u16> = listening.iter().map(|d| d.port).collect();
        let (appeared, gone) = self.update(&raw_ports);
        let proc_map: BTreeMap<u16, &str> = listening
            .iter()
            .filter_map(|d| d.process_name.as_deref().map(|n| (d.port, n)))
            .collect();
        let decisions = appeared
            .into_iter()
            .map(|port| {
                let mut d = evaluate_port_auto_forward(
                    port,
                    proc_map.get(&port).copied(),
                    ports_attributes,
                    other_ports_attributes,
                    filter,
                );
                if d.action == OnAutoForward::OpenBrowserOnce
                    && !self.browser_opened_once.insert(port)
                {
                    d.action = OnAutoForward::Silent;
                }
                d
            })
            .collect();
        (decisions, gone)
    }

    /// Whether `port` should trigger a browser open for `OnAutoForward::OpenBrowserOnce`.
    pub fn claim_open_browser_once(&mut self, port: u16) -> bool {
        self.browser_opened_once.insert(port)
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
    forward_port_with_options(mux, remote_port, false).await
}

/// Forward `remote_port`, failing if `require_local_port` is `true` and `127.0.0.1:<remote_port>`
/// cannot be bound exclusively.
pub async fn forward_port_with_options(
    mux: Mux,
    remote_port: u16,
    require_local_port: bool,
) -> Result<PortForward, RemoteError> {
    let listener = match TcpListener::bind(("127.0.0.1", remote_port)).await {
        Ok(listener) => listener,
        Err(e) if require_local_port => {
            return Err(RemoteError::from_io(
                &e,
                &format!("requireLocalPort: cannot bind 127.0.0.1:{remote_port}"),
            ))
        }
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
    fn parses_macos_lsof_and_netstat() {
        let lsof = "\
COMMAND   PID USER   FD   TYPE DEVICE SIZE/OFF NODE NAME
node    12345  dev   22u  IPv4 0x1234      0t0  TCP 127.0.0.1:3000 (LISTEN)
vite    12346  dev   23u  IPv6 0x1235      0t0  TCP [::1]:5173 (LISTEN)
nginx     400 root    6u  IPv4 0x1236      0t0  TCP *:8080 (LISTEN)
lan       500  dev    7u  IPv4 0x1237      0t0  TCP 192.168.1.5:9000 (LISTEN)
client    600  dev    8u  IPv4 0x1238      0t0  TCP 127.0.0.1:50000->127.0.0.1:3000 (ESTABLISHED)
";
        let detailed = parse_lsof_tcp_detailed(lsof);
        assert_eq!(
            detailed.iter().map(|d| d.port).collect::<Vec<_>>(),
            vec![3000, 5173, 8080]
        );
        assert_eq!(detailed[0].pid, Some(12345));
        assert_eq!(detailed[0].process_name.as_deref(), Some("node"));

        let netstat = "\
Active Internet connections (including servers)
Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)
tcp4       0      0  127.0.0.1.3000         *.*                    LISTEN
tcp46      0      0  *.8080                 *.*                    LISTEN
tcp6       0      0  ::1.5173               *.*                    LISTEN
tcp4       0      0  10.0.0.2.443           *.*                    LISTEN
tcp4       0      0  127.0.0.1.51234        127.0.0.1.3000         ESTABLISHED
";
        assert_eq!(parse_macos_netstat(netstat), vec![3000, 5173, 8080]);
    }

    #[test]
    fn parses_windows_netstat_ano_ipv4_and_ipv6() {
        let table = "\
Active Connections

  Proto  Local Address          Foreign Address        State           PID
  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       900
  TCP    127.0.0.1:3000         0.0.0.0:0              LISTENING       4242
  TCP    127.0.0.1:3000         0.0.0.0:0              LISTENING       4242
  TCP    192.168.1.20:445       0.0.0.0:0              LISTENING       4
  TCP    127.0.0.1:55001        127.0.0.1:3000         ESTABLISHED     4242
  TCP    [::]:8080              [::]:0                 LISTENING       7777
  TCP    [::1]:5173             [::]:0                 LISTENING       8888
";
        let detailed = parse_windows_netstat_detailed(table);
        assert_eq!(
            detailed.iter().map(|d| d.port).collect::<Vec<_>>(),
            vec![135, 3000, 5173, 8080]
        );
        assert_eq!(detailed[1].pid, Some(4242));
        assert_eq!(parse_windows_netstat(table), vec![135, 3000, 5173, 8080]);
    }

    #[test]
    fn test_port_watcher_reports_changes_and_applies_policy() {
        let mut watcher = PortWatcher::default();
        assert_eq!(watcher.update(&[22, 80]), (vec![], vec![]));
        assert_eq!(watcher.update(&[22, 80, 3000]), (vec![3000], vec![]));
        assert_eq!(watcher.update(&[22, 3000]), (vec![], vec![80]));

        let filter = PortFilterConfig::default();
        assert_eq!(
            filter_auto_forward_ports(&[22, 3000, 3000, 55000, 8080], &filter),
            vec![3000, 8080]
        );

        let mut attrs = BTreeMap::new();
        attrs.insert(
            "3000".to_string(),
            PortAttributes {
                label: Some("Frontend".into()),
                on_auto_forward: Some(OnAutoForward::OpenBrowserOnce),
                ..Default::default()
            },
        );
        attrs.insert(
            "55123".to_string(),
            PortAttributes {
                label: Some("Explicit High".into()),
                on_auto_forward: Some(OnAutoForward::Notify),
                ..Default::default()
            },
        );

        let mut pw = PortWatcher::default();
        let (init, _) = pw.update_with_policy(&[], &attrs, None, &filter);
        assert!(init.is_empty());

        let (dec1, _) = pw.update_with_policy(
            &[
                DetectedPort {
                    port: 3000,
                    pid: Some(1),
                    process_name: Some("node".into()),
                },
                DetectedPort {
                    port: 55000,
                    pid: Some(2),
                    process_name: None,
                },
                DetectedPort {
                    port: 55123,
                    pid: Some(3),
                    process_name: None,
                },
            ],
            &attrs,
            None,
            &filter,
        );
        assert_eq!(dec1.len(), 3);
        assert!(dec1[0].should_forward);
        assert_eq!(dec1[0].action, OnAutoForward::OpenBrowserOnce);
        assert!(!dec1[1].should_forward); // ephemeral filtered out
        assert!(dec1[2].should_forward); // explicit port overrides ephemeral filter

        // Stop and restart port 3000 -> OpenBrowserOnce downgrades to Silent the second time.
        let (_, gone) = pw.update_with_policy(&[], &attrs, None, &filter);
        assert_eq!(gone, vec![3000, 55000, 55123]);
        let (dec2, _) = pw.update_with_policy(
            &[DetectedPort {
                port: 3000,
                pid: Some(4),
                process_name: Some("node".into()),
            }],
            &attrs,
            None,
            &filter,
        );
        assert_eq!(dec2[0].action, OnAutoForward::Silent);
    }
}
