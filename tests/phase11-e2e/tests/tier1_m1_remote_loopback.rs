//! Tier 1 — Phase 11 M1: loopback remote development.
//!
//! A real `rustcode-server` is reached through the same OpenSSH command line RustCode
//! uses for Remote-SSH (via the `fake-ssh` stand-in for `ssh`), over `--stdio` child
//! processes, and over TCP with a connection token. The workbench window then works on
//! the remote workspace: Explorer, editors + save, integrated terminal, and the remote
//! extension host.

use phase11_e2e::{headless_window, node_available, tick_until, TempWorkspace};
use rustcode_ext_host::rpc::{RpcBridge, RpcWireFormat};
use rustcode_ext_host::{LanguageFeatureBridge, ProviderRegistry};
use rustcode_platform::configuration::ConfigurationTarget;
use rustcode_platform::workspace_fs;
use rustcode_protocols::lsp::LspClientManager;
use rustcode_remote::{
    connect, RemoteAuthority, RemoteClient, RemoteExtHostOptions, RemoteSettings, TransportSpec,
};
use serde_json::json;
use std::io::BufRead;
use std::path::PathBuf;
use std::sync::{Arc, Once};
use std::time::Duration;

const SERVER: &str = env!("CARGO_BIN_EXE_rustcode-server");
const FAKE_SSH: &str = env!("CARGO_BIN_EXE_fake-ssh");

static SSH_ENV: Once = Once::new();

fn ssh_log() -> PathBuf {
    std::env::temp_dir().join(format!("rustcode-phase11-fake-ssh-{}.log", std::process::id()))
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
    let ws = TempWorkspace::new("p11_ssh_direct");
    ws.write_file("hello.txt", "over ssh");
    let authority = RemoteAuthority::parse("ssh-remote+e2e@ssh-direct:2222").unwrap();
    let conn = rt.block_on(connect(&authority, &ssh_settings())).expect("ssh connect");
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
    for expected in ["-T", "BatchMode=yes", "-p 2222", "e2e@ssh-direct --", "--stdio"] {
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
        .update("remote.SSH.serverPath", json!(SERVER), ConfigurationTarget::User)
        .unwrap();
    window
        .config
        .update("remote.SSH.autoInstallServer", json!(false), ConfigurationTarget::User)
        .unwrap();

    let ws = TempWorkspace::new("p11_ssh_window");
    ws.write_file("Cargo.toml", "[package]\nname = \"remote\"\n");
    ws.write_file("src/main.rs", "fn main() {}\n");
    ws.write_file("src/deep/a/b/c.rs", "// deep\n");

    let authority = RemoteAuthority::parse("ssh-remote+e2e-window-host").unwrap();
    rt_loop.begin_remote_connect(&mut window, authority.clone(), vec![ws.path().display().to_string()]);
    assert!(rt_loop.is_remote_connecting());
    let indicator = window
        .view
        .status_bar
        .model
        .item(rustcode_app::remote::STATUS_REMOTE_ID)
        .unwrap()
        .text
        .clone();
    assert!(indicator.contains("Opening Remote"), "{indicator}");
    assert!(tick_until(&mut rt_loop, &mut window, Duration::from_secs(30), |rt, _| rt
        .remote_session()
        .is_some()));
    assert_eq!(window.remote_label.as_deref(), Some("SSH: e2e-window-host"));

    let root = window.view.workspace.folders()[0].path.clone();
    assert!(root.to_string_lossy().starts_with("vscode-remote://ssh-remote+e2e-window-host/"));
    let names: Vec<String> = window
        .view
        .explorer
        .flattened_rows()
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert!(names.contains(&"Cargo.toml".to_string()) && names.contains(&"src".to_string()), "{names:?}");

    // Lazy remote expansion: directories beyond the eager depth load on expand.
    let deep_dir = workspace_fs::join(&root, "src/deep/a/b");
    window.view.explorer.model.toggle_expanded(&workspace_fs::join(&root, "src"));
    window.view.explorer.model.toggle_expanded(&workspace_fs::join(&root, "src/deep"));
    window.view.explorer.model.toggle_expanded(&workspace_fs::join(&root, "src/deep/a"));
    window.view.explorer.model.toggle_expanded(&deep_dir);
    let deep = window.view.explorer.model.find_node(&deep_dir).expect("deep dir node");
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
    assert!(window.view.terminal_panel.manager.terminal_mut(&term).unwrap().has_pty());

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
        .args(["--listen", "127.0.0.1:0", "--connection-token", "phase11-token"])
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
        connection_token: Some("phase11-token".into()),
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
    let ws = TempWorkspace::new("p11_remote_exthost");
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
    let repo = phase11_e2e::repo_root();
    let mut options = RemoteExtHostOptions {
        entry_script: Some(repo.join("ext-host-js").join("rpc-bridge.js").display().to_string()),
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
    assert!(registered, "driver did not register; stderr={:?}", process.stderr_tail());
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
    let ws = TempWorkspace::new("p11_devcontainer");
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
    assert!(plan.build_args.as_ref().unwrap().contains(&"VARIANT=bookworm".to_string()));
    assert_eq!(plan.remote_user.as_deref(), Some("vscode"));
    assert_eq!(plan.recommended_extensions, vec!["rust-lang.rust-analyzer"]);
    let authority = RemoteAuthority::DevContainer {
        local_folder: ws.path().to_path_buf(),
        config_file: Some(configs[0].clone()),
    };
    assert_eq!(RemoteAuthority::parse(&authority.to_authority_string()).unwrap(), authority);
    assert!(rustcode_workbench::remote::has_devcontainer(ws.path()));
}
