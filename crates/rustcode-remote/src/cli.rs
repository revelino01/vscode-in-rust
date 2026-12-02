//! Command-line entry point of the headless `rustcode-server`.
//!
//! ```text
//! rustcode-server --stdio                         # SSH / docker exec mode
//! rustcode-server --listen 127.0.0.1:0            # TCP mode (prints port + token)
//!                 [--connection-token <t> | --connection-token-file <f> | --without-connection-token]
//!                 [--node <path>] [--ext-host-entry <path>]
//! rustcode-server --version
//! ```

use crate::{RemoteServer, ServerConfig, SERVER_VERSION};
use std::io::Write;
use std::path::PathBuf;

const USAGE: &str = "Usage: rustcode-server (--stdio | --listen <host:port>) [options]

Options:
  --stdio                        Serve one connection over stdin/stdout (SSH, docker exec)
  --listen <host:port>           Serve TCP connections (port 0 picks a free port)
  --connection-token <token>     Token clients must present (TCP mode)
  --connection-token-file <f>    Read the token from a file
  --without-connection-token     Allow TCP connections without a token (unsafe)
  --fs-root <path>               Restrict remote fs.* operations to this root (repeatable)
  --node <path>                  Node.js binary for the remote extension host
  --ext-host-entry <path>        ext-host-js/rpc-bridge.js entry script
  --version                      Print version and exit
  --help                         Print this help";

#[derive(Debug, Default)]
struct Args {
    stdio: bool,
    listen: Option<String>,
    token: Option<String>,
    without_token: bool,
    node: Option<PathBuf>,
    entry: Option<PathBuf>,
    fs_roots: Vec<PathBuf>,
}

fn parse_args<I: Iterator<Item = String>>(argv: I) -> Result<Option<Args>, String> {
    let mut args = Args::default();
    let mut it = argv;
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} requires a value"));
        match arg.as_str() {
            "--version" | "-v" => {
                println!("rustcode-server {SERVER_VERSION}");
                return Ok(None);
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "--stdio" => args.stdio = true,
            "--listen" => args.listen = Some(value("--listen")?),
            "--connection-token" => args.token = Some(value("--connection-token")?),
            "--connection-token-file" => {
                let path = value("--connection-token-file")?;
                let token = std::fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read {path}: {e}"))?;
                args.token = Some(token.trim().to_string());
            }
            "--without-connection-token" => args.without_token = true,
            "--fs-root" => args.fs_roots.push(PathBuf::from(value("--fs-root")?)),
            "--node" => args.node = Some(PathBuf::from(value("--node")?)),
            "--ext-host-entry" => args.entry = Some(PathBuf::from(value("--ext-host-entry")?)),
            other => return Err(format!("unknown argument '{other}'\n\n{USAGE}")),
        }
    }
    if args.stdio == args.listen.is_some() {
        return Err(format!("exactly one of --stdio or --listen is required\n\n{USAGE}"));
    }
    Ok(Some(args))
}

fn generate_token() -> String {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ (u128::from(std::process::id()) << 64);
    let mut state = seed as u64 ^ (seed >> 64) as u64 ^ 0x9e37_79b9_7f4a_7c15;
    let mut out = String::new();
    for _ in 0..4 {
        // splitmix64
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        out.push_str(&format!("{z:016x}"));
    }
    out
}

/// Run `rustcode-server` with `std::env::args()` and return the process exit code.
pub fn run_from_env() -> i32 {
    run(std::env::args().skip(1))
}

/// Run `rustcode-server` with explicit arguments (without argv[0]).
pub fn run<I: Iterator<Item = String>>(argv: I) -> i32 {
    let args = match parse_args(argv) {
        Ok(Some(args)) => args,
        Ok(None) => return 0,
        Err(msg) => {
            eprintln!("{msg}");
            return 2;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("failed to start runtime: {e}");
            return 1;
        }
    };
    let mut config = ServerConfig {
        connection_token: args.token.clone(),
        node_binary: args.node.clone(),
        ext_host_entry: args.entry.clone(),
        fs_roots: args.fs_roots.clone(),
    };
    runtime.block_on(async move {
        if args.stdio {
            // stdout carries the tunnel; logs go to stderr only.
            RemoteServer::new(config).serve_stdio().await;
            return 0;
        }
        let addr = args.listen.unwrap_or_default();
        if config.connection_token.is_none() && !args.without_token {
            config.connection_token = Some(generate_token());
        }
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("cannot listen on {addr}: {e}");
                return 1;
            }
        };
        let local = listener
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or(addr.clone());
        {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "rustcode-server {SERVER_VERSION} listening on {local}");
            if let Some(token) = &config.connection_token {
                let _ = writeln!(out, "connection-token: {token}");
            }
            let _ = out.flush();
        }
        match RemoteServer::new(config).serve_tcp(listener).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("server error: {e}");
                1
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> std::vec::IntoIter<String> {
        list.iter().map(|s| s.to_string()).collect::<Vec<_>>().into_iter()
    }

    #[test]
    fn parses_modes_and_rejects_bad_combinations() {
        let a = parse_args(args(&["--stdio", "--node", "/n"])).unwrap().unwrap();
        assert!(a.stdio);
        assert_eq!(a.node, Some(PathBuf::from("/n")));
        let a = parse_args(args(&["--listen", "127.0.0.1:0", "--connection-token", "t"]))
            .unwrap()
            .unwrap();
        assert_eq!(a.listen.as_deref(), Some("127.0.0.1:0"));
        assert_eq!(a.token.as_deref(), Some("t"));
        assert!(parse_args(args(&[])).is_err());
        assert!(parse_args(args(&["--stdio", "--listen", "x"])).is_err());
        assert!(parse_args(args(&["--bogus"])).is_err());
        assert!(parse_args(args(&["--listen"])).is_err());
        assert!(parse_args(args(&["--version"])).unwrap().is_none());
        assert_eq!(run(args(&["--help"])), 0);
        assert_eq!(run(args(&["--nope"])), 2);
    }

    #[test]
    fn generated_tokens_are_long_and_distinct() {
        let a = generate_token();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = generate_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }
}
