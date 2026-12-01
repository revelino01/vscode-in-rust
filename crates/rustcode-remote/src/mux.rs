//! Symmetric frame multiplexer running over any `AsyncRead`/`AsyncWrite` pair.
//!
//! A [`Mux`] owns one reader task and one writer task for the underlying
//! stream. It correlates request/response ids, dispatches notifications, and
//! routes `Data`/`Eof`/`Close` frames into per-channel [`ChannelReader`]s.
//! Channels expose plain `AsyncRead`/`AsyncWrite` halves so existing transports
//! (LSP, DAP, extension-host RPC) can run over the tunnel unchanged.

use crate::protocol::{ByteBuf, Frame, RemoteError, MAX_DATA_CHUNK};
use parking_lot::Mutex;
use rustcode_protocols::codec::{read_framed_message, write_framed_message};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::{mpsc, oneshot, watch};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Maximum bytes buffered for channels that received data before being registered.
const MAX_ORPHAN_BYTES: usize = 16 * 1024 * 1024;

/// Successful RPC reply.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reply {
    pub result: Value,
    pub bytes: Option<Vec<u8>>,
}

impl Reply {
    pub fn value(result: Value) -> Self {
        Self {
            result,
            bytes: None,
        }
    }

    pub fn with_bytes(result: Value, bytes: Vec<u8>) -> Self {
        Self {
            result,
            bytes: Some(bytes),
        }
    }
}

/// A request delivered to a [`MuxHandler`].
#[derive(Debug, Clone, PartialEq)]
pub struct IncomingRequest {
    pub method: String,
    pub params: Value,
    pub bytes: Option<Vec<u8>>,
}

/// Server-side (or peer-side) request handler.
pub trait MuxHandler: Send + Sync + 'static {
    fn handle_request(&self, mux: Mux, request: IncomingRequest)
        -> BoxFuture<Result<Reply, RemoteError>>;

    /// Notifications are dispatched inline on the reader task: keep them short.
    fn handle_notification(&self, _mux: &Mux, _method: &str, _params: &Value) {}

    /// The peer closed a channel.
    fn channel_closed(&self, _mux: &Mux, _channel: u32) {}

    /// The underlying connection closed.
    fn connection_closed(&self) {}
}

/// Determines channel-id parity so both peers can allocate without collisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuxRole {
    /// Allocates odd channel ids.
    Client,
    /// Allocates even channel ids.
    Server,
}

#[derive(Debug)]
enum ChannelEvent {
    Data(Vec<u8>),
    Eof,
}

type NotifyListener = Arc<dyn Fn(&str, &Value) + Send + Sync>;
type PendingReply = oneshot::Sender<Result<Reply, RemoteError>>;

#[derive(Default)]
struct OrphanBuffer {
    events: HashMap<u32, Vec<ChannelEvent>>,
    bytes: usize,
}

struct MuxInner {
    out_tx: mpsc::UnboundedSender<Frame>,
    pending: Mutex<HashMap<u64, PendingReply>>,
    channels: Mutex<HashMap<u32, mpsc::UnboundedSender<ChannelEvent>>>,
    orphans: Mutex<OrphanBuffer>,
    next_id: AtomicU64,
    next_channel: AtomicU32,
    listeners: Mutex<Vec<NotifyListener>>,
    closed: AtomicBool,
    closed_tx: watch::Sender<bool>,
    handler: Option<Arc<dyn MuxHandler>>,
}

impl MuxInner {
    fn mark_closed(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending: Vec<PendingReply> = self.pending.lock().drain().map(|(_, tx)| tx).collect();
        for tx in pending {
            let _ = tx.send(Err(RemoteError::connection_closed()));
        }
        self.channels.lock().clear();
        *self.orphans.lock() = OrphanBuffer::default();
        let _ = self.closed_tx.send(true);
        if let Some(handler) = &self.handler {
            handler.connection_closed();
        }
    }

