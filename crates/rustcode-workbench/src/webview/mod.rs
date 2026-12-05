//! Webview panel container, OS WebView backend (`wry`), and pure-Rust fallback renderer.
//!
//! Hosts custom extension HTML views (`vscode.window.createWebviewPanel`) and provides
//! a bidirectional MessagePort / RPC bridge (`postMessage`, `onDidReceiveMessage`),
//! hardened `rustcode-webview://` `Content-Type` serving, `--vscode-*` theme CSS injection
//! and live refresh, CSP enforcement, `retainContextWhenHidden`, `WebviewPanelSerializer`
//! state persistence, FIFO message queueing until `__rustcode_ready`, Z-order overlay
//! occlusion coordination, plus built-in Simple Browser and PDF Preview views.

pub mod csp_engine;
pub mod occlusion;
pub mod pdf_preview;
pub mod simple_browser;
pub mod webview_csp;

pub use csp_engine::{
    build_theme_css, build_theme_refresh_script, inject_webview_head, is_safe_webview_url,
    mime_type_for_path, normalize_and_enforce_csp, theme_body_class, theme_token_to_css_var,
    CspPolicyOptions, CSP_META_ATTR, THEME_STYLE_ELEMENT_ID,
};
pub use occlusion::{
    ActiveOverlayRect, OcclusionDecision, OcclusionStrategy, OverlayKind,
    OverlayOcclusionCoordinator,
};
pub use pdf_preview::{
    extract_pdf_metadata, is_pdf_path, search_pdf_text, PdfClickTarget, PdfMetadata,
    PdfPreviewAction, PdfPreviewView, PdfSearchMatch, PdfZoomMode, PDF_PREVIEW_VIEW_TYPE,
};
pub use simple_browser::{
    is_simple_browser_uri, normalize_browser_url, SimpleBrowserAction, SimpleBrowserClickTarget,
    SimpleBrowserError, SimpleBrowserLoadState, SimpleBrowserView, SIMPLE_BROWSER_URI_PREFIX,
    SIMPLE_BROWSER_VIEW_TYPE,
};

use csp_engine::find_ascii_ignore_case;
#[cfg(feature = "desktop")]
use parking_lot::Mutex;
use parking_lot::RwLock;
use rustcode_ext_host::webview::{
    resolve_webview_local_resource, ExtHostWebviewManager, WebviewOptions,
};
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, ImageData, ImageQuad, InputEvent, Point, Quad, Rect,
    Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::{ColorTheme, ThemeService};
use serde_json::Value;
use std::collections::VecDeque;
use std::path::PathBuf;
#[cfg(feature = "desktop")]
use std::sync::Arc;

/// Internal IPC message type emitted by the webview shim when the DOM is ready.
pub const WEBVIEW_READY_SIGNAL: &str = "__rustcode_ready";

/// Pure-Rust representation of a `rustcode-webview://` custom protocol HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebviewProtocolResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

/// Resolve a `rustcode-webview://` URI against `allowed_roots` and produce an HTTP response
/// with an accurate `Content-Type` header (rejecting path traversal / outside-root access with 403).
pub fn build_custom_protocol_response(
    uri_str: &str,
    allowed_roots: &[PathBuf],
) -> WebviewProtocolResponse {
    match resolve_webview_local_resource(uri_str, allowed_roots) {
        Ok(resolved) => match std::fs::read(&resolved) {
            Ok(bytes) => {
                let mime = mime_type_for_path(&resolved.to_string_lossy());
                WebviewProtocolResponse {
                    status: 200,
                    content_type: mime,
                    body: bytes,
                }
            }
            Err(_) => WebviewProtocolResponse {
                status: 404,
                content_type: "text/plain; charset=utf-8",
                body: b"Not found".to_vec(),
            },
        },
        Err(_) => WebviewProtocolResponse {
            status: 403,
            content_type: "text/plain; charset=utf-8",
            body: b"Forbidden".to_vec(),
        },
    }
}

/// Inspect an outbound IPC payload to determine whether it is an internal lifecycle signal
/// (`__rustcode_ready` or `setState`) rather than an extension `postMessage`.
fn classify_internal_ipc(payload: &Value) -> InternalIpcSignal {
    if payload.as_str() == Some(WEBVIEW_READY_SIGNAL) {
        return InternalIpcSignal::Ready;
    }
    if let Some(obj) = payload.as_object() {
        if let Some(kind) = obj.get("__rustcode_internal").and_then(Value::as_str) {
            match kind {
                "ready" | "__rustcode_ready" => return InternalIpcSignal::Ready,
                "setState" => {
                    return InternalIpcSignal::SetState(
                        obj.get("state").cloned().unwrap_or(Value::Null),
                    );
                }
                _ => {}
            }
        }
        if obj.get("type").and_then(Value::as_str) == Some(WEBVIEW_READY_SIGNAL) {
            return InternalIpcSignal::Ready;
        }
    }
    InternalIpcSignal::ExtensionMessage
}

enum InternalIpcSignal {
    Ready,
    SetState(Value),
    ExtensionMessage,
}

/// Build the hardened `acquireVsCodeApi()` initialization script supporting persisted state
/// (`getState`/`setState` synced back to Rust) and the `__rustcode_ready` handshake.
pub fn build_vscode_ipc_shim_js(initial_state: Option<&Value>) -> String {
    let init_json = initial_state
        .and_then(|v| serde_json::to_string(v).ok())
        .unwrap_or_else(|| "undefined".to_string())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!(
        r#"(function() {{
    var __state = {init_json};
    function __postInternal(obj) {{
        if (window.ipc && typeof window.ipc.postMessage === 'function') {{
            window.ipc.postMessage(JSON.stringify(obj));
        }}
    }}
    if (typeof window.acquireVsCodeApi !== 'function') {{
        window.acquireVsCodeApi = function() {{
            return {{
                postMessage: function(msg) {{
                    if (window.ipc && typeof window.ipc.postMessage === 'function') {{
                        window.ipc.postMessage(JSON.stringify(msg));
                    }}
                }},
                getState: function() {{ return __state; }},
                setState: function(next) {{
                    __state = next;
                    __postInternal({{ __rustcode_internal: 'setState', state: next }});
                    return next;
                }}
            }};
        }};
    }}
    function __signalReady() {{
        if (!window.__rustcodeReadySent) {{
            window.__rustcodeReadySent = true;
            __postInternal({{ __rustcode_internal: 'ready', type: '{WEBVIEW_READY_SIGNAL}' }});
        }}
    }}
    if (typeof document !== 'undefined') {{
        if (document.readyState === 'loading') {{
            document.addEventListener('DOMContentLoaded', __signalReady, {{ once: true }});
        }} else {{
            __signalReady();
        }}
    }}
}})();"#,
    )
}

/// Backend abstraction for hosting WebView HTML and bidirectional `postMessage` IPC.
pub trait WebviewBackend: Send + Sync {
    fn load_html(&mut self, html: &str);
    fn post_message(&mut self, payload: &Value) -> Result<(), String>;
    fn drain_outbound_messages(&mut self) -> Vec<Value>;
    fn set_bounds(&mut self, bounds: Rect);
    fn set_visible(&mut self, visible: bool);
    fn current_html(&self) -> &str;
    fn is_visible(&self) -> bool {
        true
    }
    fn force_sync_bounds(&mut self, bounds: Rect) {
        self.set_bounds(bounds);
    }
    fn focus(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn focus_parent(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Returns `true` once the loaded document has emitted its `__rustcode_ready` handshake.
    fn is_ready(&self) -> bool {
        true
    }
    /// Mark the backend ready and flush all queued `post_message` payloads in FIFO order.
    fn mark_ready(&mut self) -> Result<usize, String> {
        Ok(0)
    }
    /// Number of host->webview messages waiting for the ready handshake.
    fn queued_message_count(&self) -> usize {
        0
    }
    /// Evaluate a live JS snippet inside the active page (e.g. live `--vscode-*` theme refresh).
    fn evaluate_script(&mut self, _script: &str) -> Result<(), String> {
        Ok(())
    }
    /// Release live DOM/script context when hidden with `retainContextWhenHidden == false`.
    fn release_context(&mut self) {}
    /// Generation counter incremented whenever live context is torn down and recreated.
    fn context_generation(&self) -> u64 {
        1
    }
}

/// Deterministic in-memory WebView backend for headless CI and unit tests.
///
/// Queues inbound `post_message` payloads in FIFO order until [`Self::mark_ready`] (or an
/// outbound `__rustcode_ready` handshake message) arrives, never slicing UTF-8 mid-character.
#[derive(Debug, Clone)]
pub struct HeadlessWebviewBackend {
    html: String,
    posted_messages: Vec<Value>,
    pending_inbound: VecDeque<Value>,
    outbound_queue: Vec<Value>,
    evaluated_scripts: Vec<String>,
    bounds: Rect,
    visible: bool,
    focused: bool,
    ready: bool,
    context_gen: u64,
}

impl Default for HeadlessWebviewBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl HeadlessWebviewBackend {
    pub fn new() -> Self {
        Self {
            html: String::new(),
            posted_messages: Vec::new(),
            pending_inbound: VecDeque::new(),
            outbound_queue: Vec::new(),
            evaluated_scripts: Vec::new(),
            bounds: Rect::from_xywh(0.0, 0.0, 200.0, 200.0),
            visible: true,
            focused: false,
            ready: false,
            context_gen: 1,
        }
    }

    pub fn with_html(html: &str) -> Self {
        let mut backend = Self::new();
        backend.load_html(html);
        backend
    }

    pub fn inject_outbound_message(&mut self, payload: Value) {
        self.outbound_queue.push(payload);
    }

    /// Inject the `__rustcode_ready` page handshake into the outbound IPC stream.
    pub fn inject_ready_signal(&mut self) {
        self.outbound_queue.push(serde_json::json!({
            "__rustcode_internal": "ready",
            "type": WEBVIEW_READY_SIGNAL,
        }));
    }

    /// Deliver messages already flushed to the ready page.
    pub fn posted_messages(&self) -> &[Value] {
        &self.posted_messages
    }

    /// Inspect host->webview messages still waiting for `__rustcode_ready`.
    pub fn pending_inbound_messages(&self) -> &VecDeque<Value> {
        &self.pending_inbound
    }

    /// Inspect live JS snippets executed via `evaluate_script` (e.g. theme CSS updates).
    pub fn evaluated_scripts(&self) -> &[String] {
        &self.evaluated_scripts
    }

    /// Safely truncate text preview to at most `max_chars` Unicode scalar values (never panics on multi-byte UTF-8).
    pub fn html_preview(&self, max_chars: usize) -> String {
        self.html.chars().take(max_chars).collect()
    }

    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }
}

impl WebviewBackend for HeadlessWebviewBackend {
    fn load_html(&mut self, html: &str) {
        self.html = html.to_string();
        self.ready = false;
    }

