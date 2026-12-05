//! Bridges a [`RemoteConnection`](crate::RemoteConnection) into the workbench:
//! a **non-blocking** [`RemoteWorkspaceFs`] mounted at `vscode-remote://<authority>` (with
//! native async RPC futures, bounded timeouts, generation & per-operation cancellation,
//! zero locks held across `.await`, and safe synchronous [`WorkspaceFileSystem`] fallback)
//! and a [`RemotePtySpawner`] opening integrated-terminal shells on the remote host.

#![forbid(unsafe_code)]

use crate::authority::{RemoteAuthority, RemoteUri};
use crate::client::{RemoteClient, RemotePtyOptions};
use crate::protocol::{RemoteError, RemoteFileType};
use rustcode_platform::workspace_fs::{WorkspaceEntryKind, WorkspaceFileSystem, WorkspaceMetadata};
use rustcode_terminal::{PtyBackend, PtySpawner};
use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

/// Default timeout for remote filesystem calls.
pub const BLOCKING_TIMEOUT: Duration = Duration::from_secs(30);

/// Cancellation token for an individual remote filesystem operation.
#[derive(Debug, Clone)]
pub struct FsCancelToken {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
}

impl Default for FsCancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl FsCancelToken {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx: Arc::new(tx),
            rx,
        }
    }

    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

/// Handle to a non-blocking remote filesystem operation spawned on the Tokio runtime.
/// UI frame loops can poll [`Self::try_recv`] without blocking or abort via [`Self::cancel`].
pub struct PendingFsOp<T> {
    rx: oneshot::Receiver<io::Result<T>>,
    task: JoinHandle<()>,
    cancel: FsCancelToken,
}

impl<T> PendingFsOp<T> {
    /// Poll for completion without blocking the caller thread.
    pub fn try_recv(&mut self) -> Option<io::Result<T>> {
        match self.rx.try_recv() {
            Ok(res) => Some(res),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(oneshot::error::TryRecvError::Closed) => Some(Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "remote filesystem operation cancelled",
            ))),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Cancel and abort the in-flight RPC task.
    pub fn cancel(&self) {
        self.cancel.cancel();
        self.task.abort();
    }

    /// Await completion asynchronously.
    pub async fn wait(self) -> io::Result<T> {
        self.rx.await.unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "remote filesystem operation cancelled",
            ))
        })
    }
}

/// Run `fut` on `handle` with a bounded timeout, aborting the task if it times out or is
/// cancelled. Safe to call from plain threads, multi-threaded Tokio worker threads (via
/// `block_in_place`, never panicking in `block_on`), and *separate* current-thread runtimes.
pub fn block_on_handle<F, T>(
    handle: &tokio::runtime::Handle,
    timeout: Duration,
    fut: F,
) -> Result<T, RemoteError>
where
    F: Future<Output = Result<T, RemoteError>> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let task = handle.spawn(async move {
        let outcome = match tokio::time::timeout(timeout, fut).await {
            Ok(result) => result,
            Err(_) => Err(RemoteError::new(
                RemoteError::TIMEOUT,
                format!("remote operation timed out after {timeout:?}"),
            )),
        };
        let _ = tx.send(outcome);
    });
    let abort_handle = task.abort_handle();
    let wait = move || match rx.recv_timeout(timeout + Duration::from_millis(50)) {
        Ok(result) => result,
        Err(_) => {
            abort_handle.abort();
            Err(RemoteError::new(
                RemoteError::TIMEOUT,
                format!("remote operation timed out after {timeout:?}"),
            ))
        }
    };
    match tokio::runtime::Handle::try_current() {
        Ok(current) if current.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(wait)
        }
        Ok(current) if current.id() != handle.id() => {
            // Driving a distinct Tokio runtime (e.g. background multi-thread runtime) cannot
            // deadlock this current-thread runtime.
            wait()
        }
        Ok(_) => {
            task.abort();
            Err(RemoteError::internal(
                "cannot block on remote I/O from the same current-thread Tokio runtime; use async RemoteWorkspaceFs methods",
            ))
        }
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