    fn route_channel_event(&self, ch: u32, event: ChannelEvent) {
        let sender = self.channels.lock().get(&ch).cloned();
        match sender {
            Some(tx) => {
                let _ = tx.send(event);
            }
            None => {
                let mut orphans = self.orphans.lock();
                let size = match &event {
                    ChannelEvent::Data(d) => d.len(),
                    ChannelEvent::Eof => 0,
                };
                if orphans.bytes + size <= MAX_ORPHAN_BYTES {
                    orphans.bytes += size;
                    orphans.events.entry(ch).or_default().push(event);
                }
            }
        }
    }
}

/// Cloneable handle to a running multiplexed connection.
#[derive(Clone)]
pub struct Mux {
    inner: Arc<MuxInner>,
}

impl std::fmt::Debug for Mux {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mux")
            .field("closed", &self.is_closed())
            .field("pending", &self.inner.pending.lock().len())
            .field("channels", &self.inner.channels.lock().len())
            .finish()
    }
}

impl Mux {
    /// Start multiplexing over `reader`/`writer`. Must be called inside a Tokio runtime.
    pub fn start<R, W>(
        reader: R,
        writer: W,
        role: MuxRole,
        handler: Option<Arc<dyn MuxHandler>>,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Frame>();
        let (closed_tx, _closed_rx) = watch::channel(false);
        let inner = Arc::new(MuxInner {
            out_tx,
            pending: Mutex::new(HashMap::new()),
            channels: Mutex::new(HashMap::new()),
            orphans: Mutex::new(OrphanBuffer::default()),
            next_id: AtomicU64::new(1),
            next_channel: AtomicU32::new(match role {
                MuxRole::Client => 1,
                MuxRole::Server => 2,
            }),
            listeners: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
            closed_tx,
            handler,
        });
        let mux = Mux { inner };
        mux.spawn_writer(writer, out_rx);
        mux.spawn_reader(reader);
        mux
    }