    fn post_message(&mut self, payload: &Value) -> Result<(), String> {
        if self.ready {
            self.posted_messages.push(payload.clone());
        } else {
            self.pending_inbound.push_back(payload.clone());
        }
        Ok(())
    }

    fn drain_outbound_messages(&mut self) -> Vec<Value> {
        let raw = std::mem::take(&mut self.outbound_queue);
        let mut forwarded = Vec::with_capacity(raw.len());
        for msg in raw {
            match classify_internal_ipc(&msg) {
                InternalIpcSignal::Ready => {
                    let _ = self.mark_ready();
                }
                InternalIpcSignal::SetState(_) | InternalIpcSignal::ExtensionMessage => {
                    forwarded.push(msg);
                }
            }
        }
        forwarded
    }

    fn set_bounds(&mut self, bounds: Rect) {
        if bounds.is_finite() {
            self.bounds = bounds;
        }
    }

    fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if !visible {
            self.focused = false;
        }
    }

    fn current_html(&self) -> &str {
        &self.html
    }

    fn is_visible(&self) -> bool {
        self.visible
    }

    fn focus(&mut self) -> Result<(), String> {
        if self.visible {
            self.focused = true;
        }
        Ok(())
    }

    fn focus_parent(&mut self) -> Result<(), String> {
        self.focused = false;
        Ok(())
    }

    fn is_ready(&self) -> bool {
        self.ready
    }

    fn mark_ready(&mut self) -> Result<usize, String> {
        self.ready = true;
        let count = self.pending_inbound.len();
        while let Some(msg) = self.pending_inbound.pop_front() {
            self.posted_messages.push(msg);
        }
        Ok(count)
    }

    fn queued_message_count(&self) -> usize {
        self.pending_inbound.len()
    }

    fn evaluate_script(&mut self, script: &str) -> Result<(), String> {
        self.evaluated_scripts.push(script.to_string());
        Ok(())
    }

    fn release_context(&mut self) {
        self.ready = false;
        self.context_gen = self.context_gen.saturating_add(1);
    }

    fn context_generation(&self) -> u64 {
        self.context_gen
    }
}

#[cfg(feature = "desktop")]
fn to_wry_rect(bounds: Rect) -> wry::Rect {
    let x = if bounds.min_x().is_finite() {
        bounds.min_x().max(0.0) as f64
    } else {
        0.0
    };
    let y = if bounds.min_y().is_finite() {
        bounds.min_y().max(0.0) as f64
    } else {
        0.0
    };
    let w = if bounds.width().is_finite() {
        bounds.width().max(1.0) as f64
    } else {
        200.0
    };
    let h = if bounds.height().is_finite() {
        bounds.height().max(1.0) as f64
    } else {
        200.0
    };
    wry::Rect {
        position: wry::dpi::LogicalPosition::new(x, y).into(),
        size: wry::dpi::LogicalSize::new(w, h).into(),
    }
}

#[cfg(feature = "desktop")]
fn format_post_message_script(payload: &Value) -> Result<String, String> {
    let serialized = serde_json::to_string(payload)
        .map_err(|e| format!("Failed to serialize webview postMessage payload: {e}"))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    Ok(format!(
        "window.dispatchEvent(new MessageEvent('message', {{ data: {} }}));",
        serialized
    ))
}

#[cfg(feature = "desktop")]
struct SendSyncWryWebView {
    inner: wry::WebView,
    owner_thread: std::thread::ThreadId,
}

#[cfg(feature = "desktop")]
// SAFETY: All calls touching `wry::WebView` are guarded by `owner_thread` matching
// the UI thread that constructed it and synchronized through `parking_lot::Mutex`.
unsafe impl Send for SendSyncWryWebView {}
#[cfg(feature = "desktop")]
unsafe impl Sync for SendSyncWryWebView {}

/// Native OS WebView backend powered by `wry` (WebView2 / WebKitGTK / WKWebView).
#[cfg(feature = "desktop")]
pub struct WryWebviewBackend {
    html: String,
    enable_scripts: bool,
    local_resource_roots: Vec<PathBuf>,
    initial_state: Option<Value>,
    bounds: Rect,
    visible: bool,
    focused: bool,
    ready: bool,
    context_gen: u64,
    pending_inbound: Vec<Value>,
    outbound_queue: Arc<Mutex<Vec<Value>>>,
    webview: Mutex<Option<SendSyncWryWebView>>,
}

#[cfg(feature = "desktop")]
impl Default for WryWebviewBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "desktop")]
impl WryWebviewBackend {
    pub fn new() -> Self {
        Self::with_options(true)
    }

    pub fn with_options(enable_scripts: bool) -> Self {
        Self {
            html: String::new(),
            enable_scripts,
            local_resource_roots: Vec::new(),
            initial_state: None,
            bounds: Rect::from_xywh(0.0, 0.0, 200.0, 200.0),
            visible: true,
            focused: false,
            ready: false,
            context_gen: 1,
            pending_inbound: Vec::new(),
            outbound_queue: Arc::new(Mutex::new(Vec::new())),
            webview: Mutex::new(None),
        }
    }

    pub fn with_local_resource_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.local_resource_roots = roots;
        self
    }

    pub fn with_initial_state(mut self, state: Option<Value>) -> Self {
        self.initial_state = state;
        self
    }

    pub fn is_attached(&self) -> bool {
        self.webview.lock().is_some()
    }

    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    fn apply_bounds(&mut self, bounds: Rect, force: bool) {
        if bounds.is_finite() && (force || self.bounds != bounds) {
            self.bounds = bounds;
            let guard = self.webview.lock();
            if let Some(wv) = guard.as_ref() {
                if wv.owner_thread == std::thread::current().id() {
                    let _ = wv.inner.set_bounds(to_wry_rect(bounds));
                }
            }
        }
    }

    pub fn pending_inbound_messages(&self) -> &[Value] {
        &self.pending_inbound
    }

    pub fn attach_to_window<W>(&mut self, window: &Arc<W>) -> Result<(), String>
    where
        W: raw_window_handle::HasWindowHandle + raw_window_handle::HasDisplayHandle,
    {
        self.attach_to_wry_parent(window.as_ref())
    }

    pub fn attach_to_wry_parent<W>(&mut self, parent: &W) -> Result<(), String>
    where
        W: raw_window_handle::HasWindowHandle,
    {
        let outbound = Arc::clone(&self.outbound_queue);
        let initial_html = if self.html.is_empty() {
            "<!DOCTYPE html><html><body></body></html>".to_string()
        } else {
            self.html.clone()
        };

        let allowed_roots = self.local_resource_roots.clone();
        let shim = build_vscode_ipc_shim_js(self.initial_state.as_ref());
        let mut builder = wry::WebViewBuilder::new()
            .with_bounds(to_wry_rect(self.bounds))
            .with_visible(self.visible)
            .with_initialization_script(&shim)
            .with_custom_protocol("rustcode-webview".to_string(), move |_id, request| {
                use std::borrow::Cow;
                let uri_str = request.uri().to_string();
                let resp = build_custom_protocol_response(&uri_str, &allowed_roots);
                wry::http::Response::builder()
                    .status(resp.status)
                    .header("Content-Type", resp.content_type)
                    .header("X-Content-Type-Options", "nosniff")
                    .header("Cache-Control", "no-store")
                    .body(Cow::Owned(resp.body))
                    .unwrap_or_else(|_| wry::http::Response::new(Cow::Borrowed(b"" as &[u8])))
            })
            .with_ipc_handler(move |request| {
                let body = request.body();
                let payload = serde_json::from_str::<Value>(body)
                    .unwrap_or_else(|_| Value::String(body.clone()));
                outbound.lock().push(payload);
            })
            .with_html(initial_html);

        if !self.enable_scripts {
            builder = builder.with_javascript_disabled();
        }

        let built = builder
            .build_as_child(parent)
            .map_err(|e| format!("Failed to create wry child WebView: {e}"))?;

        // Wait for the page's `__rustcode_ready` handshake before flushing `pending_inbound`
        // so early extension host messages are never lost before scripts register listeners.
        self.ready = false;

        *self.webview.lock() = Some(SendSyncWryWebView {
            inner: built,
            owner_thread: std::thread::current().id(),
        });
        Ok(())
    }

    fn flush_pending_inbound(&mut self) -> Result<usize, String> {
        let guard = self.webview.lock();
        let Some(wv) = guard.as_ref() else {
            return Ok(0);
        };
        if wv.owner_thread != std::thread::current().id() {
            return Err("WryWebviewBackend::flush_pending_inbound called from non-owner thread".to_string());
        }
        let pending = std::mem::take(&mut self.pending_inbound);
        let count = pending.len();
        for msg in pending {
            let script = format_post_message_script(&msg)?;
            wv.inner
                .evaluate_script(&script)
                .map_err(|e| format!("wry evaluate_script failed: {e}"))?;
        }
        Ok(count)
    }
}

