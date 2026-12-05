//! Remote development E2E tests (isolated `[[test]]` binary for process-global
//! `RUSTCODE_SSH_BIN` / `FAKE_SSH_LOG` / `FAKE_SSH_REJECT_HOSTS` env vars).
//!
//! Exercises Remote-SSH via the `fake-ssh` stand-in, `--stdio` and TCP token-authenticated
//! `e2e-rustcode-server` processes, remote Explorer/Editor/Terminal/ExtHost workflows,
//! Dev Containers discovery/planning, and hostile/disconnect tunnel recovery.

use rustcode_app::remote::{RemoteSession, STATUS_REMOTE_ID};
use rustcode_e2e::{headless_window, node_available, repo_root, tick_until, TempWorkspace};
use rustcode_ext_host::rpc::{RpcBridge, RpcWireFormat};
use rustcode_ext_host::{LanguageFeatureBridge, ProviderRegistry};
use rustcode_platform::configuration::ConfigurationTarget;
use rustcode_platform::workspace_fs;
use rustcode_protocols::lsp::LspClientManager;
use rustcode_remote::workspace::block_on_handle;
use rustcode_remote::{
    connect, RemoteAuthority, RemoteClient, RemoteConnection, RemoteExtHostOptions, RemoteServer,
    RemoteSettings, ServerConfig, TransportSpec,
};
use serde_json::json;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::{Arc, Once};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SERVER: &str = env!("CARGO_BIN_EXE_e2e-rustcode-server");
const FAKE_SSH: &str = env!("CARGO_BIN_EXE_fake-ssh");

static SSH_ENV: Once = Once::new();

fn ssh_log() -> PathBuf {
    std::env::temp_dir().join(format!("rustcode-e2e-fake-ssh-{}.log", std::process::id()))
}

/// Route Remote-SSH through `fake-ssh` for every test in this binary.
fn use_fake_ssh() {
    SSH_ENV.call_once(|| {
        std::env::set_var("RUSTCODE_SSH_BIN", FAKE_SSH);
        std::env::set_var("FAKE_SSH_LOG", ssh_log());
        std::env::set_var("FAKE_SSH_REJECT_HOSTS", "denied-host");
    });
}

