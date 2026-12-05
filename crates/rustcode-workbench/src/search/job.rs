//! Cancellable background workspace search job so typing stays responsive on large repositories.

use crate::search::engine::{
    try_search_text_with_open_buffers, OpenEditorBuffer, SearchQuery, SearchResults,
};
use crate::workspace::WorkspaceFolder;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

/// A workspace text search running on a background worker thread.
pub struct SearchJob {
    pub generation: u64,
    cancelled: Arc<AtomicBool>,
    rx: Receiver<Result<SearchResults, String>>,
}

impl SearchJob {
    /// Spawn a background search for `query` across `folders`.
    pub fn spawn(generation: u64, folders: Vec<WorkspaceFolder>, query: SearchQuery) -> Self {
        Self::spawn_with_wake(generation, folders, query, None)
    }

    /// Spawn a background search and invoke `wake` as soon as the worker finishes.
    pub fn spawn_with_wake(
        generation: u64,
        folders: Vec<WorkspaceFolder>,
        query: SearchQuery,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self::spawn_with_buffers(generation, folders, query, Vec::new(), wake)
    }

    /// Spawn a background search including live open/dirty/untitled editor buffers.
    pub fn spawn_with_buffers(
        generation: u64,
        folders: Vec<WorkspaceFolder>,
        query: SearchQuery,
        open_buffers: Vec<OpenEditorBuffer>,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancelled);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = try_search_text_with_open_buffers(
                &folders,
                &query,
                &open_buffers,
                Some(&cancel_flag),
            );
            if !cancel_flag.load(Ordering::Relaxed) {
                let _ = tx.send(result);
            }
            if let Some(cb) = wake {
                cb();
            }
        });
        Self {
            generation,
            cancelled,
            rx,
        }
    }

    /// Signal the background walker to stop at the next entry.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// Non-blocking poll for completion. Returns `Some((generation, result))` once finished,
    /// or `None` if still running.
    pub fn try_take(slot: &mut Option<Self>) -> Option<(u64, Option<Result<SearchResults, String>>)> {
        let answer = match slot.as_ref()?.rx.try_recv() {
            Ok(res) => Some(res),
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => return None,
        };
        slot.take().map(|job| (job.generation, answer))
    }
}

impl Drop for SearchJob {
    fn drop(&mut self) {
        self.cancel();
    }
}