#[cfg(feature = "desktop")]
impl WebviewBackend for WryWebviewBackend {
    fn load_html(&mut self, html: &str) {
        self.html = html.to_string();
        self.ready = false;
        let guard = self.webview.lock();
        if let Some(wv) = guard.as_ref() {
            if wv.owner_thread == std::thread::current().id() {
                let _ = wv.inner.load_html(html);
            }
        }
    }

    fn post_message(&mut self, payload: &Value) -> Result<(), String> {
        let script = format_post_message_script(payload)?;
        if !self.ready {
            self.pending_inbound.push(payload.clone());
            return Ok(());
        }
        let guard = self.webview.lock();
        if let Some(wv) = guard.as_ref() {
            if wv.owner_thread != std::thread::current().id() {
                return Err("WryWebviewBackend::post_message called from non-owner thread".to_string());
            }
            wv.inner
                .evaluate_script(&script)
                .map_err(|e| format!("wry evaluate_script failed: {e}"))
        } else {
            drop(guard);
            self.pending_inbound.push(payload.clone());
            Ok(())
        }
    }

    fn drain_outbound_messages(&mut self) -> Vec<Value> {
        let raw = std::mem::take(&mut *self.outbound_queue.lock());
        let mut forwarded = Vec::with_capacity(raw.len());
        let mut became_ready = false;
        for msg in raw {
            match classify_internal_ipc(&msg) {
                InternalIpcSignal::Ready => {
                    became_ready = true;
                }
                InternalIpcSignal::SetState(_) | InternalIpcSignal::ExtensionMessage => {
                    forwarded.push(msg);
                }
            }
        }
        if became_ready {
            let _ = self.mark_ready();
        }
        forwarded
    }

    fn set_bounds(&mut self, bounds: Rect) {
        self.apply_bounds(bounds, false);
    }

    fn force_sync_bounds(&mut self, bounds: Rect) {
        self.apply_bounds(bounds, true);
    }

    fn set_visible(&mut self, visible: bool) {
        if self.visible != visible {
            self.visible = visible;
            if !visible {
                self.focused = false;
            }
            let guard = self.webview.lock();
            if let Some(wv) = guard.as_ref() {
                if wv.owner_thread == std::thread::current().id() {
                    let _ = wv.inner.set_visible(visible);
                    if !visible {
                        let _ = wv.inner.focus_parent();
                    }
                }
            }
        }
    }

    fn current_html(&self) -> &str {
        &self.html
    }

    fn is_visible(&self) -> bool {
        self.visible
    }

    fn focus(&mut self) -> Result<(), String> {
        if !self.visible || self.focused {
            return Ok(());
        }
        self.focused = true;
        let guard = self.webview.lock();
        if let Some(wv) = guard.as_ref() {
            if wv.owner_thread == std::thread::current().id() {
                wv.inner
                    .focus()
                    .map_err(|e| format!("Failed to focus wry WebView: {e}"))?;
            }
        }
        Ok(())
    }

    fn focus_parent(&mut self) -> Result<(), String> {
        if !self.focused {
            return Ok(());
        }
        self.focused = false;
        let guard = self.webview.lock();
        if let Some(wv) = guard.as_ref() {
            if wv.owner_thread == std::thread::current().id() {
                wv.inner
                    .focus_parent()
                    .map_err(|e| format!("Failed to focus wry WebView parent: {e}"))?;
            }
        }
        Ok(())
    }

    fn is_ready(&self) -> bool {
        self.ready
    }

    fn mark_ready(&mut self) -> Result<usize, String> {
        self.ready = true;
        self.flush_pending_inbound()
    }

    fn queued_message_count(&self) -> usize {
        self.pending_inbound.len()
    }

    fn evaluate_script(&mut self, script: &str) -> Result<(), String> {
        let guard = self.webview.lock();
        if let Some(wv) = guard.as_ref() {
            if wv.owner_thread != std::thread::current().id() {
                return Err("WryWebviewBackend::evaluate_script called from non-owner thread".to_string());
            }
            wv.inner
                .evaluate_script(script)
                .map_err(|e| format!("wry evaluate_script failed: {e}"))
        } else {
            Ok(())
        }
    }

    fn release_context(&mut self) {
        self.ready = false;
        self.context_gen = self.context_gen.saturating_add(1);
        let guard = self.webview.lock();
        if let Some(wv) = guard.as_ref() {
            if wv.owner_thread == std::thread::current().id() {
                let _ = wv.inner.load_html("<!DOCTYPE html><html><body></body></html>");
            }
        }
    }