fn ssh_settings() -> RemoteSettings {
    RemoteSettings {
        ssh_server_path: Some(SERVER.to_string()),
        auto_install: false,
        ..Default::default()
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn ssh_transport_runs_server_over_openssh_command_line() {
    use_fake_ssh();
    let rt = runtime();
    let ws = TempWorkspace::with_prefix("e2e_ssh_direct");
    ws.write_file("hello.txt", "over ssh");
    let authority = RemoteAuthority::parse("ssh-remote+e2e@ssh-direct:2222").unwrap();
    let conn = rt
        .block_on(connect(&authority, &ssh_settings()))
        .expect("ssh connect");
    assert_eq!(conn.label(), "SSH: ssh-direct");
    let fs = conn.client.fs();
    let text = rt
        .block_on(fs.read_to_string(&ws.path().join("hello.txt").display().to_string()))
        .unwrap();
    assert_eq!(text, "over ssh");
    rt.block_on(conn.client.shutdown());

    let log = std::fs::read_to_string(ssh_log()).unwrap_or_default();
    let line = log
        .lines()
        .find(|l| l.contains("e2e@ssh-direct"))
        .expect("fake-ssh invocation recorded");
    for expected in [
        "-T",
        "BatchMode=yes",
        "-p 2222",
        "e2e@ssh-direct --",
        "--stdio",
    ] {
        assert!(line.contains(expected), "missing '{expected}' in: {line}");
    }
}

#[test]
fn ssh_authentication_failure_reports_transport_stderr() {
    use_fake_ssh();
    let rt = runtime();
    let authority = RemoteAuthority::parse("ssh-remote+denied-host").unwrap();
    let err = rt.block_on(connect(&authority, &ssh_settings())).unwrap_err();
    assert!(
        err.message.contains("Permission denied"),
        "expected ssh stderr in error, got: {err}"
    );
}

#[test]
fn remote_window_over_ssh_explorer_editor_terminal_and_close() {
    use_fake_ssh();
    let (_ctx, mut window, mut rt_loop) = headless_window();
    window
        .config
        .update(
            "remote.SSH.serverPath",
            json!(SERVER),
            ConfigurationTarget::User,
        )
        .unwrap();
    window
        .config
        .update(
            "remote.SSH.autoInstallServer",
            json!(false),
            ConfigurationTarget::User,
        )
        .unwrap();

    let ws = TempWorkspace::with_prefix("e2e_ssh_window");
    ws.write_file("Cargo.toml", "[package]\nname = \"remote\"\n");
    ws.write_file("src/main.rs", "fn main() {}\n");
    ws.write_file("src/deep/a/b/c.rs", "// deep\n");

    let authority = RemoteAuthority::parse("ssh-remote+e2e-window-host").unwrap();
    rt_loop.begin_remote_connect(
        &mut window,
        authority.clone(),
        vec![ws.path().display().to_string()],
    );
    assert!(rt_loop.is_remote_connecting());
    let indicator = window
        .view
        .status_bar
        .model
        .item(STATUS_REMOTE_ID)
        .unwrap()
        .text
        .clone();
    assert!(indicator.contains("Opening Remote"), "{indicator}");
    assert!(tick_until(
        &mut rt_loop,
        &mut window,
        Duration::from_secs(30),
        |rt, _| rt.remote_session().is_some()
    ));
    assert_eq!(window.remote_label.as_deref(), Some("SSH: e2e-window-host"));

    let root = window.view.workspace.folders()[0].path.clone();
    assert!(root
        .to_string_lossy()
        .starts_with("vscode-remote://ssh-remote+e2e-window-host/"));
    let names: Vec<String> = window
        .view
        .explorer
        .flattened_rows()
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert!(
        names.contains(&"Cargo.toml".to_string()) && names.contains(&"src".to_string()),
        "{names:?}"
    );

    // Lazy remote expansion: directories beyond the eager depth load on expand.
    let deep_dir = workspace_fs::join(&root, "src/deep/a/b");
    window
        .view
        .explorer
        .model
        .toggle_expanded(&workspace_fs::join(&root, "src"));
    window
        .view
        .explorer
        .model
        .toggle_expanded(&workspace_fs::join(&root, "src/deep"));
    window
        .view
        .explorer
        .model
        .toggle_expanded(&workspace_fs::join(&root, "src/deep/a"));
    window.view.explorer.model.toggle_expanded(&deep_dir);
    let deep = window
        .view
        .explorer
        .model
        .find_node(&deep_dir)
        .expect("deep dir node");
    assert!(deep
        .children
        .as_ref()
        .is_some_and(|c| c.iter().any(|n| n.name == "c.rs")));

    // Edit + save a remote file.
    let main_rs = workspace_fs::join(&root, "src/main.rs");
    assert!(window.open_path(&main_rs, false));
    window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .insert_text("// remote edit\n");
    assert!(window.save_active_file());
    assert!(ws.read_file("src/main.rs").starts_with("// remote edit\n"));

    // Remote integrated terminal.
    let term = window
        .view
        .terminal_panel
        .spawn_pty_shell(None, None, Some(root.clone()))
        .expect("remote terminal");
    assert!(window
        .view
        .terminal_panel
        .manager
        .terminal_mut(&term)
        .unwrap()
        .has_pty());

    // Close via the UI request path.
    window.request_remote(rustcode_workbench::remote::RemoteRequest::Close);
    rt_loop.tick(&mut window);
    assert!(rt_loop.remote_session().is_none());
    assert!(!workspace_fs::is_mounted_path(&root));
    assert!(window.remote_label.is_none());
}

#[test]
fn tcp_listen_server_binary_enforces_connection_token() {
    let mut child = std::process::Command::new(SERVER)
        .args([
            "--listen",
            "127.0.0.1:0",
            "--connection-token",
            "e2e-connection-token",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let listening = lines.next().unwrap().unwrap();
    let port: u16 = listening.rsplit(':').next().unwrap().trim().parse().unwrap();
    let rt = runtime();

    let bad = rt
        .block_on(rustcode_remote::open_transport(&TransportSpec::Tcp {
            host: "127.0.0.1".into(),
            port,
            connection_token: None,
        }))
        .unwrap();
    assert!(rt.block_on(RemoteClient::connect_transport(bad)).is_err());

    let settings = RemoteSettings {
        connection_token: Some("e2e-connection-token".into()),
        ..Default::default()
    };
    let conn = rt
        .block_on(connect(
            &RemoteAuthority::Tcp {
                host: "127.0.0.1".into(),
                port,
            },
            &settings,
        ))
        .unwrap();
    assert!(rt.block_on(conn.client.ping()).is_ok());
    rt.block_on(conn.client.shutdown());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut exited = false;
    while std::time::Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !exited {
        let _ = child.kill();
    }
    let _ = child.wait();
    assert!(exited, "server did not exit after server.shutdown");
}

#[test]
fn remote_extension_host_sees_remote_name_and_l10n() {
    if !node_available() {
        eprintln!("node not available; skipping remote ext host test");
        return;
    }
    use_fake_ssh();
    let rt = runtime();
    let ws = TempWorkspace::with_prefix("e2e_remote_exthost");
    let bundle = ws.write_file("bundle.l10n.de.json", r#"{"Hello {0}": "Hallo {0}"}"#);
    let driver = ws.write_file(
        "driver.js",
        r#"
const vscode = require('vscode');
vscode.commands.registerCommand('e2e.remoteInfo', () => ({
  remoteName: vscode.env.remoteName,
  greeting: vscode.l10n.t('Hello {0}', 'Remote'),
}));
"#,
    );
    let authority = RemoteAuthority::parse("ssh-remote+e2e-exthost").unwrap();
    let conn = rt.block_on(connect(&authority, &ssh_settings())).unwrap();

    let commands = rustcode_platform::CommandRegistry::new();
    let rpc = Arc::new(RpcBridge::new());
    let bridge = Arc::new(
        LanguageFeatureBridge::new(
            Arc::new(ProviderRegistry::new()),
            Arc::clone(&rpc),
            Arc::new(LspClientManager::new()),
        )
        .with_command_registry(commands),
    );
    let repo = repo_root();
    let mut options = RemoteExtHostOptions {
        entry_script: Some(
            repo.join("ext-host-js")
                .join("rpc-bridge.js")
                .display()
                .to_string(),
        ),
        args: vec![driver.display().to_string()],
        cwd: Some(repo.display().to_string()),
        wire_format: RpcWireFormat::ContentLengthJson,
        ..Default::default()
    };
    options
        .env
        .insert("RUSTCODE_REMOTE_NAME".into(), authority.kind().into());
    options
        .env
        .insert("RUSTCODE_L10N_BUNDLE".into(), bundle.display().to_string());
    let (mut process, _child) = rt
        .block_on(conn.client.spawn_node_ext_host(Arc::clone(&bridge), options))
        .unwrap();

    let mut registered = false;
    for _ in 0..250 {
        if bridge.command_registry().has_command("e2e.remoteInfo") {
            registered = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        registered,
        "driver did not register; stderr={:?}",
        process.stderr_tail()
    );
    let info = rt
        .block_on(rpc.request(
            "commands.executeCommand",
            json!({"command": "e2e.remoteInfo", "args": []}),
            Duration::from_secs(10),
        ))
        .unwrap();
    assert_eq!(info["remoteName"], json!("ssh-remote"));
    assert_eq!(info["greeting"], json!("Hallo Remote"));
    let _ = rt.block_on(process.shutdown());
    rt.block_on(conn.client.shutdown());
}

#[test]
fn dev_container_discovery_and_plan_for_fixture() {
    let ws = TempWorkspace::with_prefix("e2e_devcontainer");
    ws.write_file(
        ".devcontainer/devcontainer.json",
        r#"{
            // Rust dev container
            "name": "e2e",
            "build": { "dockerfile": "Dockerfile", "args": { "VARIANT": "bookworm" } },
            "remoteUser": "vscode",
            "postCreateCommand": "cargo --version",
            "customizations": { "vscode": { "extensions": ["rust-lang.rust-analyzer"] } }
        }"#,
    );
    let configs = rustcode_remote::discover_configs(ws.path());
    assert_eq!(configs.len(), 1);
    let config = rustcode_remote::DevContainerConfig::load(&configs[0]).unwrap();
    let plan = rustcode_remote::DevContainerPlan::new(&config, ws.path(), &configs[0]).unwrap();
    assert!(plan
        .build_args
        .as_ref()
        .unwrap()
        .contains(&"VARIANT=bookworm".to_string()));
    assert_eq!(plan.remote_user.as_deref(), Some("vscode"));
    assert_eq!(plan.recommended_extensions, vec!["rust-lang.rust-analyzer"]);
    let authority = RemoteAuthority::DevContainer {
        local_folder: ws.path().to_path_buf(),
        config_file: Some(configs[0].clone()),
    };
    assert_eq!(
        RemoteAuthority::parse(&authority.to_authority_string()).unwrap(),
        authority
    );
    assert!(rustcode_workbench::remote::has_devcontainer(ws.path()));
}

#[test]
fn server_survives_hostile_frames_and_keeps_serving() {
    let rt = runtime();
    rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = RemoteServer::new(ServerConfig::default())
                .serve_tcp(listener)
                .await;
        });

        let hostile: [&[u8]; 4] = [
            b"Content-Length: 5\r\n\r\n\xc1\xc1\xc1\xc1\xc1",
            b"Content-Length: notanumber\r\n\r\n",
            b"Content-Length: 999999999999\r\n\r\n",
            b"garbage without any header terminator",
        ];
        for payload in hostile {
            let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            sock.write_all(payload).await.unwrap();
            let _ = sock.shutdown().await;
            let mut sink = Vec::new();
            let _ =
                tokio::time::timeout(Duration::from_secs(5), sock.read_to_end(&mut sink)).await;
        }

        // The listener still accepts and serves well-formed clients.
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let (r, w) = stream.into_split();
        let client = RemoteClient::connect_io(r, w, None).await.unwrap();
        assert!(client.ping().await.is_ok());
        client.shutdown().await;
    });
}

#[test]
fn large_and_concurrent_remote_file_io() {
    let rt = runtime();
    let ws = TempWorkspace::with_prefix("e2e_remote_bulk");
    let client = Arc::new(rt.block_on(async {
        let (a, b) = tokio::io::duplex(1 << 20);
        let (sr, sw) = tokio::io::split(b);
        tokio::spawn(RemoteServer::new(ServerConfig::default()).serve(sr, sw).wait());
        let (cr, cw) = tokio::io::split(a);
        RemoteClient::connect_io(cr, cw, None).await.unwrap()
    }));
    let fs = client.fs();

    // 20 MiB binary round trip.
    let big: Vec<u8> = (0..20 * 1024 * 1024u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
        .collect();
    let big_path = ws.path().join("big.bin").display().to_string();
    rt.block_on(fs.write_file(&big_path, &big, true, true))
        .unwrap();
    assert_eq!(rt.block_on(fs.read_file(&big_path)).unwrap(), big);

    // 64 concurrent writes + reads on distinct files.
    rt.block_on(async {
        let mut tasks = Vec::new();
        for i in 0..64 {
            let fs = fs.clone();
            let path = ws.path().join(format!("f{i}.txt")).display().to_string();
            tasks.push(tokio::spawn(async move {
                fs.write_file(&path, format!("payload-{i}").as_bytes(), true, true)
                    .await
                    .unwrap();
                fs.read_to_string(&path).await.unwrap()
            }));
        }
        for (i, t) in tasks.into_iter().enumerate() {
            assert_eq!(t.await.unwrap(), format!("payload-{i}"));
        }
    });
    assert_eq!(client.mux().pending_requests(), 0);
}

#[test]
fn tunnel_loss_mid_session_marks_window_disconnected() {
    let (_ctx, mut window, mut rt_loop) = headless_window();
    let handle = rt_loop.tokio_handle().clone();
    let ws = TempWorkspace::with_prefix("e2e_remote_disconnect");
    ws.write_file("a.txt", "alive");

    let (client, server_mux) = block_on_handle(&handle, Duration::from_secs(10), async {
        let (a, b) = tokio::io::duplex(256 * 1024);
        let (sr, sw) = tokio::io::split(b);
        let session = RemoteServer::new(ServerConfig::default()).serve(sr, sw);
        let server_mux = session.mux().clone();
        tokio::spawn(session.wait());
        let (cr, cw) = tokio::io::split(a);
        Ok((RemoteClient::connect_io(cr, cw, None).await?, server_mux))
    })
    .unwrap();
    let authority = RemoteAuthority::parse("ssh-remote+flaky-host").unwrap();
    let session = RemoteSession::from_connection(
        handle.clone(),
        RemoteConnection {
            authority: authority.clone(),
            client: Arc::new(client),
            dev_container: None,
            default_folder: Some(ws.path().display().to_string()),
        },
    );
    let root = session.workspace_path(&ws.path().display().to_string());
    rt_loop.attach_remote_session(&mut window, session, &[]);
    assert_eq!(
        workspace_fs::read_to_string(workspace_fs::join(&root, "a.txt")).unwrap(),
        "alive"
    );

    // Kill the tunnel from the server side.
    server_mux.shutdown();
    assert!(tick_until(
        &mut rt_loop,
        &mut window,
        Duration::from_secs(10),
        |_, w| {
            w.view
                .status_bar
                .model
                .item(STATUS_REMOTE_ID)
                .is_some_and(|i| i.text.starts_with("$(warning) Disconnected"))
        }
    ));
    // Remote I/O fails fast instead of hanging the UI.
    let started = std::time::Instant::now();
    assert!(workspace_fs::read_to_string(workspace_fs::join(&root, "a.txt")).is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
    rt_loop.close_remote(&mut window);
}

#[test]
fn remote_commands_compose_discovery_ssh_prompt_and_disconnect_cleanup() {
    use rustcode_workbench::remote::{
        remote_menu_items_extended, ssh_auth_prompt_view, PortDisplayMetadata, RemoteMenuContext,
        RemoteRequest,
    };

    let ws = TempWorkspace::with_prefix("e2e_remote_wiring");
    ws.write_file(
        ".devcontainer/devcontainer.json",
        r#"{
            "name": "App Compose",
            "dockerComposeFile": "docker-compose.yml",
            "service": "web"
        }"#,
    );
    ws.write_file(
        ".devcontainer/docker-compose.yml",
        "services:\n  web:\n    image: alpine:3.20\n",
    );

    let (_ctx, mut window, mut rt_loop) = headless_window();
    window.open_workspace(ws.path());

    // Remote menu includes WSL, Compose, Rebuild, and pending SSH auth prompt when active.
    let menu = remote_menu_items_extended(&RemoteMenuContext {
        remote_label: Some("Dev Container: App Compose".to_string()),
        has_devcontainer: true,
        has_compose_devcontainer: true,
        is_in_devcontainer: true,
        default_wsl_distro: Some("Ubuntu".to_string()),
        has_pending_ssh_prompt: true,
    });
    assert!(menu
        .iter()
        .any(|i| i.get("command").and_then(|v| v.as_str()) == Some("remote-ssh.respondAuthPrompt")));
    assert!(menu
        .iter()
        .any(|i| i.get("command").and_then(|v| v.as_str()) == Some("remote-wsl.connect")));
    assert!(menu.iter().any(|i| {
        i.get("command").and_then(|v| v.as_str()) == Some("remote-containers.rebuildContainer")
    }));

    // Opening the Remote Explorer discovers Compose targets and clears stale metadata on disconnect.
    window.view.ports_view.set_port_metadata(
        3000,
        PortDisplayMetadata {
            label: Some("Web".to_string()),
            protocol: "http".to_string(),
            auto_forwarded: true,
            process_name: Some("node".to_string()),
            on_auto_forward: rustcode_remote::OnAutoForward::Notify,
        },
    );
    window.view.layout.mutate(|l| {
        l.sidebar_visible = true;
        l.active_sidebar_view = "workbench.view.remote".to_string();
    });
    window.poll_remote_views();
    assert!(
        window.view.ports_view.metadata.is_empty(),
        "ports_view.metadata must clear when disconnected"
    );
    assert_eq!(window.view.remote_explorer.compose_services.len(), 1);
    assert_eq!(window.view.remote_explorer.compose_services[0].service, "web");

    // WSL connect command queues `RemoteRequest::ConnectWsl { distro: None }`.
    window.handle_builtin_command_effects("remote-wsl.connect");
    let reqs = window.take_remote_requests();
    assert!(matches!(
        reqs.as_slice(),
        [RemoteRequest::ConnectWsl { distro: None }]
    ));

    // Interactive SSH auth prompt response round-trip.
    let prompt = rustcode_remote::ssh::parse_ssh_askpass_prompt("user@host's password:");
    window.view.remote_explorer.pending_ssh_prompt = Some(ssh_auth_prompt_view(&prompt));
    window.handle_builtin_command_effects("remote-ssh.respondAuthPrompt");
    window.submit_ssh_auth_response(Some("s3cr3t".to_string()));
    assert!(window.view.remote_explorer.pending_ssh_prompt.is_none());
    assert_eq!(
        window.take_ssh_auth_responses(),
        vec![Some("s3cr3t".to_string())]
    );

    rt_loop.shutdown(&mut window);
}