/// Non-blocking `WorkspaceFileSystem` backed by the remote tunnel.
///
/// Holds no mutexes across `.await`, enforces bounded timeouts on every RPC, supports both
/// per-operation [`FsCancelToken`] and whole-mount [`Self::cancel_all`], exposes pure async
/// methods + [`PendingFsOp`] polling handles for non-blocking UI loops, and implements the
/// synchronous [`WorkspaceFileSystem`] trait safely without panicking inside multi-threaded
/// Tokio runtimes.
#[derive(Clone)]
pub struct RemoteWorkspaceFs {
    authority: RemoteAuthority,
    client: Arc<RemoteClient>,
    handle: tokio::runtime::Handle,
    timeout: Duration,
    cancel_gen: Arc<AtomicU64>,
    cancel_tx: Arc<watch::Sender<u64>>,
}

impl RemoteWorkspaceFs {
    pub fn new(
        authority: RemoteAuthority,
        client: Arc<RemoteClient>,
        handle: tokio::runtime::Handle,
    ) -> Self {
        let (cancel_tx, _) = watch::channel(0u64);
        Self {
            authority,
            client,
            handle,
            timeout: BLOCKING_TIMEOUT,
            cancel_gen: Arc::new(AtomicU64::new(0)),
            cancel_tx: Arc::new(cancel_tx),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Cancel all currently in-flight async and synchronous remote filesystem operations.
    pub fn cancel_all(&self) {
        let next = self.cancel_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.cancel_tx.send(next);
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

    async fn run_async_inner<F, T>(
        timeout: Duration,
        mut gen_rx: watch::Receiver<u64>,
        start_gen: u64,
        token: Option<FsCancelToken>,
        fut: F,
    ) -> io::Result<T>
    where
        F: Future<Output = Result<T, RemoteError>>,
    {
        if *gen_rx.borrow() != start_gen {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "remote filesystem operation cancelled",
            ));
        }
        if token.as_ref().is_some_and(FsCancelToken::is_cancelled) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "remote filesystem operation cancelled",
            ));
        }

        let cancel_all_fut = async move {
            while gen_rx.changed().await.is_ok() {
                if *gen_rx.borrow() != start_gen {
                    return;
                }
            }
            std::future::pending::<()>().await;
        };

        let token_fut = async move {
            match token {
                Some(t) => t.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            _ = token_fut => Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "remote filesystem operation cancelled",
            )),
            _ = cancel_all_fut => Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "remote filesystem operation cancelled",
            )),
            timed = tokio::time::timeout(timeout, fut) => match timed {
                Ok(res) => res.map_err(to_io),
                Err(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("remote operation timed out after {timeout:?}"),
                )),
            }
        }
    }

    fn run_sync<F, T>(&self, fut: F) -> io::Result<T>
    where
        F: Future<Output = Result<T, RemoteError>> + Send + 'static,
        T: Send + 'static,
    {
        let timeout = self.timeout;
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        let gen_rx = self.cancel_tx.subscribe();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let task = self.handle.spawn(async move {
            let outcome = Self::run_async_inner(timeout, gen_rx, start_gen, None, fut).await;
            let _ = tx.send(outcome);
        });
        let abort = task.abort_handle();
        let wait = move || match rx.recv_timeout(timeout + Duration::from_millis(50)) {
            Ok(res) => res,
            Err(_) => {
                abort.abort();
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("remote operation timed out after {timeout:?}"),
                ))
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(current)
                if current.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
            {
                tokio::task::block_in_place(wait)
            }
            Ok(current) if current.id() != self.handle.id() => wait(),
            Ok(_) => {
                task.abort();
                Err(io::Error::other(
                    "cannot block on remote I/O from the same current-thread Tokio runtime; call *_async instead",
                ))
            }
            Err(_) => wait(),
        }
    }

    fn spawn_op<F, T>(&self, fut: F) -> PendingFsOp<T>
    where
        F: Future<Output = Result<T, RemoteError>> + Send + 'static,
        T: Send + 'static,
    {
        let timeout = self.timeout;
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        let gen_rx = self.cancel_tx.subscribe();
        let cancel = FsCancelToken::new();
        let op_cancel = cancel.clone();
        let (tx, rx) = oneshot::channel();
        let task = self.handle.spawn(async move {
            let res =
                Self::run_async_inner(timeout, gen_rx, start_gen, Some(op_cancel), fut).await;
            let _ = tx.send(res);
        });
        PendingFsOp { rx, task, cancel }
    }

    // ---- Non-blocking async RPC API ----

    pub async fn read_async(&self, path: &str) -> io::Result<Vec<u8>> {
        self.read_cancellable(path, None).await
    }

    pub async fn read_cancellable(
        &self,
        path: &str,
        cancel: Option<FsCancelToken>,
    ) -> io::Result<Vec<u8>> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        Self::run_async_inner(
            self.timeout,
            self.cancel_tx.subscribe(),
            start_gen,
            cancel,
            async move { fs.read_file(&p).await },
        )
        .await
    }

    pub async fn write_async(&self, path: &str, contents: &[u8]) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let data = contents.to_vec();
        let fs = self.client.fs();
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        Self::run_async_inner(
            self.timeout,
            self.cancel_tx.subscribe(),
            start_gen,
            None,
            async move { fs.write_file(&p, &data, true, true).await },
        )
        .await
    }

    pub async fn metadata_async(&self, path: &str) -> io::Result<WorkspaceMetadata> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        let stat = Self::run_async_inner(
            self.timeout,
            self.cancel_tx.subscribe(),
            start_gen,
            None,
            async move { fs.stat(&p).await },
        )
        .await?;
        Ok(WorkspaceMetadata {
            kind: kind_of(stat.file_type),
            len: stat.size,
            modified: Some(UNIX_EPOCH + Duration::from_millis(stat.mtime)),
            readonly: stat.readonly,
        })
    }

    pub async fn read_dir_async(&self, path: &str) -> io::Result<Vec<(String, WorkspaceEntryKind)>> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        let entries = Self::run_async_inner(
            self.timeout,
            self.cancel_tx.subscribe(),
            start_gen,
            None,
            async move { fs.read_dir(&p).await },
        )
        .await?;
        Ok(entries
            .into_iter()
            .map(|e| (e.name, kind_of(e.file_type)))
            .collect())
    }

    pub async fn create_dir_all_async(&self, path: &str) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        Self::run_async_inner(
            self.timeout,
            self.cancel_tx.subscribe(),
            start_gen,
            None,
            async move { fs.create_dir(&p).await },
        )
        .await
    }

    pub async fn remove_file_async(&self, path: &str) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        Self::run_async_inner(
            self.timeout,
            self.cancel_tx.subscribe(),
            start_gen,
            None,
            async move { fs.delete(&p, false).await },
        )
        .await
    }

    pub async fn remove_dir_all_async(&self, path: &str) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        Self::run_async_inner(
            self.timeout,
            self.cancel_tx.subscribe(),
            start_gen,
            None,
            async move { fs.delete(&p, true).await },
        )
        .await
    }

    pub async fn rename_async(&self, from: &str, to: &str) -> io::Result<()> {
        let a = self.remote_path(from)?;
        let b = self.remote_path(to)?;
        let fs = self.client.fs();
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        Self::run_async_inner(
            self.timeout,
            self.cancel_tx.subscribe(),
            start_gen,
            None,
            async move { fs.rename(&a, &b, false).await },
        )
        .await
    }

    // ---- Non-blocking polling handles for synchronous UI loops ----

    pub fn spawn_read(&self, path: &str) -> io::Result<PendingFsOp<Vec<u8>>> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        Ok(self.spawn_op(async move { fs.read_file(&p).await }))
    }

    pub fn spawn_write(&self, path: &str, contents: Vec<u8>) -> io::Result<PendingFsOp<()>> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        Ok(self.spawn_op(async move { fs.write_file(&p, &contents, true, true).await }))
    }

    pub fn spawn_metadata(&self, path: &str) -> io::Result<PendingFsOp<WorkspaceMetadata>> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        Ok(self.spawn_op(async move {
            let stat = fs.stat(&p).await?;
            Ok(WorkspaceMetadata {
                kind: kind_of(stat.file_type),
                len: stat.size,
                modified: Some(UNIX_EPOCH + Duration::from_millis(stat.mtime)),
                readonly: stat.readonly,
            })
        }))
    }

    pub fn spawn_read_dir(
        &self,
        path: &str,
    ) -> io::Result<PendingFsOp<Vec<(String, WorkspaceEntryKind)>>> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        Ok(self.spawn_op(async move {
            let entries = fs.read_dir(&p).await?;
            Ok(entries
                .into_iter()
                .map(|e| (e.name, kind_of(e.file_type)))
                .collect())
        }))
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
        self.run_sync(async move { fs.read_file(&p).await })
    }

    fn write(&self, path: &str, contents: &[u8]) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let data = contents.to_vec();
        self.run_sync(async move { fs.write_file(&p, &data, true, true).await })
    }

    fn metadata(&self, path: &str) -> io::Result<WorkspaceMetadata> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        let stat = self.run_sync(async move { fs.stat(&p).await })?;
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
        let entries = self.run_sync(async move { fs.read_dir(&p).await })?;
        Ok(entries
            .into_iter()
            .map(|e| (e.name, kind_of(e.file_type)))
            .collect())
    }

    fn create_dir_all(&self, path: &str) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        self.run_sync(async move { fs.create_dir(&p).await })
    }

    fn remove_file(&self, path: &str) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        self.run_sync(async move { fs.delete(&p, false).await })
    }

    fn remove_dir_all(&self, path: &str) -> io::Result<()> {
        let p = self.remote_path(path)?;
        let fs = self.client.fs();
        self.run_sync(async move { fs.delete(&p, true).await })
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let a = self.remote_path(from)?;
        let b = self.remote_path(to)?;
        let fs = self.client.fs();
        self.run_sync(async move { fs.rename(&a, &b, false).await })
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
        let pty = block_on_handle(&self.handle, BLOCKING_TIMEOUT, async move {
            client.spawn_pty(options).await
        })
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
    use crate::{RemoteServer, ServerConfig};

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
        assert_eq!(
            to_io(RemoteError::new(RemoteError::NOT_FOUND, "x")).kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            to_io(RemoteError::connection_closed()).kind(),
            io::ErrorKind::NotConnected
        );
    }

    #[test]
    fn block_on_handle_from_plain_thread_and_separate_current_thread() {
        let bg = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let v = block_on_handle(bg.handle(), Duration::from_secs(5), async {
            Ok::<_, RemoteError>(42)
        })
        .unwrap();
        assert_eq!(v, 42);
        let err = block_on_handle(bg.handle(), Duration::from_millis(20), async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok::<_, RemoteError>(())
        })
        .unwrap_err();
        assert_eq!(err.code, RemoteError::TIMEOUT);

        // Separate current-thread runtime driving `bg` succeeds without panicking.
        let ui = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cross = ui.block_on(async {
            block_on_handle(bg.handle(), Duration::from_secs(5), async {
                Ok::<_, RemoteError>(99)
            })
        });
        assert_eq!(cross.unwrap(), 99);

        // Same current-thread runtime returns a clean error rather than deadlocking.
        let same = ui.block_on(async {
            let h = tokio::runtime::Handle::current();
            block_on_handle(&h, Duration::from_secs(1), async {
                Ok::<_, RemoteError>(1)
            })
        });
        assert!(same.is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn non_blocking_async_and_cancellable_remote_workspace_fs() {
        let (c_io, s_io) = tokio::io::duplex(256 * 1024);
        let (sr, sw) = tokio::io::split(s_io);
        tokio::spawn(RemoteServer::new(ServerConfig::default()).serve(sr, sw).wait());
        let (cr, cw) = tokio::io::split(c_io);
        let client = Arc::new(RemoteClient::connect_io(cr, cw, None).await.unwrap());
        let auth = RemoteAuthority::parse("wsl+Ubuntu").unwrap();
        let fs = RemoteWorkspaceFs::new(auth.clone(), client, tokio::runtime::Handle::current());

        let dir = tempfile::tempdir().unwrap();
        let uri = workspace_path(&auth, &dir.path().join("hello.txt").display().to_string())
            .to_string_lossy()
            .to_string();

        fs.write_async(&uri, b"async-ok").await.unwrap();
        assert_eq!(fs.read_async(&uri).await.unwrap(), b"async-ok");
        assert_eq!(fs.metadata_async(&uri).await.unwrap().len, 8);

        // Synchronous trait method inside multi-threaded Tokio does NOT panic.
        assert_eq!(WorkspaceFileSystem::read(&fs, &uri).unwrap(), b"async-ok");

        // Pre-cancelled token aborts immediately with Interrupted.
        let token = FsCancelToken::new();
        token.cancel();
        let err = fs.read_cancellable(&uri, Some(token)).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);

        // PendingFsOp polling handle completes asynchronously.
        let op = fs.spawn_read(&uri).unwrap();
        assert_eq!(op.wait().await.unwrap(), b"async-ok");

        // Whole-mount cancel_all increments generation cleanly.
        let slow_token = FsCancelToken::new();
        let t2 = slow_token.clone();
        let (_, rx) = watch::channel(0u64);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            t2.cancel();
        });
        let cancelled = RemoteWorkspaceFs::run_async_inner(
            Duration::from_secs(5),
            rx,
            0,
            Some(slow_token),
            async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok::<_, RemoteError>(())
            },
        )
        .await
        .unwrap_err();
        assert_eq!(cancelled.kind(), io::ErrorKind::Interrupted);
    }
}