    fn context_generation(&self) -> u64 {
        self.context_gen
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebviewElementKind {
    Heading1(String),
    Heading2(String),
    Heading3(String),
    Paragraph(String),
    CodeBlock(String),
    Button { label: String, message_payload: Value },
    HorizontalRule,
    ListItem(String),
}

#[derive(Debug, Clone)]
pub struct ParsedWebviewNode {
    pub kind: WebviewElementKind,
}

pub struct WebviewEditorView {
    pub id: String,
    pub view_type: String,
    pub title: String,
    pub html: String,
    pub options: WebviewOptions,
    pub retain_context_when_hidden: bool,
    pub persisted_state: Option<Value>,
    pub csp_options: CspPolicyOptions,
    pub theme_css: String,
    pub theme_body_class: String,
    pub theme_name: String,
    pub logical_visible: bool,
    pub occluded: bool,
    pub occlusion_reason: Option<String>,
    pub cached_snapshot: Option<ImageData>,
    pub nodes: Vec<ParsedWebviewNode>,
    pub inbound_messages: Vec<Value>,
    pub outbound_messages: Vec<Value>,
    pub scroll_top: f32,
    pub ext_host_manager: Option<ExtHostWebviewManager>,
    pub button_targets: RwLock<Vec<(Rect, Value)>>,
    pub backend: Box<dyn WebviewBackend>,
    pub last_bounds: RwLock<Option<Rect>>,
    context_suspended: bool,
}

impl WebviewEditorView {
    pub fn sanitize_html(html: &str, enable_scripts: bool) -> String {
        if enable_scripts {
            html.to_string()
        } else {
            let mut out = html.to_string();
            strip_tag_block(&mut out, "script");
            out
        }
    }

    fn prepare_backend_html(&self, raw_html: &str) -> String {
        let sanitized = Self::sanitize_html(raw_html, self.options.enable_scripts);
        let mut csp = self.csp_options.clone();
        csp.enable_scripts = self.options.enable_scripts;
        let extra_head = if self.options.enable_scripts {
            self.persisted_state.as_ref().and_then(|st| {
                serde_json::to_string(st).ok().map(|json_str| {
                    let safe_json = json_str
                        .replace('\u{2028}', "\\u2028")
                        .replace('\u{2029}', "\\u2029")
                        .replace("</", "<\\/");
                    let nonce_attr = csp
                        .script_nonce
                        .as_deref()
                        .filter(|n| !n.is_empty())
                        .map(|n| format!(" nonce=\"{}\"", csp_engine::escape_html_attr(n)))
                        .unwrap_or_default();
                    format!(
                        "<script{nonce_attr}>window.__RUSTCODE_INITIAL_STATE__={safe_json};</script>"
                    )
                })
            })
        } else {
            None
        };
        inject_webview_head(
            &sanitized,
            &csp,
            &self.theme_css,
            &self.theme_body_class,
            &self.theme_name,
            extra_head.as_deref(),
        )
    }

    pub fn new(
        id: &str,
        view_type: &str,
        title: &str,
        html: &str,
        options: WebviewOptions,
        ext_host_manager: Option<ExtHostWebviewManager>,
    ) -> Self {
        let default_theme = ThemeService::default_dark_theme();
        let default_font = FontMetrics::default_monospace();
        let theme_css = build_theme_css(
            &default_theme,
            &default_font,
            &FontMetrics::default_ui().font_family,
            FontMetrics::default_ui().font_size,
        );
        let body_cls = theme_body_class(default_theme.kind).to_string();
        let theme_name = default_theme.name.clone();
        let retain = ext_host_manager
            .as_ref()
            .is_some_and(|mgr| mgr.retain_context_when_hidden(id));
        let persisted_state = ext_host_manager
            .as_ref()
            .and_then(|mgr| mgr.get_persisted_state(id));
        let csp_options = CspPolicyOptions {
            enable_scripts: options.enable_scripts,
            ..Default::default()
        };
        let nodes = Self::parse_html(html);
        let mut view = Self {
            id: id.to_string(),
            view_type: view_type.to_string(),
            title: title.to_string(),
            html: html.to_string(),
            options,
            retain_context_when_hidden: retain,
            persisted_state,
            csp_options,
            theme_css,
            theme_body_class: body_cls,
            theme_name,
            logical_visible: true,
            occluded: false,
            occlusion_reason: None,
            cached_snapshot: None,
            nodes,
            inbound_messages: Vec::new(),
            outbound_messages: Vec::new(),
            scroll_top: 0.0,
            ext_host_manager,
            button_targets: RwLock::new(Vec::new()),
            backend: Box::new(HeadlessWebviewBackend::new()),
            last_bounds: RwLock::new(None),
            context_suspended: false,
        };
        let prepared = view.prepare_backend_html(html);
        view.backend.load_html(&prepared);
        view
    }

    pub fn set_retain_context_when_hidden(&mut self, retain: bool) {
        self.retain_context_when_hidden = retain;
        if let Some(mgr) = &self.ext_host_manager {
            mgr.set_retain_context_when_hidden(&self.id, retain);
        }
    }

    pub fn set_csp_options(&mut self, mut options: CspPolicyOptions) {
        options.enable_scripts = self.options.enable_scripts && options.enable_scripts;
        self.csp_options = options;
        let prepared = self.prepare_backend_html(&self.html);
        self.backend.load_html(&prepared);
    }

    pub fn set_persisted_state(&mut self, state: Value) {
        self.persisted_state = Some(state.clone());
        if let Some(mgr) = &self.ext_host_manager {
            let _ = mgr.set_persisted_state(&self.id, state);
        }
    }

    pub fn persisted_state(&self) -> Option<&Value> {
        self.persisted_state.as_ref()
    }

    /// Update `--vscode-*` CSS custom properties & `vscode-*` body class live without reloading DOM.
    pub fn apply_theme(&mut self, theme: &ColorTheme, editor_font: &FontMetrics) {
        let ui_font = FontMetrics::default_ui();
        self.theme_css = build_theme_css(theme, editor_font, &ui_font.font_family, ui_font.font_size);
        self.theme_body_class = theme_body_class(theme.kind).to_string();
        self.theme_name = theme.name.clone();
        if self.options.enable_scripts {
            if let Ok(script) =
                build_theme_refresh_script(&self.theme_css, &self.theme_body_class, &self.theme_name)
            {
                let _ = self.backend.evaluate_script(&script);
            }
        }
    }

    /// Set a cached RGBA8 GPU snapshot used as a placeholder while occluded by a GPU overlay.
    pub fn set_cached_snapshot(&mut self, snapshot: Option<ImageData>) {
        self.cached_snapshot = snapshot;
    }

    /// Hide/restore the native child WebView when overlapped by a non-modal GPU overlay
    /// (QuickInput, command palette, menus, notifications, tooltips, hover widgets) without
    /// altering logical visibility or releasing `retainContextWhenHidden` DOM state.
    pub fn set_occluded(&mut self, occluded: bool, reason: Option<String>) {
        if self.occluded == occluded && self.occlusion_reason == reason {
            return;
        }
        self.occluded = occluded;
        self.occlusion_reason = if occluded { reason } else { None };
        let effective_visible = self.logical_visible && !self.occluded;
        self.backend.set_visible(effective_visible);
        if !effective_visible {
            let _ = self.backend.focus_parent();
        }
    }

    pub fn is_occluded(&self) -> bool {
        self.occluded
    }

    pub fn is_ready(&self) -> bool {
        self.backend.is_ready()
    }

    /// Mark the webview page ready (`__rustcode_ready`) and flush queued `post_message` calls FIFO.
    pub fn mark_ready(&mut self) -> Result<usize, String> {
        let flushed = self.backend.mark_ready()?;
        if let Some(mgr) = &self.ext_host_manager {
            let _ = mgr.mark_panel_ready(&self.id);
        }
        Ok(flushed)
    }

    pub fn queued_message_count(&self) -> usize {
        self.backend.queued_message_count()
    }

    pub fn with_backend(mut self, mut backend: Box<dyn WebviewBackend>) -> Self {
        let prepared = self.prepare_backend_html(&self.html);
        backend.load_html(&prepared);
        if let Some(bounds) = *self.last_bounds.read() {
            backend.set_bounds(bounds);
        }
        self.backend = backend;
        self
    }

    pub fn set_backend(&mut self, mut backend: Box<dyn WebviewBackend>) {
        let prepared = self.prepare_backend_html(&self.html);
        backend.load_html(&prepared);
        if let Some(bounds) = *self.last_bounds.read() {
            backend.set_bounds(bounds);
        }
        self.backend = backend;
    }

    #[cfg(feature = "desktop")]
    pub fn upgrade_to_wry<W>(&mut self, window: Option<&Arc<W>>) -> Result<(), String>
    where
        W: raw_window_handle::HasWindowHandle + raw_window_handle::HasDisplayHandle,
    {
        let was_visible = self.logical_visible && !self.occluded;
        let mut wry_backend = WryWebviewBackend::with_options(self.options.enable_scripts)
            .with_local_resource_roots(self.options.local_resource_roots.clone())
            .with_initial_state(self.persisted_state.clone());
        let prepared = self.prepare_backend_html(&self.html);
        wry_backend.load_html(&prepared);
        wry_backend.set_visible(was_visible);
        if let Some(bounds) = *self.last_bounds.read() {
            wry_backend.set_bounds(bounds);
        }
        if let Some(win) = window {
            wry_backend.attach_to_window(win)?;
        }
        self.backend = Box::new(wry_backend);
        Ok(())
    }

    /// Resolve a webview local resource against `self.options.local_resource_roots`.
    pub fn resolve_local_resource(&self, path_or_uri: &str) -> Result<PathBuf, String> {
        resolve_webview_local_resource(path_or_uri, &self.options.local_resource_roots)
    }

    /// Validate and read a local resource bytes strictly within `self.options.local_resource_roots`.
    pub fn load_local_resource(&self, path_or_uri: &str) -> Result<Vec<u8>, String> {
        let resolved = self.resolve_local_resource(path_or_uri)?;
        std::fs::read(&resolved)
            .map_err(|e| format!("Failed to read webview resource '{}': {}", resolved.display(), e))
    }

    pub fn set_html(&mut self, html: &str) {
        self.html = html.to_string();
        self.nodes = Self::parse_html(html);
        let prepared = self.prepare_backend_html(html);
        if let Some(mgr) = &self.ext_host_manager {
            mgr.reset_panel_ready(&self.id);
        }
        self.backend.load_html(&prepared);
    }

    /// Post a message from extension host into the webview backend & history.
    /// Messages posted before `__rustcode_ready` are queued FIFO inside the backend.
    pub fn post_message_from_host(&mut self, msg: Value) -> Result<(), String> {
        self.inbound_messages.push(msg.clone());
        self.backend.post_message(&msg)
    }

    /// Receive message from extension host into webview.
    pub fn receive_message_from_host(&mut self, msg: Value) {
        let _ = self.post_message_from_host(msg);
    }

    /// Send message from webview out to extension host.
    pub fn send_message_to_host(&mut self, msg: Value) {
        self.outbound_messages.push(msg.clone());
        if let Some(mgr) = &self.ext_host_manager {
            let _ = mgr.receive_message_from_webview(&self.id, msg);
        }
    }

    /// Drain outbound IPC messages from the active `WebviewBackend`, intercepting internal
    /// `__rustcode_ready` / `setState` lifecycle frames and forwarding extension messages.
    pub fn drain_messages_to_host(&mut self) -> Vec<Value> {
        let was_ready = self.backend.is_ready();
        let raw_msgs = self.backend.drain_outbound_messages();
        if !was_ready && self.backend.is_ready() {
            if let Some(mgr) = &self.ext_host_manager {
                let _ = mgr.mark_panel_ready(&self.id);
            }
        }
        let mut user_msgs = Vec::with_capacity(raw_msgs.len());
        for msg in raw_msgs {
            match classify_internal_ipc(&msg) {
                InternalIpcSignal::Ready => {
                    let _ = self.mark_ready();
                }
                InternalIpcSignal::SetState(next_state) => {
                    self.set_persisted_state(next_state);
                }
                InternalIpcSignal::ExtensionMessage => {
                    self.outbound_messages.push(msg.clone());
                    if let Some(mgr) = &self.ext_host_manager {
                        let _ = mgr.receive_message_from_webview(&self.id, msg.clone());
                    }
                    user_msgs.push(msg);
                }
            }
        }
        user_msgs
    }

    pub fn sync_backend_bounds(&mut self, bounds: Rect) {
        if bounds.is_finite() {
            *self.last_bounds.write() = Some(bounds);
            self.backend.set_bounds(bounds);
        }
    }

    pub fn force_sync_backend_bounds(&mut self, bounds: Rect) {
        if bounds.is_finite() {
            *self.last_bounds.write() = Some(bounds);
            self.backend.force_sync_bounds(bounds);
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        let was_logical_visible = self.logical_visible;
        self.logical_visible = visible;
        let effective = visible && !self.occluded;
        self.backend.set_visible(effective);
        if !visible {
            let _ = self.backend.focus_parent();
            if was_logical_visible && !self.retain_context_when_hidden {
                self.backend.release_context();
                self.context_suspended = true;
                if let Some(mgr) = &self.ext_host_manager {
                    mgr.reset_panel_ready(&self.id);
                }
            }
        } else if self.context_suspended && !self.retain_context_when_hidden {
            self.context_suspended = false;
            let prepared = self.prepare_backend_html(&self.html);
            self.backend.load_html(&prepared);
        }
    }

    pub fn is_visible(&self) -> bool {
        self.backend.is_visible()
    }

    pub fn is_context_suspended(&self) -> bool {
        self.context_suspended
    }

    pub fn set_focused(&mut self, focused: bool) {
        if focused && !self.occluded {
            let _ = self.backend.focus();
        } else {
            let _ = self.backend.focus_parent();
        }
    }

    /// Robust pure-Rust HTML tag scanner converting tags into renderable nodes.
    pub fn parse_html(html: &str) -> Vec<ParsedWebviewNode> {
        let mut cleaned = html.to_string();
        strip_comments(&mut cleaned);
        strip_doctype(&mut cleaned);
        strip_tag_block(&mut cleaned, "head");
        strip_tag_block(&mut cleaned, "style");
        strip_tag_block(&mut cleaned, "script");

        let mut nodes = Vec::new();
        parse_nodes_recursive(&cleaned, &mut nodes, 0);
        nodes
    }
}

fn strip_tag_block(html: &mut String, tag_name: &str) {
    let open_pat = format!("<{tag_name}");
    let close_pat = format!("</{tag_name}");
    let mut search_from = 0usize;
    while search_from < html.len() {
        let Some(rel_start) = find_ascii_ignore_case(&html[search_from..], &open_pat) else {
            break;
        };
        let start = search_from + rel_start;
        let after_name = html.as_bytes().get(start + open_pat.len()).copied();
        let valid_tag_boundary = matches!(after_name, Some(b'>') | Some(b'/'))
            || after_name.is_some_and(|b| b.is_ascii_whitespace());
        if !valid_tag_boundary {
            search_from = start + open_pat.len();
            continue;
        }
        if let Some(rel_close) = find_ascii_ignore_case(&html[start..], &close_pat) {
            let close_start = start + rel_close;
            if let Some(gt_rel) = html[close_start..].find('>') {
                let full_end = close_start + gt_rel + 1;
                html.replace_range(start..full_end, "");
                search_from = start;
            } else {
                html.truncate(start);
                break;
            }
        } else {
            html.truncate(start);
            break;
        }
    }
}

fn strip_comments(html: &mut String) {
    while let Some(start) = html.find("<!--") {
        if let Some(end) = html[start..].find("-->") {
            let full_end = start + end + 3;
            html.replace_range(start..full_end, "");
        } else {
            html.truncate(start);
            break;
        }
    }
}

fn strip_doctype(html: &mut String) {
    while let Some(start) = find_ascii_ignore_case(html, "<!doctype") {
        if let Some(end) = html[start..].find('>') {
            let full_end = start + end + 1;
            html.replace_range(start..full_end, "");
        } else {
            html.truncate(start);
            break;
        }
    }
}

fn decode_html_entities(s: &str) -> String {
    let mut res = s
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ");

    let mut search_from = 0usize;
    while search_from < res.len() {
        let Some(rel_start) = res[search_from..].find("&#") else {
            break;
        };
        let start = search_from + rel_start;
        let Some(rel_end) = res[start..].find(';') else {
            break;
        };
        let entity = &res[start + 2..start + rel_end];
        let parsed_char = if let Some(hex) = entity.strip_prefix(['x', 'X']) {
            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
        } else {
            entity.parse::<u32>().ok().and_then(char::from_u32)
        };
        if let Some(ch) = parsed_char {
            let mut buf = [0u8; 4];
            let encoded = ch.encode_utf8(&mut buf);
            res.replace_range(start..=start + rel_end, encoded);
            search_from = start + encoded.len();
        } else {
            search_from = start + 2;
        }
    }
    res
}

fn strip_inner_tags(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(c);
        }
    }
    out
}

fn strip_and_decode(html: &str) -> String {
    let stripped = strip_inner_tags(html);
    decode_html_entities(&stripped).trim().to_string()
}

fn extract_attribute(tag_content: &str, attr: &str) -> Option<String> {
    let pattern_double = format!("{}=\"", attr);
    if let Some(pos) = find_ascii_ignore_case(tag_content, &pattern_double) {
        let after = &tag_content[pos + pattern_double.len()..];
        if let Some(end) = after.find('"') {
            return Some(after[..end].to_string());
        }
    }
    let pattern_single = format!("{}='", attr);
    if let Some(pos) = find_ascii_ignore_case(tag_content, &pattern_single) {
        let after = &tag_content[pos + pattern_single.len()..];
        if let Some(end) = after.find('\'') {
            return Some(after[..end].to_string());
        }
    }
    None
}

fn has_child_tags(s: &str) -> bool {
    s.contains('<') && s.contains('>')
}

fn has_block_child_tags(s: &str) -> bool {
    [
        "<h1", "<h2", "<h3", "<h4", "<h5", "<h6", "<p", "<button", "<pre", "<code", "<div", "<hr",
        "<ul", "<ol", "<li",
    ]
    .iter()
    .any(|pat| find_ascii_ignore_case(s, pat).is_some())
}

fn starts_with_ascii_ignore_case(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn find_matching_close_tag<'a>(tag_name: &str, html: &'a str) -> (&'a str, &'a str) {
    let open_prefix = format!("<{tag_name}");
    let close_tag = format!("</{tag_name}>");
    let mut depth = 1usize;
    let mut idx = 0usize;

    while idx < html.len() {
        let remainder = &html[idx..];
        if starts_with_ascii_ignore_case(remainder, &close_tag) {
            depth -= 1;
            if depth == 0 {
                let inner = &html[..idx];
                let next_rest = &html[idx + close_tag.len()..];
                return (inner.trim(), next_rest);
            }
            idx += close_tag.len();
        } else if starts_with_ascii_ignore_case(remainder, &open_prefix) {
            let after_open = &remainder[open_prefix.len()..];
            if after_open.starts_with([' ', '\t', '\r', '\n', '>', '/']) {
                depth += 1;
            }
            idx += open_prefix.len();
        } else {
            // Advance strictly by UTF-8 character width so multi-byte characters never panic.
            let step = remainder.chars().next().map_or(1, char::len_utf8);
            idx += step;
        }
    }

    (html.trim(), "")
}

const MAX_HTML_PARSE_DEPTH: usize = 64;

fn parse_nodes_recursive(html: &str, nodes: &mut Vec<ParsedWebviewNode>, depth: usize) {
    if depth >= MAX_HTML_PARSE_DEPTH {
        let text = strip_and_decode(html);
        if !text.is_empty() {
            nodes.push(ParsedWebviewNode {
                kind: WebviewElementKind::Paragraph(text),
            });
        }
        return;
    }
    let mut rest = html.trim();
    while !rest.is_empty() {
        if let Some(start_idx) = rest.find('<') {
            let leading_text = rest[..start_idx].trim();
            if !leading_text.is_empty() {
                let decoded = decode_html_entities(leading_text);
                if !decoded.trim().is_empty() {
                    nodes.push(ParsedWebviewNode {
                        kind: WebviewElementKind::Paragraph(decoded),
                    });
                }
            }

            if let Some(end_idx) = rest[start_idx..].find('>') {
                let full_tag_end = start_idx + end_idx;
                let tag_content = rest[start_idx + 1..full_tag_end].trim();
                let after_tag = &rest[full_tag_end + 1..];

                if tag_content.starts_with('/') {
                    rest = after_tag;
                    continue;
                }

                let tag_name = tag_content
                    .trim_end_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_lowercase();
                let is_void = matches!(tag_name.as_str(), "hr" | "br" | "img" | "input" | "meta" | "link") || tag_content.ends_with('/');

                if is_void {
                    if tag_name == "hr" {
                        nodes.push(ParsedWebviewNode {
                            kind: WebviewElementKind::HorizontalRule,
                        });
                    }
                    rest = after_tag;
                    continue;
                }

                let (inner, next_rest) = find_matching_close_tag(&tag_name, after_tag);

                match tag_name.as_str() {
                    "h1" => {
                        let text = strip_and_decode(inner);
                        if !text.is_empty() {
                            nodes.push(ParsedWebviewNode {
                                kind: WebviewElementKind::Heading1(text),
                            });
                        }
                    }
                    "h2" => {
                        let text = strip_and_decode(inner);
                        if !text.is_empty() {
                            nodes.push(ParsedWebviewNode {
                                kind: WebviewElementKind::Heading2(text),
                            });
                        }
                    }
                    "h3" | "h4" | "h5" | "h6" => {
                        let text = strip_and_decode(inner);
                        if !text.is_empty() {
                            nodes.push(ParsedWebviewNode {
                                kind: WebviewElementKind::Heading3(text),
                            });
                        }
                    }
                    "pre" | "code" => {
                        let text = decode_html_entities(inner).trim().to_string();
                        if !text.is_empty() {
                            nodes.push(ParsedWebviewNode {
                                kind: WebviewElementKind::CodeBlock(text),
                            });
                        }
                    }
                    "button" => {
                        let label = strip_and_decode(inner);
                        let mut payload = serde_json::json!({
                            "command": "click",
                            "text": label,
                        });
                        if let Some(id) = extract_attribute(tag_content, "id") {
                            payload["id"] = serde_json::json!(id);
                        }
                        nodes.push(ParsedWebviewNode {
                            kind: WebviewElementKind::Button {
                                label,
                                message_payload: payload,
                            },
                        });
                    }
                    "li" => {
                        let text = strip_and_decode(inner);
                        if !text.is_empty() {
                            nodes.push(ParsedWebviewNode {
                                kind: WebviewElementKind::ListItem(text),
                            });
                        }
                    }
                    "p" => {
                        if has_block_child_tags(inner) {
                            parse_nodes_recursive(inner, nodes, depth + 1);
                        } else {
                            let text = strip_and_decode(inner);
                            if !text.is_empty() {
                                nodes.push(ParsedWebviewNode {
                                    kind: WebviewElementKind::Paragraph(text),
                                });
                            }
                        }
                    }
                    "div" | "span" | "section" | "article" | "main" | "header" | "footer"
                    | "aside" | "nav" | "ul" | "ol" | "html" | "body" | "form" | "table"
                    | "tbody" | "thead" | "tr" | "td" | "th" => {
                        if has_child_tags(inner) {
                            parse_nodes_recursive(inner, nodes, depth + 1);
                        } else {
                            let text = strip_and_decode(inner);
                            if !text.is_empty() {
                                nodes.push(ParsedWebviewNode {
                                    kind: WebviewElementKind::Paragraph(text),
                                });
                            }
                        }
                    }
                    _ => {
                        if has_child_tags(inner) {
                            parse_nodes_recursive(inner, nodes, depth + 1);
                        } else {
                            let text = strip_and_decode(inner);
                            if !text.is_empty() {
                                nodes.push(ParsedWebviewNode {
                                    kind: WebviewElementKind::Paragraph(text),
                                });
                            }
                        }
                    }
                }

                rest = next_rest;
            } else {
                break;
            }
        } else {
            let decoded = decode_html_entities(rest.trim());
            if !decoded.is_empty() {
                nodes.push(ParsedWebviewNode {
                    kind: WebviewElementKind::Paragraph(decoded),
                });
            }
            break;
        }
    }
}

impl View for WebviewEditorView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }
        *self.last_bounds.write() = Some(bounds);

        // Base Webview background
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        // When occluded by a non-modal GPU overlay and a cached snapshot exists, paint it cleanly
        // underneath the overlay while the native child WebView surface stays hidden.
        if self.occluded {
            if let Some(ref snapshot) = self.cached_snapshot {
                scene.push_finite_image(ImageQuad::new(bounds, snapshot.clone()));
                *self.button_targets.write() = Vec::new();
                return;
            }
        }

        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.max(0.0)
        } else {
            0.0
        };
        let mut cur_y = bounds.min_y() + 20.0 - safe_scroll;
        let left_x = bounds.min_x() + 24.0;
        let content_w = (bounds.width() - 48.0).max(20.0);
        if !cur_y.is_finite() || !left_x.is_finite() || !content_w.is_finite() {
            *self.button_targets.write() = Vec::new();
            return;
        }

        scene.push_clip(bounds);
        let mut targets = Vec::new();

        for node in &self.nodes {
            if !cur_y.is_finite() {
                break;
            }
            match &node.kind {
                WebviewElementKind::Heading1(text) => {
                    let h1_size = font.font_size * 1.5;
                    let line_h = font.line_height * 1.5;
                    scene.push_finite_text(
                        GlyphRun::new(
                            text.clone(),
                            Point::new(left_x, cur_y),
                            Rect::from_xywh(left_x, cur_y, content_w, line_h),
                            theme.editor_foreground,
                            h1_size,
                        ).with_font_metrics(font),
                    );
                    cur_y += line_h + 12.0;
                }
                WebviewElementKind::Heading2(text) => {
                    let h2_size = font.font_size * 1.25;
                    let line_h = font.line_height * 1.25;
                    scene.push_finite_text(
                        GlyphRun::new(
                            text.clone(),
                            Point::new(left_x, cur_y),
                            Rect::from_xywh(left_x, cur_y, content_w, line_h),
                            theme.editor_foreground,
                            h2_size,
                        ).with_font_metrics(font),
                    );
                    cur_y += line_h + 10.0;
                }
                WebviewElementKind::Heading3(text) => {
                    let h3_size = font.font_size * 1.1;
                    scene.push_finite_text(
                        GlyphRun::new(
                            text.clone(),
                            Point::new(left_x, cur_y),
                            Rect::from_xywh(left_x, cur_y, content_w, font.line_height),
                            theme.editor_foreground,
                            h3_size,
                        ).with_font_metrics(font),
                    );
                    cur_y += font.line_height + 8.0;
                }
                WebviewElementKind::Paragraph(text) => {
                    scene.push_finite_text(
                        GlyphRun::new(
                            text.clone(),
                            Point::new(left_x, cur_y),
                            Rect::from_xywh(left_x, cur_y, content_w, font.line_height),
                            theme.editor_foreground,
                            font.font_size,
                        ).with_font_metrics(font),
                    );
                    cur_y += font.line_height + 8.0;
                }
                WebviewElementKind::ListItem(text) => {
                    let bullet_text = format!("•  {}", text);
                    scene.push_finite_text(
                        GlyphRun::new(
                            bullet_text,
                            Point::new(left_x + 8.0, cur_y),
                            Rect::from_xywh(left_x + 8.0, cur_y, content_w - 8.0, font.line_height),
                            theme.editor_foreground,
                            font.font_size,
                        ).with_font_metrics(font),
                    );
                    cur_y += font.line_height + 4.0;
                }
                WebviewElementKind::CodeBlock(code) => {
                    let block_lines: Vec<&str> = code.lines().collect();
                    let block_h = (block_lines.len() as f32 * font.line_height + 12.0).max(28.0);
                    let block_rect = Rect::from_xywh(left_x, cur_y, content_w, block_h);

                    scene.push_finite_quad(
                        Quad::new(block_rect)
                            .with_background(theme.command_palette_bg)
                            .with_border_edges(theme.panel_border, Edges::all(1.0))
                            .with_corner_radius(4.0),
                    );

                    for (l_idx, line) in block_lines.iter().enumerate() {
                        let line_y = cur_y + 6.0 + l_idx as f32 * font.line_height;
                        if !line_y.is_finite() || !(line_y + font.line_height).is_finite() {
                            break;
                        }
                        scene.push_finite_text(
                            GlyphRun::new(
                                line.to_string(),
                                Point::new(left_x + 10.0, line_y),
                                Rect::from_xywh(
                                    left_x + 10.0,
                                    line_y,
                                    (content_w - 20.0).max(0.0),
                                    font.line_height,
                                ),
                                theme.editor_foreground,
                                font.font_size * 0.9,
                            ).with_font_metrics(font),
                        );
                    }

                    cur_y += block_h + 12.0;
                }
                WebviewElementKind::Button { label, message_payload } => {
                    let btn_w = font.text_width(label) + 24.0;
                    let btn_h = 28.0;
                    let btn_rect = Rect::from_xywh(left_x, cur_y, btn_w, btn_h);
                    if btn_rect.is_finite_positive() {
                        targets.push((btn_rect, message_payload.clone()));

                        scene.push_finite_quad(
                            Quad::new(btn_rect)
                                .with_background(theme.command_palette_selected_bg)
                                .with_border_edges(theme.panel_border, Edges::all(1.0))
                                .with_corner_radius(4.0),
                        );

                        scene.push_finite_text(
                            GlyphRun::new(
                                label.clone(),
                                Point::new(left_x + 12.0, cur_y + 4.0),
                                Rect::from_xywh(
                                    left_x + 12.0,
                                    cur_y + 4.0,
                                    (btn_w - 24.0).max(0.0),
                                    font.line_height,
                                ),
                                theme.editor_foreground,
                                font.font_size * 0.9,
                            ).with_font_metrics(font),
                        );
                    }

                    cur_y += btn_h + 12.0;
                }
                WebviewElementKind::HorizontalRule => {
                    let hr_rect = Rect::from_xywh(left_x, cur_y + 6.0, content_w, 1.0);
                    scene.push_finite_quad(Quad::new(hr_rect).with_background(theme.panel_border));
                    cur_y += 14.0;
                }
            }
        }

        scene.pop_clip();
        *self.button_targets.write() = targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::MouseDown(mouse) => {
                if !mouse.position.x.is_finite()
                    || !mouse.position.y.is_finite()
                    || !bounds.contains(mouse.position)
                {
                    return EventResult::Ignored;
                }

                let targets = self.button_targets.read().clone();
                for (rect, payload) in targets {
                    if rect.is_finite_positive() && rect.contains(mouse.position) {
                        self.send_message_to_host(payload);
                        return EventResult::Consumed;
                    }
                }
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top.max(0.0)
                } else {
                    0.0
                };
                if !scroll.delta_y.is_finite() {
                    self.scroll_top = safe_scroll;
                    return EventResult::Ignored;
                }
                // Negative delta_y scrolls down (increases scroll_top), matching Editor/Markdown/Notebook.
                let next = (safe_scroll - scroll.delta_y).max(0.0);
                self.scroll_top = if next.is_finite() {
                    next
                } else {
                    safe_scroll
                };
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_webview_parsing_and_interactive_button() {
        let html = r#"
            <h1>Cat Coding</h1>
            <p>Welcome to our custom webview extension.</p>
            <hr>
            <button>Click Me</button>
        "#;

        let mut webview = WebviewEditorView::new(
            "webview_test",
            "catCoding",
            "Cat Coding",
            html,
            WebviewOptions {
                enable_scripts: true,
                local_resource_roots: vec![],
            },
            None,
        );

        assert_eq!(webview.nodes.len(), 4);
        assert!(matches!(webview.nodes[0].kind, WebviewElementKind::Heading1(_)));
        assert!(matches!(webview.nodes[1].kind, WebviewElementKind::Paragraph(_)));
        assert!(matches!(webview.nodes[2].kind, WebviewElementKind::HorizontalRule));
        assert!(matches!(webview.nodes[3].kind, WebviewElementKind::Button { .. }));

        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 500.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut scene = Scene::new();
        webview.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.quads().is_empty());

        // Click the button
        let targets = webview.button_targets.read().clone();
        assert_eq!(targets.len(), 1);
        let btn_rect = targets[0].0;

        let click = InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
            Point::new(btn_rect.min_x() + 5.0, btn_rect.min_y() + 5.0),
            rustcode_platform::render::MouseButton::Left,
        ));
        let res = webview.handle_event(&click, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(webview.outbound_messages.len(), 1);
        assert_eq!(webview.outbound_messages[0]["text"], "Click Me");
    }

    #[test]
    fn test_webview_full_document_html_parsing() {
        let full_html = r#"
            <!DOCTYPE html>
            <html lang="en">
            <head>
                <meta charset="UTF-8">
                <title>Ignored Head</title>
                <style>body { color: red; }</style>
                <script>console.log("ignore script content");</script>
            </head>
            <body>
                <!-- Test comment -->
                <div class="main-wrapper">
                    <h1>Title &amp; Header</h1>
                    <p>Paragraph with <strong>bold text</strong> and &lt;escaped&gt; entities.</p>
                    <div class="actions">
                        <button id="submit_btn">Submit Action</button>
                    </div>
                    <hr/>
                    <ul>
                        <li>Item &quot;One&quot;</li>
                        <li>Item &#39;Two&#39;</li>
                    </ul>
                </div>
            </body>
            </html>
        "#;

        let nodes = WebviewEditorView::parse_html(full_html);
        assert_eq!(nodes.len(), 6);

        assert_eq!(
            nodes[0].kind,
            WebviewElementKind::Heading1("Title & Header".to_string())
        );
        assert_eq!(
            nodes[1].kind,
            WebviewElementKind::Paragraph("Paragraph with bold text and <escaped> entities.".to_string())
        );
        assert!(matches!(
            &nodes[2].kind,
            WebviewElementKind::Button { label, message_payload }
                if label == "Submit Action" && message_payload["id"] == "submit_btn"
        ));
        assert_eq!(nodes[3].kind, WebviewElementKind::HorizontalRule);
        assert_eq!(
            nodes[4].kind,
            WebviewElementKind::ListItem("Item \"One\"".to_string())
        );
        assert_eq!(
            nodes[5].kind,
            WebviewElementKind::ListItem("Item 'Two'".to_string())
        );
    }

    #[test]
    fn test_webview_non_finite_bounds_font_and_scroll_no_poison() {
        use rustcode_platform::render::{ScrollEvent, Size};

        let mut webview = WebviewEditorView::new(
            "wv_guard",
            "test",
            "Guard Test",
            "<h1>Hello</h1><p>Body</p><button>Go</button>",
            WebviewOptions::default(),
            None,
        );
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for bad_bounds in [
            Rect::new(Point::zero(), Size::new(800.0, f32::NAN)),
            Rect::from_xywh(0.0, 0.0, f32::INFINITY, 600.0),
            Rect::from_xywh(0.0, 0.0, 0.0, 600.0),
        ] {
            let mut scene = Scene::new();
            webview.render(bad_bounds, &theme, &font, &mut scene);
            assert!(scene.is_empty());
        }

        let valid_bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let extreme_font = FontMetrics {
            font_size: f32::MAX,
            line_height: f32::MAX,
            char_width: f32::MAX,
            ..font.clone()
        };
        let mut extreme_scene = Scene::new();
        webview.render(valid_bounds, &theme, &extreme_font, &mut extreme_scene);
        assert!(extreme_scene.is_empty());

        webview.scroll_top = 40.0;
        for bad_dy in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            webview.handle_event(
                &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, bad_dy)),
                valid_bounds,
            );
            assert!(webview.scroll_top.is_finite());
        }
        assert_eq!(webview.scroll_top, 40.0);

        let mut scene = Scene::new();
        webview.render(valid_bounds, &theme, &font, &mut scene);
        assert!(!scene.is_empty());
        for q in scene.quads() {
            assert!(q.bounds.is_finite());
        }
    }

    #[test]
    fn test_webview_backend_headless_post_message_bounds_and_script_sanitization() {
        use rustcode_ext_host::webview::ExtHostCustomEditorManager;
        use std::sync::Arc;

        let ext_wv = ExtHostWebviewManager::new();
        let ext_ce = ExtHostCustomEditorManager::new();
        let received = Arc::new(RwLock::new(Vec::new()));
        let received_clone = Arc::clone(&received);

        ext_ce.register_provider(
            "catEdit.canvas",
            WebviewOptions {
                enable_scripts: false,
                local_resource_roots: vec![],
            },
            false,
        );
        let session = ext_ce.open_session(
            Some("ce_wv_1"),
            "catEdit.canvas",
            "file:///art.canvas",
            Some("art.canvas"),
            Some(&ext_wv),
        );
        ext_wv.on_did_receive_message(&session.panel_id, move |msg| {
            received_clone.write().push(msg);
        });

        let mut backend = HeadlessWebviewBackend::new();
        backend.inject_outbound_message(serde_json::json!({ "command": "ready", "zoom": 1.5 }));

        let mut view = WebviewEditorView::new(
            &session.panel_id,
            &session.view_type,
            &session.title,
            "<script>alert(1)</script><h1>Canvas</h1>",
            WebviewOptions {
                enable_scripts: false,
                local_resource_roots: vec![],
            },
            Some(ext_wv.clone()),
        )
        .with_backend(Box::new(backend));

        // enable_scripts == false strips script blocks from backend HTML while preserving parsed heading
        assert!(!view.backend.current_html().contains("<script>"));
        assert!(view.backend.current_html().contains("<h1>Canvas</h1>"));

        // Re-inject outbound IPC message after with_backend replaced backend, then drain
        let mut custom_backend = HeadlessWebviewBackend::new();
        custom_backend.inject_outbound_message(serde_json::json!({ "command": "save", "stroke": 3 }));
        view.set_backend(Box::new(custom_backend));
        let drained = view.drain_messages_to_host();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0]["command"], "save");
        assert_eq!(received.read().len(), 1);
        assert_eq!(received.read()[0]["stroke"], 3);

        // Host -> Webview post_message_from_host & bounds/visibility forwarding
        view.post_message_from_host(serde_json::json!({ "command": "render", "layer": 2 }))
            .unwrap();
        assert_eq!(view.inbound_messages.len(), 1);
        assert_eq!(view.inbound_messages[0]["layer"], 2);

        let bounds = Rect::from_xywh(12.0, 40.0, 640.0, 480.0);
        view.sync_backend_bounds(bounds);
        assert_eq!(*view.last_bounds.read(), Some(bounds));
        view.set_visible(false);
        view.set_html("<h2>Updated</h2>");
        assert!(view.backend.current_html().contains("<h2>Updated</h2>"));

        // Close custom editor session cleanly
        assert!(ext_ce.close_session(&session.id, Some(&ext_wv)));
        assert!(ext_wv.get_panel(&session.panel_id).unwrap().is_disposed);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_wry_webview_backend_unattached_fallback_and_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<WryWebviewBackend>();

        let mut backend = WryWebviewBackend::new();
        assert!(!backend.is_attached());
        backend.load_html("<h1>Desktop Wry</h1>");
        assert_eq!(backend.current_html(), "<h1>Desktop Wry</h1>");

        let rect = Rect::from_xywh(10.0, 20.0, 500.0, 400.0);
        backend.set_bounds(rect);
        assert_eq!(backend.bounds(), rect);
        backend.set_visible(false);
        assert!(!backend.is_visible());

        // Unattached post_message buffers cleanly instead of panicking
        backend
            .post_message(&serde_json::json!({ "type": "ping" }))
            .unwrap();
        assert_eq!(backend.pending_inbound_messages().len(), 1);
        assert!(backend.drain_outbound_messages().is_empty());
    }

    #[test]
    fn test_webview_editor_view_local_resource_roots_enforcement() {
        let base = std::env::temp_dir().join(format!(
            "rustcode_wb_wv_root_{}",
            std::process::id()
        ));
        let root = base.join("assets");
        let outside = base.join("private");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("app.js"), "console.log(1);").unwrap();
        std::fs::write(outside.join("key.pem"), "PRIVATE").unwrap();

        let view = WebviewEditorView::new(
            "wv_res",
            "ext.demo",
            "Demo",
            "<h1>Demo</h1>",
            WebviewOptions {
                enable_scripts: false,
                local_resource_roots: vec![root.clone()],
            },
            None,
        );
        let bytes = view
            .load_local_resource(&format!("rustcode-webview://local{}", rustcode_platform::path_to_file_uri(&root.join("app.js")).strip_prefix("file://").unwrap()))
            .unwrap();
        assert_eq!(bytes, b"console.log(1);");
        assert!(view
            .load_local_resource(&format!("{}/../private/key.pem", root.display()))
            .is_err());
        assert!(view
            .load_local_resource(&outside.join("key.pem").to_string_lossy())
            .is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_webview_utf8_multibyte_parsing_no_panic_and_scroll_direction() {
        use rustcode_platform::render::ScrollEvent;

        // Includes multi-byte CJK, emoji, and Turkish dotted 'İ' (which expands under to_lowercase).
        let html = "<!DOCTYPE html><html><head><style>/* 🚀 */</style></head>\
            <body><div><h1>İstanbül 日本語 🎉</h1>\
            <p>Emoji café résumé &#notnum; &#65; &amp; <span>nested — text</span></p>\
            <button id=\"b1\">実行 ▶</button></div></body></html>";
        let mut view = WebviewEditorView::new(
            "wv_utf8",
            "demo",
            "UTF-8 Test",
            html,
            WebviewOptions {
                enable_scripts: false,
                local_resource_roots: vec![],
            },
            None,
        );
        assert_eq!(view.nodes.len(), 3);
        assert_eq!(
            view.nodes[0].kind,
            WebviewElementKind::Heading1("İstanbül 日本語 🎉".to_string())
        );
        assert!(matches!(
            &view.nodes[1].kind,
            WebviewElementKind::Paragraph(t) if t.contains("A & nested — text")
        ));

        // Scroll down (negative delta_y) increases scroll_top; scroll up decreases it.
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 400.0);
        assert_eq!(view.scroll_top, 0.0);
        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, -80.0)),
            bounds,
        );
        assert_eq!(view.scroll_top, 80.0);
        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, 30.0)),
            bounds,
        );
        assert_eq!(view.scroll_top, 50.0);
    }

    #[test]
    fn test_webview_ready_queue_fifo_state_persistence_theme_and_retain_context() {
        let ext_wv = ExtHostWebviewManager::new();
        ext_wv.create_panel(
            "wv_hard",
            "ext.hard",
            "Hardened",
            WebviewOptions {
                enable_scripts: true,
                local_resource_roots: vec![],
            },
        );
        let mut view = WebviewEditorView::new(
            "wv_hard",
            "ext.hard",
            "Hardened",
            "<h1>Hello</h1>",
            WebviewOptions {
                enable_scripts: true,
                local_resource_roots: vec![],
            },
            Some(ext_wv.clone()),
        );

        // Injected CSP, --vscode-* CSS variables, and vscode-dark body class
        let prepared = view.backend.current_html();
        assert!(prepared.contains("Content-Security-Policy"));
        assert!(prepared.contains("--vscode-editor-background"));
        assert!(prepared.contains("vscode-dark"));

        // Messages posted before ready are queued FIFO
        assert!(!view.is_ready());
        view.post_message_from_host(serde_json::json!({ "seq": 1 })).unwrap();
        view.post_message_from_host(serde_json::json!({ "seq": 2 })).unwrap();
        assert_eq!(view.queued_message_count(), 2);

        // Inject ready handshake + internal setState + real extension message
        let mut backend = HeadlessWebviewBackend::new();
        backend.inject_ready_signal();
        backend.inject_outbound_message(serde_json::json!({
            "__rustcode_internal": "setState",
            "state": { "cursor": 7 }
        }));
        backend.inject_outbound_message(serde_json::json!({ "cmd": "ping" }));
        view.set_backend(Box::new(backend));
        view.post_message_from_host(serde_json::json!({ "n": 10 })).unwrap();
        view.post_message_from_host(serde_json::json!({ "n": 20 })).unwrap();
        assert_eq!(view.queued_message_count(), 2);

        let drained = view.drain_messages_to_host();
        // Internal control messages are NOT leaked to extension listeners
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0]["cmd"], "ping");
        assert!(view.is_ready());
        assert_eq!(view.queued_message_count(), 0);
        assert_eq!(view.persisted_state(), Some(&serde_json::json!({ "cursor": 7 })));
        assert_eq!(
            ext_wv.get_persisted_state("wv_hard"),
            Some(serde_json::json!({ "cursor": 7 }))
        );

        // Live theme switch updates CSS variables & class without reloading HTML
        let light = ThemeService::default_light_theme();
        view.apply_theme(&light, &FontMetrics::default_monospace());
        assert_eq!(view.theme_body_class, "vscode-light");
        assert!(view.is_ready());

        // retainContextWhenHidden = true preserves context across hide/show
        let gen_before = view.backend.context_generation();
        view.set_retain_context_when_hidden(true);
        view.set_visible(false);
        view.set_visible(true);
        assert_eq!(view.backend.context_generation(), gen_before);
        assert!(view.is_ready());

        // retainContextWhenHidden = false releases context on hide and reloads on show
        view.set_retain_context_when_hidden(false);
        view.set_visible(false);
        assert!(view.is_context_suspended());
        assert!(!view.is_ready());
        assert_eq!(view.backend.context_generation(), gen_before + 1);
        view.set_visible(true);
        assert!(!view.is_context_suspended());
        assert!(view.backend.current_html().contains("__RUSTCODE_INITIAL_STATE__"));

        // Occlusion hides native backend without releasing context or forgetting logical visibility
        let mut coord = OverlayOcclusionCoordinator::new();
        let rect = Rect::from_xywh(100.0, 50.0, 500.0, 400.0);
        coord.register_webview("wv_hard", rect, true);
        coord.register_overlay(
            "quickinput",
            OverlayKind::QuickInput,
            Rect::from_xywh(200.0, 60.0, 300.0, 200.0),
        );
        let dec = coord.apply_to_webview("wv_hard", &mut view);
        assert!(dec.is_occluded());
        assert!(view.is_occluded());
        assert!(!view.is_visible());
        assert!(view.logical_visible);

        coord.remove_overlay("quickinput");
        let dec2 = coord.apply_to_webview("wv_hard", &mut view);
        assert!(dec2.is_native_visible());
        assert!(!view.is_occluded());
        assert!(view.is_visible());
    }

    #[test]
    fn test_custom_protocol_response_content_type_and_security() {
        let dir = std::env::temp_dir().join(format!("rustcode_wv_proto_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bundle.js"), b"export const x = 1;").unwrap();
        std::fs::write(dir.join("style.css"), b"body{}").unwrap();
        std::fs::write(dir.join("doc.pdf"), b"%PDF-1.7").unwrap();

        let js_uri = rustcode_ext_host::webview::path_to_webview_uri(
            &dir.join("bundle.js").to_string_lossy(),
            std::slice::from_ref(&dir),
        )
        .unwrap();
        let resp_js = build_custom_protocol_response(&js_uri, std::slice::from_ref(&dir));
        assert_eq!(resp_js.status, 200);
        assert_eq!(resp_js.content_type, "text/javascript; charset=utf-8");

        let css_uri = rustcode_ext_host::webview::path_to_webview_uri(
            &dir.join("style.css").to_string_lossy(),
            std::slice::from_ref(&dir),
        )
        .unwrap();
        let resp_css = build_custom_protocol_response(&css_uri, std::slice::from_ref(&dir));
        assert_eq!(resp_css.status, 200);
        assert_eq!(resp_css.content_type, "text/css; charset=utf-8");

        let pdf_uri = rustcode_ext_host::webview::path_to_webview_uri(
            &dir.join("doc.pdf").to_string_lossy(),
            std::slice::from_ref(&dir),
        )
        .unwrap();
        let resp_pdf = build_custom_protocol_response(&pdf_uri, std::slice::from_ref(&dir));
        assert_eq!(resp_pdf.status, 200);
        assert_eq!(resp_pdf.content_type, "application/pdf");

        let resp_403 = build_custom_protocol_response(
            &format!("{js_uri}/../../secret.txt"),
            std::slice::from_ref(&dir),
        );
        assert_eq!(resp_403.status, 403);

        let missing = rustcode_ext_host::webview::path_to_webview_uri(
            &dir.join("missing.png").to_string_lossy(),
            std::slice::from_ref(&dir),
        )
        .unwrap();
        let resp_404 = build_custom_protocol_response(&missing, std::slice::from_ref(&dir));
        assert_eq!(resp_404.status, 404);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
