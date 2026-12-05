//! Loopback end-to-end tests: a real `rustcode-server` (in-process over a duplex
//! pipe, as a `--stdio` child process, and in `--listen` TCP mode) serving the
//! remote filesystem, exec, processes, PTY terminals, LSP and the extension host.

use rustcode_ext_host::rpc::{RpcBridge, RpcWireFormat};
use rustcode_ext_host::{LanguageFeatureBridge, ProviderRegistry};
use rustcode_protocols::lsp::LspClientManager;
use rustcode_remote::transport::local_server_spec;
use rustcode_remote::{
    open_transport, RemoteAuthority, RemoteClient, RemoteCommand, RemoteError, RemoteExtHostOptions,
    RemoteFileChangeType, RemoteFileType, RemotePtyOptions, RemoteServer, RemoteSettings,
    ServerConfig, TransportSpec, PROTOCOL_VERSION,
};
use rustcode_terminal::PtyBackend;
use serde_json::json;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rustcode-remote-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .map(rustcode_platform::fs::strip_windows_verbatim_prefix)
        .unwrap()
}

fn server_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rustcode-server"))
}

fn p(path: &Path) -> String {
    path.display().to_string()
}

async fn in_process_client(config: ServerConfig, token: Option<&str>) -> Result<RemoteClient, RemoteError> {
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let session = RemoteServer::new(config).serve(sr, sw);
    tokio::spawn(session.wait());
    let (cr, cw) = tokio::io::split(client_io);
    RemoteClient::connect_io(cr, cw, token).await
}

fn node_available() -> bool {
    std::process::Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn forwarded_port_reaches_a_service_on_the_remote_host() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // An echo service standing in for one running on the remote host.
    let service = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let remote_port = service.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = service.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = socket.split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });

    let client = in_process_client(ServerConfig::default(), None).await.unwrap();
    let forward = rustcode_remote::forward_port(client.mux().clone(), remote_port)
        .await
        .unwrap();
    // The service already holds `remote_port`, so another local port is used.
    assert_eq!(forward.remote_port, remote_port);
    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", forward.local_port))
        .await
        .unwrap();
    socket.write_all(b"ping").await.unwrap();
    let mut reply = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), socket.read_exact(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&reply, b"ping");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn server_reports_listening_ports() {
    let service = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = service.local_addr().unwrap().port();
    let client = in_process_client(ServerConfig::default(), None).await.unwrap();
    assert!(client.listening_ports().await.unwrap().contains(&port));
}

#[tokio::test]
async fn handshake_reports_server_info_and_enforces_token() {
    let client = in_process_client(ServerConfig::default(), None).await.unwrap();
    let info = client.info();
    assert_eq!(info.protocol_version, PROTOCOL_VERSION);
    assert_eq!(info.os, std::env::consts::OS);
    assert!(!info.default_shell.is_empty());
    assert!(client.ping().await.unwrap() < Duration::from_secs(5));

    let secured = ServerConfig {
        connection_token: Some("s3cret".into()),
        ..Default::default()
    };
    let err = in_process_client(secured.clone(), Some("wrong")).await.unwrap_err();
    assert_eq!(err.code, RemoteError::UNAUTHORIZED);
    assert!(in_process_client(secured, Some("s3cret")).await.is_ok());
}

#[tokio::test]
async fn requests_before_hello_are_rejected() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let _session = RemoteServer::new(ServerConfig::default()).serve(sr, sw);
    let (cr, cw) = tokio::io::split(client_io);
    let mux = rustcode_remote::Mux::start(cr, cw, rustcode_remote::MuxRole::Client, None);
    let err = mux.request("fs.stat", json!({"path": "."})).await.unwrap_err();
    assert_eq!(err.code, RemoteError::UNAUTHORIZED);
}

