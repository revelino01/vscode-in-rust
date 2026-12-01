//! Bridges a [`RemoteConnection`](crate::RemoteConnection) into the synchronous
//! workbench: a [`WorkspaceFileSystem`] mounted at `vscode-remote://<authority>` and a
//! [`PtySpawner`] that opens integrated-terminal shells on the remote host.

use crate::authority::{RemoteAuthority, RemoteUri};
use crate::client::{RemoteClient, RemotePtyOptions};
use crate::protocol::{RemoteError, RemoteFileType};
use rustcode_platform::workspace_fs::{WorkspaceEntryKind, WorkspaceFileSystem, WorkspaceMetadata};
use rustcode_terminal::{PtyBackend, PtySpawner};
use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

/// Default timeout for blocking remote filesystem calls from the UI thread.
pub const BLOCKING_TIMEOUT: Duration = Duration::from_secs(30);

/// Run `fut` on `handle` and wait for it from synchronous code (UI thread or a
/// multi-threaded runtime worker).
pub fn block_on_handle<F, T>(handle: &tokio::runtime::Handle, timeout: Duration, fut: F) -> Result<T, RemoteError>
where
    F: Future<Output = Result<T, RemoteError>> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    handle.spawn(async move {
        let _ = tx.send(fut.await);
    });
    let wait = move || match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => Err(RemoteError::new(
            RemoteError::TIMEOUT,
            format!("remote operation timed out after {timeout:?}"),
        )),
    };
    match tokio::runtime::Handle::try_current() {
        Ok(current) if current.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(wait)
        }
        Ok(_) => Err(RemoteError::internal(
            "cannot block on remote I/O from a current-thread Tokio runtime",
        )),
        Err(_) => wait(),
    }
}

fn to_io(err: RemoteError) -> io::Error {
    let kind = match err.code.as_str() {
        RemoteError::NOT_FOUND => io::ErrorKind::NotFound,
        RemoteError::EXISTS => io::ErrorKind::AlreadyExists,
        RemoteError::NO_PERMISSIONS | RemoteError::UNAUTHORIZED => io::ErrorKind::PermissionDenied,
        RemoteError::TIMEOUT => io::ErrorKind::TimedOut,
        RemoteError::CONNECTION_CLOSED => io::ErrorKind::NotConnected,
        RemoteError::IS_DIRECTORY => io::ErrorKind::IsADirectory,
        RemoteError::NOT_DIRECTORY => io::ErrorKind::NotADirectory,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, err.to_string())
}

fn kind_of(t: RemoteFileType) -> WorkspaceEntryKind {
    match t {
        RemoteFileType::File => WorkspaceEntryKind::File,
        RemoteFileType::Directory => WorkspaceEntryKind::Directory,
        _ => WorkspaceEntryKind::Other,
    }
}

/// `WorkspaceFileSystem` backed by the remote tunnel.
pub struct RemoteWorkspaceFs {
    authority: RemoteAuthority,
    client: Arc<RemoteClient>,
    handle: tokio::runtime::Handle,
    timeout: Duration,
}

impl RemoteWorkspaceFs {
    pub fn new(authority: RemoteAuthority, client: Arc<RemoteClient>, handle: tokio::runtime::Handle) -> Self {
        Self {
            authority,
            client,
            handle,
            timeout: BLOCKING_TIMEOUT,
        }
    }

    /// Mount prefix (`vscode-remote://<authority>`).
    pub fn mount_prefix(&self) -> String {
        mount_prefix(&self.authority)
    }

    fn remote_path(&self, uri: &str) -> io::Result<String> {
        let parsed = RemoteUri::parse_workspace_path(uri)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        Ok(parsed.remote_path())
    }

    fn run<F, T>(&self, fut: F) -> io::Result<T>
    where
        F: Future<Output = Result<T, RemoteError>> + Send + 'static,
        T: Send + 'static,
    {
        block_on_handle(&self.handle, self.timeout, fut).map_err(to_io)
    }
}

/// `vscode-remote://<authority>` prefix used for mounts and workspace paths.
pub fn mount_prefix(authority: &RemoteAuthority) -> String {
    format!("vscode-remote://{}", authority.to_authority_string())
}

/// Workspace path (as carried by the workbench) for a remote folder.
pub fn workspace_path(authority: &RemoteAuthority, remote_folder: &str) -> std::path::PathBuf {
    let mut folder = remote_folder.replace('\\', "/");
    if !folder.starts_with('/') {
        folder.insert(0, '/');
    }
    std::path::PathBuf::from(format!("{}{}", mount_prefix(authority), folder))
}

