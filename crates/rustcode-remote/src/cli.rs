//! Command-line entry point of the headless `rustcode-server`.
//!
//! ```text
//! rustcode-server --stdio                         # SSH / WSL / docker exec mode
//! rustcode-server --listen 127.0.0.1:0            # TCP mode (CSPRNG 256-bit token)
//!                 [--tls-cert <pem> --tls-key <pem> | --tls-self-signed]
//!                 [--connection-token <t> | --connection-token-file <f> | --without-connection-token]
//!                 [--extensions-dir <path>] [--fs-root <path>]
//!                 [--node <path>] [--ext-host-entry <path>]
//! rustcode-server --ssh-askpass <prompt>          # Internal authenticated SSH_ASKPASS helper
//! rustcode-server --version
//! ```

#![forbid(unsafe_code)]

use crate::tls::{
    build_tls_acceptor, extract_bind_host, generate_connection_token, is_loopback_bind_addr,
    TlsServerConfig,
};
use crate::{RemoteServer, ServerConfig, SERVER_VERSION};
use std::io::Write;
use std::path::PathBuf;

const USAGE: &str = "Usage: rustcode-server (--stdio | --listen <host:port>) [options]

Options:
  --stdio                             Serve one connection over stdin/stdout (SSH, WSL, docker exec)
  --listen <host:port>                Serve TCP connections (port 0 picks a free port; non-loopback requires TLS)
  --tls-cert <path>                   PEM-encoded TLS certificate chain (requires --tls-key)
  --tls-key <path>                    PEM-encoded TLS private key (requires --tls-cert)
  --tls-self-signed                   Generate an ephemeral self-signed Ed25519 TLS certificate
  --without-tls-i-know-what-im-doing  Allow plaintext --listen on non-loopback addresses (unsafe)
  --connection-token <token>          Token clients must present (TCP/TLS mode)
  --connection-token-file <f>         Read the token from a file
  --without-connection-token          Allow TCP connections without a token (unsafe)
  --extensions-dir <path>             Directory for remote extension installations
  --fs-root <path>                    Restrict remote fs.* operations to this root (repeatable)
  --node <path>                       Node.js binary for the remote extension host
  --ext-host-entry <path>             ext-host-js/rpc-bridge.js entry script
  --ssh-askpass <prompt>              Answer an OpenSSH SSH_ASKPASS prompt via local broker
  --version                           Print version and exit
  --help                              Print this help";

#[derive(Debug, Default)]
struct Args {
    stdio: bool,
    listen: Option<String>,
    tls_cert: Option<PathBuf>,
    tls_key: Option<PathBuf>,
    tls_self_signed: bool,
    without_tls_unsafe: bool,
    token: Option<String>,
    without_token: bool,
    extensions_dir: Option<PathBuf>,
    node: Option<PathBuf>,
    entry: Option<PathBuf>,
    fs_roots: Vec<PathBuf>,
    ssh_askpass: Option<String>,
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
            "--ssh-askpass" => {
                let prompt = it.collect::<Vec<_>>().join(" ");
                args.ssh_askpass = Some(prompt);
                return Ok(Some(args));
            }
            "--stdio" => args.stdio = true,
            "--listen" => args.listen = Some(value("--listen")?),
            "--tls-cert" => args.tls_cert = Some(PathBuf::from(value("--tls-cert")?)),
            "--tls-key" => args.tls_key = Some(PathBuf::from(value("--tls-key")?)),
            "--tls-self-signed" => args.tls_self_signed = true,
            "--without-tls-i-know-what-im-doing" => args.without_tls_unsafe = true,
            "--connection-token" => args.token = Some(value("--connection-token")?),
            "--connection-token-file" => {
                let path = value("--connection-token-file")?;
                let token = std::fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read {path}: {e}"))?;
                args.token = Some(token.trim().to_string());
            }
            "--without-connection-token" => args.without_token = true,
            "--extensions-dir" => {
                args.extensions_dir = Some(PathBuf::from(value("--extensions-dir")?))
            }
            "--fs-root" => args.fs_roots.push(PathBuf::from(value("--fs-root")?)),
            "--node" => args.node = Some(PathBuf::from(value("--node")?)),
            "--ext-host-entry" => args.entry = Some(PathBuf::from(value("--ext-host-entry")?)),
            other => return Err(format!("unknown argument '{other}'\n\n{USAGE}")),
        }
    }
    if args.stdio == args.listen.is_some() {
        return Err(format!(
            "exactly one of --stdio or --listen is required\n\n{USAGE}"
        ));
    }
    if args.tls_cert.is_some() != args.tls_key.is_some() {
        return Err("--tls-cert and --tls-key must both be provided together".to_string());
    }
    if args.tls_self_signed && args.tls_cert.is_some() {
        return Err("--tls-self-signed cannot be combined with --tls-cert/--tls-key".to_string());
    }
    let has_tls = args.tls_self_signed || args.tls_cert.is_some();
    if let Some(addr) = &args.listen {
        if !has_tls && !is_loopback_bind_addr(addr) && !args.without_tls_unsafe {
            return Err(format!(
                "refusing insecure plaintext --listen on non-loopback address '{addr}': \
                 pass --tls-cert <pem> --tls-key <pem>, --tls-self-signed, bind to loopback \
                 (127.0.0.1 / [::1]), or explicitly opt out with --without-tls-i-know-what-im-doing"
            ));
        }
    }
    Ok(Some(args))
}