#[tokio::test]
async fn remote_filesystem_provider_roundtrip() {
    let client = in_process_client(ServerConfig::default(), None).await.unwrap();
    let fs = client.fs();
    let root = temp_dir("fs");
    let file = root.join("src").join("main.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();

    fs.write_file(&p(&file), b"fn main() {}\n", true, true).await.unwrap();
    assert_eq!(fs.read_to_string(&p(&file)).await.unwrap(), "fn main() {}\n");
    let stat = fs.stat(&p(&file)).await.unwrap();
    assert_eq!(stat.file_type, RemoteFileType::File);
    assert_eq!(stat.size, 13);

    // create=false on a missing file, overwrite=false on an existing file
    let missing = root.join("nope.txt");
    assert!(fs.write_file(&p(&missing), b"x", false, true).await.unwrap_err().is_not_found());
    assert_eq!(
        fs.write_file(&p(&file), b"x", true, false).await.unwrap_err().code,
        RemoteError::EXISTS
    );

    // binary payloads larger than one data chunk
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let big_path = root.join("big.bin");
    fs.write_file(&p(&big_path), &big, true, true).await.unwrap();
    assert_eq!(fs.read_file(&p(&big_path)).await.unwrap(), big);

    fs.create_dir(&p(&root.join("a/b/c"))).await.unwrap();
    let entries = fs.read_dir(&p(&root)).await.unwrap();
    let names: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.file_type)).collect();
    assert_eq!(
        names,
        vec![
            ("a", RemoteFileType::Directory),
            ("big.bin", RemoteFileType::File),
            ("src", RemoteFileType::Directory)
        ]
    );

    fs.copy(&p(&root.join("src")), &p(&root.join("src2")), false).await.unwrap();
    assert!(fs.exists(&p(&root.join("src2/main.rs"))).await.unwrap());
    fs.rename(&p(&root.join("src2")), &p(&root.join("src3")), false).await.unwrap();
    assert!(!fs.exists(&p(&root.join("src2"))).await.unwrap());
    assert!(fs.delete(&p(&root.join("src3")), false).await.is_err(), "non-recursive delete of non-empty dir");
    fs.delete(&p(&root.join("src3")), true).await.unwrap();
    assert!(!fs.exists(&p(&root.join("src3"))).await.unwrap());
    assert!(fs.stat(&p(&root.join("ghost"))).await.unwrap_err().is_not_found());
    let real = fs.realpath(&p(&root)).await.unwrap();
    assert!(Path::new(&real).is_dir());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn remote_file_watcher_reports_changes() {
    let client = in_process_client(ServerConfig::default(), None).await.unwrap();
    let fs = client.fs();
    let root = temp_dir("watch");
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let id = fs
        .watch(&p(&root), true, move |changes| sink.lock().extend(changes.iter().cloned()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    std::fs::write(root.join("new.txt"), "hi").unwrap();
    let mut ok = false;
    for _ in 0..100 {
        if seen
            .lock()
            .iter()
            .any(|c| c.path.ends_with("new.txt") && matches!(c.change_type, RemoteFileChangeType::Created | RemoteFileChangeType::Changed))
        {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ok, "expected a created/changed event, got {:?}", seen.lock());
    fs.unwatch(id).await.unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn remote_exec_and_streaming_process() {
    let client = in_process_client(ServerConfig::default(), None).await.unwrap();
    let (shell, flag) = if cfg!(windows) { ("cmd", "/c") } else { ("sh", "-c") };
    let out = client.exec(shell, &[flag, "echo remote-exec-ok"], None, None).await.unwrap();
    assert_eq!(out.exit_code, Some(0));
    assert!(out.stdout.contains("remote-exec-ok"));
    let out = client.exec(shell, &[flag, "exit 7"], None, None).await.unwrap();
    assert_eq!(out.exit_code, Some(7));
    assert!(client.exec("rustcode-no-such-binary-xyz", &[], None, None).await.is_err());

    // Stream stdin -> remote `sort` -> stdout through tunnel channels.
    let mut child = client
        .spawn_process(RemoteCommand::new("sort").capture_stderr(true))
        .await
        .unwrap();
    let (mut stdout, mut stdin) = child.take_stdio().unwrap();
    stdin.write_bytes(b"pear\napple\nmango\n").unwrap();
    stdin.finish().unwrap();
    let text = String::from_utf8(stdout.read_to_end().await).unwrap();
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    assert_eq!(lines, vec!["apple", "mango", "pear"]);
    assert_eq!(child.wait().await, Some(0));

    // Kill a long-running process.
    let sleeper = if cfg!(windows) {
        RemoteCommand::new("ping").args(["-n", "30", "127.0.0.1"])
    } else {
        RemoteCommand::new("sleep").arg("30")
    };
    let mut child = client.spawn_process(sleeper).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(child.try_wait(), None);
    child.kill().unwrap();
    let code = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.unwrap();
    assert_ne!(code, Some(0));
}

#[tokio::test]
async fn remote_pty_runs_interactive_shell() {
    let client = in_process_client(ServerConfig::default(), None).await.unwrap();
    let mut pty = client
        .spawn_pty(RemotePtyOptions {
            program: if cfg!(windows) { "cmd.exe".into() } else { "/bin/sh".into() },
            rows: 30,
            cols: 100,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(pty.is_alive());
    pty.resize(40, 120).unwrap();
    assert_eq!(pty.size(), (40, 120));
    // ConPTY opens with a Device Status Report query (ESC[6n) and blocks until the
    // terminal emulator answers with a cursor position report, as a real terminal does.
    if cfg!(windows) {
        let _ = pty.wait_for_output("\x1b[6n", Duration::from_secs(10)).await;
        pty.write_input(b"\x1b[1;1R").unwrap();
    }
    pty.write_input(b"echo remote-pty-marker\r").unwrap();
    let text = pty
        .wait_for_output("remote-pty-marker", Duration::from_secs(20))
        .await
        .expect("pty output");
    assert!(text.contains("remote-pty-marker"));
    pty.write_input(b"exit\r").unwrap();
    let mut exited = false;
    for _ in 0..200 {
        if pty.try_wait().is_some() {
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(exited, "remote shell did not exit");
    assert!(!pty.is_alive());
    assert!(!pty.read_output().is_empty() || exited);
}

const FAKE_LSP: &str = r#"
let buf = Buffer.alloc(0);
function send(msg) {
  const body = Buffer.from(JSON.stringify(msg), 'utf8');
  process.stdout.write('Content-Length: ' + body.length + '\r\n\r\n');
  process.stdout.write(body);
}
process.stdin.on('data', (chunk) => {
  buf = Buffer.concat([buf, chunk]);
  for (;;) {
    const sep = buf.indexOf('\r\n\r\n');
    if (sep < 0) return;
    const len = parseInt(/Content-Length: (\d+)/i.exec(buf.slice(0, sep).toString())[1], 10);
    if (buf.length < sep + 4 + len) return;
    const msg = JSON.parse(buf.slice(sep + 4, sep + 4 + len).toString());
    buf = buf.slice(sep + 4 + len);
    if (msg.method === 'initialize') send({ jsonrpc: '2.0', id: msg.id, result: { capabilities: { hoverProvider: true, definitionProvider: true } } });
    else if (msg.method === 'textDocument/hover') send({ jsonrpc: '2.0', id: msg.id, result: { contents: 'remote hover for ' + msg.params.textDocument.uri + ' on ' + process.platform } });
    else if (msg.method === 'textDocument/definition') send({ jsonrpc: '2.0', id: msg.id, result: { uri: msg.params.textDocument.uri, range: { start: { line: 0, character: 0 }, end: { line: 0, character: 1 } } } });
    else if (msg.method === 'shutdown') send({ jsonrpc: '2.0', id: msg.id, result: null });
    else if (msg.method === 'exit') process.exit(0);
  }
});
"#;

#[tokio::test]
async fn remote_language_server_over_tunnel() {
    if !node_available() {
        eprintln!("node not available; skipping remote LSP test");
        return;
    }
    let client = in_process_client(ServerConfig::default(), None).await.unwrap();
    let dir = temp_dir("lsp");
    let script = dir.join("fake-lsp.js");
    std::fs::write(&script, FAKE_LSP).unwrap();
    let (lsp, mut child) = client
        .spawn_lsp_client(RemoteCommand::new("node").arg(p(&script)))
        .await
        .unwrap();
    let init = lsp
        .send_request("initialize", json!({"processId": null, "rootUri": null, "capabilities": {}}))
        .await
        .unwrap();
    assert_eq!(init["capabilities"]["hoverProvider"], json!(true));
    let uri = rustcode_remote::RemoteUri::new(RemoteAuthority::LocalServer, "/proj/src/main.rs");
    let hover = lsp
        .send_request(
            "textDocument/hover",
            json!({"textDocument": {"uri": uri.to_remote_file_uri()}, "position": {"line": 0, "character": 0}}),
        )
        .await
        .unwrap();
    assert!(hover["contents"].as_str().unwrap().contains("file:///proj/src/main.rs"));
    lsp.shutdown().await.unwrap();
    lsp.exit().await.unwrap();
    let code = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.unwrap();
    assert_eq!(code, Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lsp_manager_launches_remote_server_with_uri_translation() {
    if !node_available() {
        eprintln!("node not available; skipping remote LSP manager test");
        return;
    }
    let client = Arc::new(in_process_client(ServerConfig::default(), None).await.unwrap());
    let dir = temp_dir("lspmgr");
    let script = dir.join("fake-lsp.js");
    std::fs::write(&script, FAKE_LSP).unwrap();
    let authority = RemoteAuthority::parse("ssh-remote+lsp-host").unwrap();
    let manager = LspClientManager::new();
    manager.register_config(rustcode_protocols::lsp::LspServerConfig::new(
        "fake",
        "node",
        vec![p(&script)],
        vec![],
    ));
    manager.set_launcher(Some(Arc::new(rustcode_remote::RemoteLspLauncher::new(
        authority.clone(),
        Arc::clone(&client),
    ))));
    assert!(manager.has_custom_launcher());
    let root = rustcode_remote::workspace_path(&authority, &p(&dir));
    let lsp = manager
        .ensure_server_for_language("fake", &root)
        .await
        .unwrap()
        .expect("remote language server");
    let doc = format!("{}/main.rs", root.display().to_string().replace('\\', "/"));
    let hover = lsp
        .send_request(
            "textDocument/hover",
            json!({"textDocument": {"uri": doc}, "position": {"line": 0, "character": 0}}),
        )
        .await
        .unwrap();
    let text = hover["contents"].as_str().unwrap().to_string();
    // Outbound textDocument.uri was translated to file://, AND JSON-aware inbound translation
    // preserves the literal `contents` string without corrupting prose/code literals!
    assert!(text.starts_with("remote hover for file:///"), "{text}");
    let expected_platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    assert!(
        text.ends_with(&format!("main.rs on {expected_platform}")),
        "{text}"
    );
    // Structured URI fields (`uri`) ARE translated back to `vscode-remote://`.
    let def = lsp
        .send_request(
            "textDocument/definition",
            json!({"textDocument": {"uri": doc}, "position": {"line": 0, "character": 0}}),
        )
        .await
        .unwrap();
    let def_uri = def["uri"].as_str().unwrap();
    assert!(
        def_uri.starts_with("vscode-remote://ssh-remote+lsp-host/") && def_uri.ends_with("/main.rs"),
        "{def_uri}"
    );
    let _ = lsp.shutdown().await;
    let _ = lsp.exit().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn remote_extension_host_answers_rpc() {
    if !node_available() {
        eprintln!("node not available; skipping remote ext host test");
        return;
    }
    let entry = repo_root().join("ext-host-js").join("rpc-bridge.js");
    let client = in_process_client(ServerConfig::default(), None).await.unwrap();
    let rpc = Arc::new(RpcBridge::new());
    let bridge = Arc::new(LanguageFeatureBridge::new(
        Arc::new(ProviderRegistry::new()),
        Arc::clone(&rpc),
        Arc::new(LspClientManager::new()),
    ));
    let (mut process, child) = client
        .spawn_node_ext_host(
            bridge,
            RemoteExtHostOptions {
                entry_script: Some(p(&entry)),
                cwd: Some(p(&repo_root())),
                wire_format: RpcWireFormat::ContentLengthJson,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(child.spawn_info()["entry"], json!(p(&entry)));
    let ping = rpc
        .request("extHost.ping", json!({"from": "remote"}), Duration::from_secs(15))
        .await
        .unwrap_or_else(|e| panic!("extHost.ping over tunnel failed: {e}"));
    assert_eq!(ping["pong"], json!(true));
    assert_eq!(ping["echo"]["from"], json!("remote"));
    let _ = process.shutdown().await;
}

#[tokio::test]
async fn stdio_server_binary_serves_a_session() {
    let transport = open_transport(&local_server_spec(&server_bin(), &[])).await.unwrap();
    assert!(transport.child_id().is_some());
    let client = RemoteClient::connect_transport(transport).await.unwrap();
    assert_eq!(client.info().protocol_version, PROTOCOL_VERSION);
    let root = temp_dir("stdio");
    let fs = client.fs();
    fs.write_file(&p(&root.join("x.txt")), b"via child", true, true).await.unwrap();
    assert_eq!(std::fs::read_to_string(root.join("x.txt")).unwrap(), "via child");
    client.shutdown().await;
    assert!(!client.is_connected());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn connect_flow_with_local_server_authority() {
    let settings = RemoteSettings {
        local_server_binary: Some(server_bin()),
        ..Default::default()
    };
    let conn = rustcode_remote::connect(&RemoteAuthority::LocalServer, &settings)
        .await
        .unwrap();
    assert_eq!(conn.label(), "Local Server");
    assert!(conn.default_folder.is_some());
    assert!(conn.client.ping().await.is_ok());
    conn.client.shutdown().await;
}

#[tokio::test]
async fn tcp_server_mode_with_connection_token() {
    let mut child = std::process::Command::new(server_bin())
        .args(["--listen", "127.0.0.1:0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = std::io::BufReader::new(stdout).lines();
    let listening = lines.next().unwrap().unwrap();
    let token_line = lines.next().unwrap().unwrap();
    let addr = listening.rsplit(' ').next().unwrap().to_string();
    let port: u16 = addr.rsplit(':').next().unwrap().parse().unwrap();
    let token = token_line.strip_prefix("connection-token: ").unwrap().to_string();
    assert_eq!(token.len(), 64);

    let bad = open_transport(&TransportSpec::Tcp {
        host: "127.0.0.1".into(),
        port,
        connection_token: Some("bad".into()),
    })
    .await
    .unwrap();
    assert_eq!(
        RemoteClient::connect_transport(bad).await.unwrap_err().code,
        RemoteError::UNAUTHORIZED
    );

    let settings = RemoteSettings {
        connection_token: Some(token),
        ..Default::default()
    };
    let conn = rustcode_remote::connect(
        &RemoteAuthority::Tcp {
            host: "127.0.0.1".into(),
            port,
        },
        &settings,
    )
    .await
    .unwrap();
    let out = conn
        .client
        .exec(if cfg!(windows) { "cmd" } else { "sh" }, &[if cfg!(windows) { "/c" } else { "-c" }, "echo tcp-ok"], None, None)
        .await
        .unwrap();
    assert!(out.stdout.contains("tcp-ok"));
    conn.client.shutdown().await;
    // server.shutdown stops the listener process.
    let mut exited = false;
    for _ in 0..100 {
        if let Ok(Some(_)) = child.try_wait() {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !exited {
        let _ = child.kill();
    }
    assert!(exited, "rustcode-server --listen did not exit after server.shutdown");
}

#[test]
fn server_binary_version_and_usage() {
    let out = std::process::Command::new(server_bin()).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("rustcode-server "));
    let out = std::process::Command::new(server_bin()).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--stdio"));
    // Non-loopback plaintext --listen MUST be refused without TLS or explicit opt-out.
    let out = std::process::Command::new(server_bin())
        .args(["--listen", "0.0.0.0:0"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("refusing insecure plaintext"));
}

#[tokio::test]
async fn tls_self_signed_server_mode_with_pinned_fingerprint_and_token() {
    let mut child = std::process::Command::new(server_bin())
        .args(["--listen", "127.0.0.1:0", "--tls-self-signed"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = std::io::BufReader::new(stdout).lines();
    let listening = lines.next().unwrap().unwrap();
    let token_line = lines.next().unwrap().unwrap();
    let tls_line = lines.next().unwrap().unwrap();
    let fp_line = lines.next().unwrap().unwrap();

    let addr = listening.rsplit(' ').next().unwrap().to_string();
    let port: u16 = addr.rsplit(':').next().unwrap().parse().unwrap();
    let token = token_line.strip_prefix("connection-token: ").unwrap().to_string();
    assert_eq!(token.len(), 64);
    assert_eq!(tls_line, "tls: enabled");
    let fp = fp_line
        .strip_prefix("tls-fingerprint-sha256: ")
        .unwrap()
        .to_string();
    assert_eq!(fp.len(), 64);

    // Wrong fingerprint is rejected during TLS handshake.
    let wrong_pin = open_transport(&TransportSpec::Tls {
        host: "127.0.0.1".into(),
        port,
        connection_token: Some(token.clone()),
        tls: rustcode_remote::TlsClientConfig {
            pinned_sha256: Some("0".repeat(64)),
            ..Default::default()
        },
    })
    .await;
    assert!(wrong_pin.is_err());

    // Matching pinned SHA-256 + CSPRNG token connects cleanly over TLS.
    let settings = RemoteSettings {
        connection_token: Some(token),
        tls: Some(rustcode_remote::TlsClientConfig {
            pinned_sha256: Some(fp),
            ..Default::default()
        }),
        ..Default::default()
    };
    let conn = rustcode_remote::connect(
        &RemoteAuthority::Tls {
            host: "127.0.0.1".into(),
            port,
        },
        &settings,
    )
    .await
    .unwrap();
    assert!(conn.client.ping().await.is_ok());
    conn.client.shutdown().await;

    let mut exited = false;
    for _ in 0..100 {
        if let Ok(Some(_)) = child.try_wait() {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !exited {
        let _ = child.kill();
    }
    assert!(exited, "TLS rustcode-server did not exit after server.shutdown");
}

#[tokio::test]
async fn remote_extension_install_list_uninstall_over_tunnel() {
    use std::io::Write;
    let ext_dir = tempfile::tempdir().unwrap();
    let cfg = ServerConfig {
        extensions_dir: Some(ext_dir.path().to_path_buf()),
        ..Default::default()
    };
    let client = in_process_client(cfg, None).await.unwrap();
    assert!(client.list_extensions().await.unwrap().is_empty());

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("extension/package.json", opts).unwrap();
        z.write_all(
            br#"{"publisher":"acme","name":"remote-lint","version":"0.4.0","extensionKind":["workspace"]}"#,
        )
        .unwrap();
        z.start_file("extension/index.js", opts).unwrap();
        z.write_all(b"exports.activate = () => {};").unwrap();
        z.finish().unwrap();
    }
    let vsix = cursor.into_inner();
    let installed = client.install_extension(vsix, false, None).await.unwrap();
    assert_eq!(installed.id, "acme.remote-lint");
    assert_eq!(installed.version, "0.4.0");
    let listed = client.list_extensions().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "acme.remote-lint");
    let removed = client.uninstall_extension("acme.remote-lint").await.unwrap();
    assert_eq!(removed, vec!["acme.remote-lint-0.4.0"]);
    assert!(client.list_extensions().await.unwrap().is_empty());
}

#[tokio::test]
async fn server_binary_ssh_askpass_helper_talks_to_broker() {
    struct AcceptHostKey;
    impl rustcode_remote::SshAuthPrompter for AcceptHostKey {
        fn prompt(
            &self,
            request: rustcode_remote::SshAuthPrompt,
        ) -> rustcode_remote::mux::BoxFuture<rustcode_remote::SshAuthResponse> {
            Box::pin(async move {
                match request.kind {
                    rustcode_remote::SshAuthPromptKind::HostKeyVerification(_) => {
                        rustcode_remote::SshAuthResponse::HostKey(
                            rustcode_remote::HostKeyDecision::Accept,
                        )
                    }
                    _ => rustcode_remote::SshAuthResponse::Secret("pw-123".into()),
                }
            })
        }
    }

    let broker = rustcode_remote::SshAskpassBroker::start(Arc::new(AcceptHostKey))
        .await
        .unwrap();
    let wrapper_dir = tempfile::tempdir().unwrap();
    let wrapper = rustcode_remote::ssh::write_askpass_wrapper(wrapper_dir.path(), &server_bin())
        .unwrap();
    let env = broker.env_vars(&wrapper);
    let prompt = "The authenticity of host 'box (10.0.0.1)' can't be established.\nED25519 key fingerprint is SHA256:xyz.\nAre you sure you want to continue connecting (yes/no/[fingerprint])?";
    let out = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(server_bin());
        cmd.args(["--ssh-askpass", prompt]);
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    })
    .await
    .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "yes");
}
