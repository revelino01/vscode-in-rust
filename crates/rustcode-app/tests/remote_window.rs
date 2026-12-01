//! Phase 11 M1: a workbench window attached to a remote session — Explorer, editors,
//! save, integrated terminal and the status bar remote indicator all go through the
//! tunnel to a real (in-process) `rustcode-server`.

use rustcode_app::remote::{RemoteSession, STATUS_REMOTE_ID};
use rustcode_app::runtime::{RuntimeLoop, RuntimeLoopConfig};
use rustcode_app::RustCodeContext;
use rustcode_platform::workspace_fs;
use rustcode_remote::workspace::block_on_handle;
use rustcode_remote::{RemoteAuthority, RemoteClient, RemoteConnection, RemoteServer, ServerConfig};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn remote_window_explorer_editor_terminal_and_indicator() {
    let ctx = RustCodeContext::new();
    let mut window = ctx.create_window();
    let mut rt_loop = RuntimeLoop::new(RuntimeLoopConfig {
        disable_extensions: true,
        spawn_ext_host_on_startup: false,
        ..Default::default()
    })
    .unwrap();
    let handle = rt_loop.tokio_handle().clone();

    // "Remote" project lives in a temp dir served by an in-process rustcode-server.
    let root = std::env::temp_dir().join(format!("rustcode-remote-window-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("README.md"), "# remote\n").unwrap();
    std::fs::write(root.join("src").join("main.rs"), "fn main() {}\n").unwrap();

    let client = block_on_handle(&handle, Duration::from_secs(10), async {
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let (sr, sw) = tokio::io::split(server_io);
        let session = RemoteServer::new(ServerConfig::default()).serve(sr, sw);
        tokio::spawn(session.wait());
        let (cr, cw) = tokio::io::split(client_io);
        RemoteClient::connect_io(cr, cw, None).await
    })
    .unwrap();
    let authority = RemoteAuthority::parse("ssh-remote+e2e-remote-window").unwrap();
    let connection = RemoteConnection {
        authority: authority.clone(),
        client: Arc::new(client),
        dev_container: None,
        default_folder: Some(root.display().to_string()),
    };
    let session = RemoteSession::from_connection(handle.clone(), connection);
    let remote_root = session.workspace_path(&root.display().to_string());
    rt_loop.attach_remote_session(&mut window, session, &[]);

    // Workspace + Explorer come from the remote filesystem.
    assert_eq!(window.view.workspace.folders()[0].path, remote_root);
    let rows = window.view.explorer.flattened_rows();
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains(&"README.md"), "rows: {names:?}");
    assert!(names.contains(&"src"), "rows: {names:?}");

    // Status bar remote indicator.
    let indicator = window.view.status_bar.model.item(STATUS_REMOTE_ID).unwrap().clone();
    assert_eq!(indicator.text, "$(remote) SSH: e2e-remote-window");
    assert_eq!(indicator.command.as_deref(), Some("workbench.action.remote.showMenu"));

    // Open, edit and save a remote file.
    let readme = workspace_fs::join(&remote_root, "README.md");
    assert!(window.open_path(&readme, false));
    assert_eq!(window.view.editor_area.active_editor().unwrap().text(), "# remote\n");
    window
        .view
        .editor_area
        .active_editor_mut()
        .unwrap()
        .insert_text("edited ");
    assert!(window.save_active_file());
    assert!(std::fs::read_to_string(root.join("README.md")).unwrap().contains("edited "));

    // Integrated terminal opens on the remote host.
    assert_eq!(
        window.view.terminal_panel.manager.pty_spawner_label().as_deref(),
        Some("SSH: e2e-remote-window")
    );
    let term_id = window
        .view
        .terminal_panel
        .spawn_pty_shell(None, None, Some(remote_root.clone()))
        .expect("remote pty");
    assert!(window.view.terminal_panel.manager.terminal_mut(&term_id).unwrap().has_pty());

    rt_loop.tick(&mut window);

    // Close the remote: indicator back to local, mount removed, terminals local again.
    rt_loop.close_remote(&mut window);
    assert!(rt_loop.remote_session().is_none());
    assert_eq!(window.view.status_bar.model.item(STATUS_REMOTE_ID).unwrap().text, "$(remote)");
    assert!(!workspace_fs::is_mounted_path(&remote_root));
    assert!(window.view.terminal_panel.manager.pty_spawner_label().is_none());
    let _ = std::fs::remove_dir_all(&root);
}
