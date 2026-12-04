//! `git` queries behind blame, the timeline and the change lists.
//!
//! In a large repository each of these can take seconds, so the desktop app runs them on
//! their own threads and collects the answers on a later tick.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::UNIX_EPOCH;

use rustcode_protocols::git::{
    format_relative_time_now, BlameLine, CommitInfo, GitBackend, ScmRepository,
};

/// One query running on its own thread. `key` records what was asked.
pub(super) struct GitJob<K, T> {
    pub key: K,
    answer: Receiver<T>,
}

impl<K, T: Send + 'static> GitJob<K, T> {
    pub fn spawn(key: K, query: impl FnOnce() -> T + Send + 'static) -> Self {
        let (sender, answer) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(query());
        });
        Self { key, answer }
    }
}

/// Remove and return a finished job. The answer is `None` when its thread died.
pub(super) fn take_finished<K, T>(slot: &mut Option<GitJob<K, T>>) -> Option<(K, Option<T>)> {
    let answer = match slot.as_ref()?.answer.try_recv() {
        Ok(value) => Some(value),
        Err(TryRecvError::Disconnected) => None,
        Err(TryRecvError::Empty) => return None,
    };
    slot.take().map(|job| (job.key, answer))
}

/// What a blame result describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BlameKey {
    pub uri: String,
    pub path: PathBuf,
    pub head_oid: String,
    pub file_version: u64,
}

#[derive(Debug, Clone)]
pub(super) struct CachedFileBlame {
    pub head_oid: String,
    pub file_version: u64,
    /// Keyed by 1-based line.
    pub lines: HashMap<usize, BlameLine>,
    /// Keyed by 0-based line.
    pub formatted: HashMap<usize, String>,
}

#[derive(Default)]
pub(super) struct GitJobs {
    pub history: Option<GitJob<PathBuf, Vec<CommitInfo>>>,
    pub blame: Option<GitJob<BlameKey, CachedFileBlame>>,
    pub status: Option<GitJob<(), Option<ScmRepository>>>,
    /// A refresh was asked for while one was already running.
    pub status_dirty: bool,
}

/// Changes when the file on disk changes. `git blame` reads that file, not the buffer.
pub(super) fn disk_stamp(path: &Path) -> u64 {
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |age| age.as_nanos() as u64);
    modified ^ meta.len().rotate_left(32)
}

pub(super) fn load_blame(
    backend: &dyn GitBackend,
    relative_path: &Path,
    head_oid: String,
    file_version: u64,
) -> CachedFileBlame {
    let mut lines = HashMap::new();
    let mut formatted = HashMap::new();
    for line in backend.blame(relative_path).unwrap_or_default() {
        if line.line == 0 {
            continue;
        }
        let text = if line.is_uncommitted {
            "Not Committed Yet".to_string()
        } else {
            let when = format_relative_time_now(line.author_time);
            if line.summary.is_empty() {
                format!("{}, {}", line.author, when)
            } else {
                format!("{}, {} • {}", line.author, when, line.summary)
            }
        };
        formatted.insert(line.line - 1, text);
        lines.insert(line.line, line);
    }
    CachedFileBlame {
        head_oid,
        file_version,
        lines,
        formatted,
    }
}