impl WorkspaceFileSystem for RemoteWorkspaceFs {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        self.run(async move { fs.read_file(&p).await })
    }

    fn write(&self, path: &str, contents: &[u8]) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let data = contents.to_vec();
        self.run(async move { fs.write_file(&p, &data, true, true).await })
    }

    fn metadata(&self, path: &str) -> io::Result<WorkspaceMetadata> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let stat = self.run(async move { fs.stat(&p).await })?;
        Ok(WorkspaceMetadata {
            kind: kind_of(stat.file_type),
            len: stat.size,
            modified: Some(UNIX_EPOCH + Duration::from_millis(stat.mtime)),
            readonly: stat.readonly,
        })
    }

    fn read_dir(&self, path: &str) -> io::Result<Vec<(String, WorkspaceEntryKind)>> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let entries = self.run(async move { fs.read_dir(&p).await })?;
        Ok(entries.into_iter().map(|e| (e.name, kind_of(e.file_type))).collect())
    }

    fn create_dir_all(&self, path: &str) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        self.run(async move { fs.create_dir(&p).await })
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        self.run(async move { fs.delete(&p, false).await })
    }

    fn remove_dir_all(&self, path: &str) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        self.run(async move { fs.delete(&p, true).await })
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let a = self.remote_path(from)?;
        let b = self.remote_path(to)?;
        let fs = self.client.fs();
        self.run(async move { fs.rename(&a, &b, false).await })
    }

    fn label(&self) -> String {
        self.authority.label()
    }
}

/// Integrated-terminal spawner that opens shells on the remote host.
pub struct RemotePtySpawner {
    authority: RemoteAuthority,
    client: Arc<RemoteClient>,
    handle: tokio::runtime::Handle,
    default_cwd: Option<String>,
}

impl RemotePtySpawner {
    pub fn new(
        authority: RemoteAuthority,
        client: Arc<RemoteClient>,
        handle: tokio::runtime::Handle,
        default_cwd: Option<String>,
    ) -> Self {
        Self {
            authority,
            client,
            handle,
            default_cwd,
        }
    }
}

impl PtySpawner for RemotePtySpawner {
    fn spawn_pty(
        &self,
        shell: Option<&str>,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        rows: u16,
        cols: u16,
    ) -> Result<Box<dyn PtyBackend>, String> {
        let cwd_text = cwd.to_string_lossy().to_string();
        let remote_cwd = if RemoteUri::is_remote_uri(&cwd_text) {
            RemoteUri::parse_workspace_path(&cwd_text)
                .ok()
                .map(|u| u.remote_path())
        } else {
            // Local cwd values (e.g. ".") are meaningless on the remote host.
            None
        }
        .or_else(|| self.default_cwd.clone());
        // A local default shell path (e.g. C:\Windows\cmd.exe) is not valid remotely.
        let program = shell
            .filter(|s| !s.contains('\\') && !s.ends_with(".exe"))
            .unwrap_or("")
            .to_string();
        let options = RemotePtyOptions {
            program,
            args: Vec::new(),
            cwd: remote_cwd,
            env: env.clone(),
            rows,
            cols,
        };
        let client = Arc::clone(&self.client);
        let pty = block_on_handle(&self.handle, BLOCKING_TIMEOUT, async move { client.spawn_pty(options).await })
            .map_err(|e| e.to_string())?;
        Ok(Box::new(pty))
    }

    fn label(&self) -> Option<String> {
        Some(self.authority.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_paths_and_prefixes() {
        let a = RemoteAuthority::parse("ssh-remote+box").unwrap();
        assert_eq!(mount_prefix(&a), "vscode-remote://ssh-remote+box");
        assert_eq!(
            workspace_path(&a, "/home/me/proj"),
            std::path::PathBuf::from("vscode-remote://ssh-remote+box/home/me/proj")
        );
        assert_eq!(
            workspace_path(&a, r"C:\src"),
            std::path::PathBuf::from("vscode-remote://ssh-remote+box/C:/src")
        );
    }

    #[test]
    fn remote_errors_map_to_io_kinds() {
        assert_eq!(to_io(RemoteError::new(RemoteError::NOT_FOUND, "x")).kind(), io::ErrorKind::NotFound);
        assert_eq!(to_io(RemoteError::connection_closed()).kind(), io::ErrorKind::NotConnected);
    }

    #[test]
    fn block_on_handle_from_plain_thread() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let v = block_on_handle(rt.handle(), Duration::from_secs(5), async { Ok::<_, RemoteError>(42) }).unwrap();
        assert_eq!(v, 42);
        let err = block_on_handle(rt.handle(), Duration::from_millis(20), async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok::<_, RemoteError>(())
        })
        .unwrap_err();
        assert_eq!(err.code, RemoteError::TIMEOUT);
    }
}