fn generate_token() -> Result<String, String> {
    generate_connection_token().map_err(|e| e.to_string())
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
    if let Some(prompt) = args.ssh_askpass {
        return crate::ssh::run_askpass_helper(&prompt);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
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
        extensions_dir: args.extensions_dir.clone(),
    };
    runtime.block_on(async move {
        if args.stdio {
            // stdout carries the tunnel; logs go to stderr only.
            RemoteServer::new(config).serve_stdio().await;
            return 0;
        }
        let addr = args.listen.unwrap_or_default();
        if config.connection_token.is_none() && !args.without_token {
            match generate_token() {
                Ok(tok) => config.connection_token = Some(tok),
                Err(e) => {
                    eprintln!("failed to generate CSPRNG connection token: {e}");
                    return 1;
                }
            }
        }

        let tls_setup = if let (Some(cert_path), Some(key_path)) = (args.tls_cert, args.tls_key) {
            match build_tls_acceptor(&TlsServerConfig::PemFiles {
                cert_path,
                key_path,
            }) {
                Ok(pair) => Some(pair),
                Err(e) => {
                    eprintln!("failed to configure TLS: {e}");
                    return 2;
                }
            }
        } else if args.tls_self_signed {
            let sans = extract_bind_host(&addr).into_iter().collect();
            match build_tls_acceptor(&TlsServerConfig::SelfSigned { sans }) {
                Ok(pair) => Some(pair),
                Err(e) => {
                    eprintln!("failed to generate self-signed TLS certificate: {e}");
                    return 1;
                }
            }
        } else {
            None
        };

        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("cannot listen on {addr}: {e}");
                return 1;
            }
        };
        let local_sock = listener.local_addr().ok();
        let local = local_sock
            .map(|a| a.to_string())
            .unwrap_or_else(|| addr.clone());
        // Defense-in-depth: re-check the resolved bound socket address against loopback.
        if tls_setup.is_none()
            && !args.without_tls_unsafe
            && local_sock.is_some_and(|s| !s.ip().is_loopback())
        {
            eprintln!(
                "refusing plaintext --listen on resolved non-loopback address {local} without TLS"
            );
            return 2;
        }
        {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "rustcode-server {SERVER_VERSION} listening on {local}");
            if let Some(token) = &config.connection_token {
                let _ = writeln!(out, "connection-token: {token}");
            }
            if let Some((_, fp)) = &tls_setup {
                let _ = writeln!(out, "tls: enabled");
                let _ = writeln!(out, "tls-fingerprint-sha256: {fp}");
            }
            let _ = out.flush();
        }
        let server = RemoteServer::new(config);
        let res = match tls_setup {
            Some((acceptor, _)) => server.serve_tcp_tls(listener, acceptor).await,
            None => server.serve_tcp(listener).await,
        };
        match res {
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
        list.iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn parses_modes_and_rejects_bad_combinations() {
        let a = parse_args(args(&["--stdio", "--node", "/n"]))
            .unwrap()
            .unwrap();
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
    fn refuses_plaintext_non_loopback_listen_without_tls_or_explicit_opt_out() {
        assert!(parse_args(args(&["--listen", "0.0.0.0:8443"])).is_err());
        assert!(parse_args(args(&["--listen", "[::]:8443"])).is_err());
        assert!(parse_args(args(&["--listen", "192.168.1.5:8443"])).is_err());
        assert_eq!(run(args(&["--listen", "0.0.0.0:8443"])), 2);

        // Allowed with --tls-self-signed or --tls-cert + --tls-key or explicit opt-out.
        assert!(parse_args(args(&["--listen", "0.0.0.0:8443", "--tls-self-signed"])).is_ok());
        assert!(parse_args(args(&[
            "--listen",
            "0.0.0.0:8443",
            "--tls-cert",
            "c.pem",
            "--tls-key",
            "k.pem"
        ]))
        .is_ok());
        assert!(parse_args(args(&[
            "--listen",
            "0.0.0.0:8443",
            "--without-tls-i-know-what-im-doing"
        ]))
        .is_ok());

        // Mismatched/conflicting TLS flags rejected.
        assert!(parse_args(args(&["--listen", "127.0.0.1:0", "--tls-cert", "c.pem"])).is_err());
        assert!(parse_args(args(&[
            "--listen",
            "127.0.0.1:0",
            "--tls-self-signed",
            "--tls-cert",
            "c.pem",
            "--tls-key",
            "k.pem"
        ]))
        .is_err());
    }

    #[test]
    fn generated_tokens_use_csprng_and_are_distinct_without_sleeping() {
        let a = generate_token().unwrap();
        let b = generate_token().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}