    fn spawn_writer<W>(&self, mut writer: W, mut out_rx: mpsc::UnboundedReceiver<Frame>)
    where
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        let mut closed_rx = self.inner.closed_tx.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    maybe_frame = out_rx.recv() => {
                        let Some(frame) = maybe_frame else { break };
                        let bytes = match frame.encode() {
                            Ok(b) => b,
                            Err(_) => continue,
                        };
                        if write_framed_message(&mut writer, &bytes).await.is_err() {
                            break;
                        }
                    }
                    changed = closed_rx.changed() => {
                        if changed.is_err() || *closed_rx.borrow() {
                            // Flush anything already queued (e.g. a final response) before closing.
                            while let Ok(frame) = out_rx.try_recv() {
                                if let Ok(bytes) = frame.encode() {
                                    if write_framed_message(&mut writer, &bytes).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            break;
                        }
                    }
                }
            }
            let _ = writer.shutdown().await;
            inner.mark_closed();
        });
    }

    fn spawn_reader<R>(&self, mut reader: R)
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let mux = self.clone();
        let mut closed_rx = self.inner.closed_tx.subscribe();
        tokio::spawn(async move {
            let mut buffer = Vec::new();
            loop {
                tokio::select! {
                    msg = read_framed_message(&mut reader, &mut buffer) => {
                        match msg {
                            Ok(Some(bytes)) => match Frame::decode(&bytes) {
                                Ok(frame) => mux.dispatch(frame),
                                Err(_) => break,
                            },
                            Ok(None) | Err(_) => break,
                        }
                    }
                    changed = closed_rx.changed() => {
                        if changed.is_err() || *closed_rx.borrow() {
                            break;
                        }
                    }
                }
            }
            mux.inner.mark_closed();
        });
    }

    fn dispatch(&self, frame: Frame) {
        match frame {
            Frame::Request {
                id,
                method,
                params,
                bytes,
            } => {
                let request = IncomingRequest {
                    method,
                    params,
                    bytes: bytes.map(|b| b.0),
                };
                let out_tx = self.inner.out_tx.clone();
                match self.inner.handler.clone() {
                    Some(handler) => {
                        let fut = handler.handle_request(self.clone(), request);
                        tokio::spawn(async move {
                            let frame = match fut.await {
                                Ok(reply) => Frame::Response {
                                    id,
                                    result: reply.result,
                                    error: None,
                                    bytes: reply.bytes.map(ByteBuf),
                                },
                                Err(err) => Frame::Response {
                                    id,
                                    result: Value::Null,
                                    error: Some(err),
                                    bytes: None,
                                },
                            };
                            let _ = out_tx.send(frame);
                        });
                    }
                    None => {
                        let _ = out_tx.send(Frame::Response {
                            id,
                            result: Value::Null,
                            error: Some(RemoteError::new(
                                RemoteError::METHOD_NOT_FOUND,
                                format!("no handler for '{}'", request.method),
                            )),
                            bytes: None,
                        });
                    }
                }
            }
            Frame::Response {
                id,
                result,
                error,
                bytes,
            } => {
                let tx = self.inner.pending.lock().remove(&id);
                if let Some(tx) = tx {
                    let outcome = match error {
                        Some(err) => Err(err),
                        None => Ok(Reply {
                            result,
                            bytes: bytes.map(|b| b.0),
                        }),
                    };
                    let _ = tx.send(outcome);
                }
            }
            Frame::Notify { method, params } => {
                let listeners: Vec<NotifyListener> = self.inner.listeners.lock().clone();
                for listener in listeners {
                    listener(&method, &params);
                }
                if let Some(handler) = &self.inner.handler {
                    handler.handle_notification(self, &method, &params);
                }
            }
            Frame::Data { ch, data } => self.inner.route_channel_event(ch, ChannelEvent::Data(data.0)),
            Frame::Eof { ch } => self.inner.route_channel_event(ch, ChannelEvent::Eof),
            Frame::Close { ch } => {
                self.inner.channels.lock().remove(&ch);
                {
                    let mut orphans = self.inner.orphans.lock();
                    if let Some(events) = orphans.events.remove(&ch) {
                        let freed: usize = events
                            .iter()
                            .map(|e| match e {
                                ChannelEvent::Data(d) => d.len(),
                                ChannelEvent::Eof => 0,
                            })
                            .sum();
                        orphans.bytes = orphans.bytes.saturating_sub(freed);
                    }
                }
                if let Some(handler) = &self.inner.handler {
                    handler.channel_closed(self, ch);
                }
            }
        }
    }

    fn send_frame(&self, frame: Frame) -> Result<(), RemoteError> {
        if self.is_closed() {
            return Err(RemoteError::connection_closed());
        }
        self.inner
            .out_tx
            .send(frame)
            .map_err(|_| RemoteError::connection_closed())
    }

    /// Send a request and await its JSON result.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, RemoteError> {
        self.request_full(method, params, None).await.map(|r| r.result)
    }

    /// Send a request (optionally carrying binary payload) and await the full reply.
    pub async fn request_full(
        &self,
        method: &str,
        params: Value,
        bytes: Option<Vec<u8>>,
    ) -> Result<Reply, RemoteError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().insert(id, tx);
        if let Err(err) = self.send_frame(Frame::Request {
            id,
            method: method.to_string(),
            params,
            bytes: bytes.map(ByteBuf),
        }) {
            self.inner.pending.lock().remove(&id);
            return Err(err);
        }
        rx.await.unwrap_or_else(|_| Err(RemoteError::connection_closed()))
    }

    /// Like [`Mux::request_full`] but fails with `Timeout` after `timeout`.
    pub async fn request_with_timeout(
        &self,
        method: &str,
        params: Value,
        bytes: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Reply, RemoteError> {
        match tokio::time::timeout(timeout, self.request_full(method, params, bytes)).await {
            Ok(result) => result,
            Err(_) => Err(RemoteError::new(
                RemoteError::TIMEOUT,
                format!("request '{method}' timed out after {timeout:?}"),
            )),
        }
    }

    /// Send a fire-and-forget notification.
    pub fn notify(&self, method: &str, params: Value) -> Result<(), RemoteError> {
        self.send_frame(Frame::Notify {
            method: method.to_string(),
            params,
        })
    }

    /// Register a listener for every incoming notification.
    pub fn on_notification<F>(&self, listener: F)
    where
        F: Fn(&str, &Value) + Send + Sync + 'static,
    {
        self.inner.listeners.lock().push(Arc::new(listener));
    }

    /// Allocate a fresh channel id with this side's parity.
    pub fn allocate_channel(&self) -> u32 {
        self.inner.next_channel.fetch_add(2, Ordering::Relaxed)
    }

    /// Allocate a channel id and register its inbound reader.
    pub fn open_channel(&self) -> (u32, ChannelReader) {
        let ch = self.allocate_channel();
        let reader = self.register_channel(ch);
        (ch, reader)
    }

    /// Register an inbound reader for a channel id chosen by the peer.
    /// Any data that arrived before registration is replayed first.
    pub fn register_channel(&self, ch: u32) -> ChannelReader {
        let (tx, rx) = mpsc::unbounded_channel();
        {
            let mut orphans = self.inner.orphans.lock();
            if let Some(events) = orphans.events.remove(&ch) {
                for event in events {
                    if let ChannelEvent::Data(d) = &event {
                        orphans.bytes = orphans.bytes.saturating_sub(d.len());
                    }
                    let _ = tx.send(event);
                }
            }
        }
        if !self.is_closed() {
            self.inner.channels.lock().insert(ch, tx);
        }
        ChannelReader {
            channel: ch,
            rx,
            buf: Vec::new(),
            pos: 0,
            eof: false,
        }
    }

    /// Writer half for a channel.
    pub fn channel_writer(&self, ch: u32) -> ChannelWriter {
        ChannelWriter {
            channel: ch,
            mux: self.clone(),
            eof_sent: false,
        }
    }

    /// Send bytes on a channel, chunked to [`MAX_DATA_CHUNK`].
    pub fn send_data(&self, ch: u32, data: &[u8]) -> Result<(), RemoteError> {
        for chunk in data.chunks(MAX_DATA_CHUNK) {
            self.send_frame(Frame::Data {
                ch,
                data: ByteBuf(chunk.to_vec()),
            })?;
        }
        Ok(())
    }

    /// Half-close a channel (peer's reader observes EOF).
    pub fn send_eof(&self, ch: u32) -> Result<(), RemoteError> {
        self.send_frame(Frame::Eof { ch })
    }

    /// Close a channel on both sides.
    pub fn close_channel(&self, ch: u32) {
        self.inner.channels.lock().remove(&ch);
        let _ = self.send_frame(Frame::Close { ch });
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// Resolves once the connection is closed.
    pub async fn closed(&self) {
        let mut rx = self.inner.closed_tx.subscribe();
        loop {
            if *rx.borrow() {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    }

    /// Close the connection: pending requests fail and channels end.
    pub fn shutdown(&self) {
        self.inner.mark_closed();
    }

    /// Number of in-flight requests (diagnostics/tests).
    pub fn pending_requests(&self) -> usize {
        self.inner.pending.lock().len()
    }

    /// Number of registered inbound channels (diagnostics/tests).
    pub fn open_channels(&self) -> usize {
        self.inner.channels.lock().len()
    }
}

/// Inbound half of a multiplexed channel.
#[derive(Debug)]
pub struct ChannelReader {
    channel: u32,
    rx: mpsc::UnboundedReceiver<ChannelEvent>,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl ChannelReader {
    pub fn channel(&self) -> u32 {
        self.channel
    }

    /// Receive the next chunk of bytes; `None` at EOF.
    pub async fn read_chunk(&mut self) -> Option<Vec<u8>> {
        if self.pos < self.buf.len() {
            let out = self.buf[self.pos..].to_vec();
            self.buf.clear();
            self.pos = 0;
            return Some(out);
        }
        if self.eof {
            return None;
        }
        match self.rx.recv().await {
            Some(ChannelEvent::Data(d)) => Some(d),
            Some(ChannelEvent::Eof) | None => {
                self.eof = true;
                None
            }
        }
    }

    /// Read until EOF.
    pub async fn read_to_end(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(chunk) = self.read_chunk().await {
            out.extend_from_slice(&chunk);
        }
        out
    }
}

impl AsyncRead for ChannelReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        loop {
            if self.pos < self.buf.len() {
                let available = &self.buf[self.pos..];
                let n = available.len().min(out.remaining());
                out.put_slice(&available[..n]);
                self.pos += n;
                if self.pos >= self.buf.len() {
                    self.buf.clear();
                    self.pos = 0;
                }
                return Poll::Ready(Ok(()));
            }
            if self.eof {
                return Poll::Ready(Ok(()));
            }
            match self.rx.poll_recv(cx) {
                Poll::Ready(Some(ChannelEvent::Data(d))) => {
                    self.buf = d;
                    self.pos = 0;
                }
                Poll::Ready(Some(ChannelEvent::Eof)) | Poll::Ready(None) => {
                    self.eof = true;
                    return Poll::Ready(Ok(()));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// Outbound half of a multiplexed channel.
#[derive(Debug)]
pub struct ChannelWriter {
    channel: u32,
    mux: Mux,
    eof_sent: bool,
}

impl ChannelWriter {
    pub fn channel(&self) -> u32 {
        self.channel
    }

    pub fn write_bytes(&self, data: &[u8]) -> Result<(), RemoteError> {
        self.mux.send_data(self.channel, data)
    }

    /// Signal EOF to the peer (e.g. close the remote process's stdin).
    pub fn finish(&mut self) -> Result<(), RemoteError> {
        if self.eof_sent {
            return Ok(());
        }
        self.eof_sent = true;
        self.mux.send_eof(self.channel)
    }
}

impl AsyncWrite for ChannelWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if self.eof_sent {
            return Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "channel already half-closed",
            )));
        }
        let n = buf.len().min(MAX_DATA_CHUNK);
        match self.mux.send_data(self.channel, &buf[..n]) {
            Ok(()) => Poll::Ready(Ok(n)),
            Err(err) => Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                err.to_string(),
            ))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let _ = self.finish();
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct EchoHandler;

    impl MuxHandler for EchoHandler {
        fn handle_request(
            &self,
            mux: Mux,
            request: IncomingRequest,
        ) -> BoxFuture<Result<Reply, RemoteError>> {
            Box::pin(async move {
                match request.method.as_str() {
                    "echo" => Ok(Reply {
                        result: request.params,
                        bytes: request.bytes,
                    }),
                    "fail" => Err(RemoteError::new(RemoteError::NOT_FOUND, "missing")),
                    "slow" => {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        Ok(Reply::value(json!("late")))
                    }
                    "openEcho" => {
                        // Echo everything received on the given channel back, upper-cased.
                        let ch = request.params["channel"].as_u64().unwrap() as u32;
                        let mut reader = mux.register_channel(ch);
                        let mux2 = mux.clone();
                        tokio::spawn(async move {
                            while let Some(chunk) = reader.read_chunk().await {
                                let _ = mux2.send_data(ch, &chunk.to_ascii_uppercase());
                            }
                            let _ = mux2.notify("echo.done", json!({"channel": ch}));
                            mux2.close_channel(ch);
                        });
                        Ok(Reply::value(json!({"ok": true})))
                    }
                    other => Err(RemoteError::new(RemoteError::METHOD_NOT_FOUND, other)),
                }
            })
        }
    }

    fn pair() -> (Mux, Mux) {
        let (a, b) = tokio::io::duplex(1024);
        let (ar, aw) = tokio::io::split(a);
        let (br, bw) = tokio::io::split(b);
        let client = Mux::start(ar, aw, MuxRole::Client, None);
        let server = Mux::start(br, bw, MuxRole::Server, Some(Arc::new(EchoHandler)));
        (client, server)
    }

    #[tokio::test]
    async fn request_response_roundtrip_with_bytes() {
        let (client, _server) = pair();
        let reply = client
            .request_full("echo", json!({"a": 1}), Some(vec![9; 200_000]))
            .await
            .unwrap();
        assert_eq!(reply.result, json!({"a": 1}));
        assert_eq!(reply.bytes.unwrap().len(), 200_000);
        assert_eq!(client.pending_requests(), 0);
    }

    #[tokio::test]
    async fn errors_and_unknown_methods_propagate() {
        let (client, server) = pair();
        let err = client.request("fail", Value::Null).await.unwrap_err();
        assert!(err.is_not_found());
        let err = client.request("nope", Value::Null).await.unwrap_err();
        assert_eq!(err.code, RemoteError::METHOD_NOT_FOUND);
        // The client side has no handler, so server->client requests are rejected.
        let err = server.request("echo", Value::Null).await.unwrap_err();
        assert_eq!(err.code, RemoteError::METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn concurrent_requests_are_correlated() {
        let (client, _server) = pair();
        let slow = client.request("slow", Value::Null);
        let fast = client.request("echo", json!(1));
        let (slow, fast) = tokio::join!(slow, fast);
        assert_eq!(slow.unwrap(), json!("late"));
        assert_eq!(fast.unwrap(), json!(1));
    }

    #[tokio::test]
    async fn request_timeout_reports_timeout_code() {
        let (client, _server) = pair();
        let err = client
            .request_with_timeout("slow", Value::Null, None, Duration::from_millis(10))
            .await
            .unwrap_err();
        assert_eq!(err.code, RemoteError::TIMEOUT);
    }

    #[tokio::test]
    async fn channels_stream_bytes_both_ways_as_async_io() {
        let (client, _server) = pair();
        let done = Arc::new(Mutex::new(Vec::new()));
        let done2 = Arc::clone(&done);
        client.on_notification(move |method, params| {
            done2.lock().push((method.to_string(), params.clone()));
        });
        let (ch, mut reader) = client.open_channel();
        assert!(!ch.is_multiple_of(2), "client channels are odd");
        // Send data before the server registers the channel to exercise orphan replay.
        let mut writer = client.channel_writer(ch);
        writer.write_all(b"hello ").await.unwrap();
        client
            .request("openEcho", json!({"channel": ch}))
            .await
            .unwrap();
        writer.write_all(b"tunnel").await.unwrap();
        writer.shutdown().await.unwrap();
        let mut out = String::new();
        reader.read_to_string(&mut out).await.unwrap();
        assert_eq!(out, "HELLO TUNNEL");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(done.lock()[0].0, "echo.done");
    }

    #[tokio::test]
    async fn closing_connection_fails_pending_and_ends_channels() {
        let (client, server) = pair();
        let (_ch, mut reader) = client.open_channel();
        let pending = tokio::spawn({
            let client = client.clone();
            async move { client.request("slow", Value::Null).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        server.shutdown();
        let err = pending.await.unwrap().unwrap_err();
        assert_eq!(err.code, RemoteError::CONNECTION_CLOSED);
        assert!(reader.read_chunk().await.is_none());
        client.closed().await;
        assert!(client.is_closed());
        assert!(client.notify("x", Value::Null).is_err());
    }
}
