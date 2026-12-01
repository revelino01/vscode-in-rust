//! The synchronous workbench-facing bridge: `workspace_fs` routing of
//! `vscode-remote://` paths through the tunnel, and remote integrated terminals via
//! `TerminalManager`'s `PtySpawner` hook.

use rustcode_platform::workspace_fs;
use rustcode_remote::{
    workspace_path, RemoteAuthority, RemoteClient, RemotePtySpawner, RemoteServer, RemoteWorkspaceFs,
    ServerConfig,
};
use rustcode_terminal::TerminalManager;
use std::sync::Arc;
use std::time::Duration;

fn connect(rt: &tokio::runtime::Runtime) -> Arc<RemoteClient> {
    rt.block_on(async {
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let (sr, sw) = tokio::io::split(server_io);
        let session = RemoteServer::new(ServerConfig::default()).serve(sr, sw);
        tokio::spawn(session.wait());
        let (cr, cw) = tokio::io::split(client_io);
        Arc::new(RemoteClient::connect_io(cr, cw, None).await.unwrap())
    })
}

#[test]
fn mounted_remote_workspace_is_served_through_tunnel() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let client = connect(&rt);
    let authority = RemoteAuthority::parse("ssh-remote+mount-test-host").unwrap();
    let fs = Arc::new(RemoteWorkspaceFs::new(authority.clone(), Arc::clone(&client), rt.handle().clone()));
    let prefix = fs.mount_prefix();
    workspace_fs::mount(prefix.clone(), fs);

    let local_root = std::env::temp_dir().join(format!("rustcode-mount-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(local_root.join("src")).unwrap();
    std::fs::write(local_root.join("src").join("lib.rs"), "pub fn a() {}\n").unwrap();
    let remote_root = workspace_path(&authority, &local_root.display().to_string());

    assert!(workspace_fs::is_mounted_path(&remote_root));
    assert!(workspace_fs::is_dir(&remote_root));
    let entries = workspace_fs::read_dir(&remote_root).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "src");
    assert_eq!(entries[0].kind, workspace_fs::WorkspaceEntryKind::Directory);

    let lib = workspace_fs::join(&remote_root, "src/lib.rs");
    assert_eq!(workspace_fs::read_to_string(&lib).unwrap(), "pub fn a() {}\n");
    workspace_fs::write(&lib, "pub fn b() {}\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(local_root.join("src").join("lib.rs")).unwrap(),
        "pub fn b() {}\n"
    );
    let new_dir = workspace_fs::join(&remote_root, "docs/api");
    workspace_fs::create_dir_all(&new_dir).unwrap();
    assert!(local_root.join("docs").join("api").is_dir());
    workspace_fs::rename(&lib, workspace_fs::join(&remote_root, "src/renamed.rs")).unwrap();
    assert!(local_root.join("src").join("renamed.rs").is_file());
    workspace_fs::remove_dir_all(workspace_fs::join(&remote_root, "docs")).unwrap();
    assert!(!local_root.join("docs").exists());
    assert_eq!(
        workspace_fs::read(workspace_fs::join(&remote_root, "missing.txt")).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(
        workspace_fs::mount_label(&remote_root).as_deref(),
        Some("SSH: mount-test-host")
    );

    // Remote integrated terminal through TerminalManager's spawner hook.
    let mut terminals = TerminalManager::new();
    terminals.set_pty_spawner(Some(Arc::new(RemotePtySpawner::new(
        authority.clone(),
        Arc::clone(&client),
        rt.handle().clone(),
        Some(local_root.display().to_string()),
    ))));
    assert_eq!(terminals.pty_spawner_label().as_deref(), Some("SSH: mount-test-host"));
    let id = terminals
        .create_pty_terminal(Some("remote"), None, Some(remote_root.clone()), 24, 80)
        .unwrap()
        .id
        .clone();
    assert!(terminals.terminal_mut(&id).unwrap().has_pty());

    workspace_fs::unmount(&prefix);
    assert!(!workspace_fs::is_mounted_path(&remote_root));
    rt.block_on(client.shutdown());
    rt.shutdown_timeout(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&local_root);
}
