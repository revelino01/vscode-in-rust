//! Built-in Simple Browser view built over the hardened [`WebviewEditorView`].
//!
//! Features:
//! - Safe URL normalization (`http://` / `https://` only; explicitly blocks `file://`,
//!   `javascript:`, `vbscript:`, `data:`, `blob:`, `ftp:`, and control characters).
//! - Toolbar with Back, Forward, Reload, editable URL bar (full `TextInput` editing/IME),
//!   and Open External action.
//! - Deterministic navigation history stack with forward truncation on new navigations.
//! - Loading / Loaded / Error state tracking and sandboxed iframe HTML wrapper.

use super::csp_engine::{check_browser_url, escape_html_attr, CspPolicyOptions};
use super::WebviewEditorView;
use crate::text_input::{TextInput, TextInputRenderStyle};
use parking_lot::RwLock;
use rustcode_ext_host::webview::{ExtHostWebviewManager, WebviewOptions};
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::ColorTheme;
use serde_json::Value;

pub const SIMPLE_BROWSER_VIEW_TYPE: &str = "simpleBrowser.view";
pub const SIMPLE_BROWSER_URI_PREFIX: &str = "simple-browser://";
const TOOLBAR_HEIGHT: f32 = 38.0;

/// Returns `true` when `uri` targets a built-in Simple Browser tab.
pub fn is_simple_browser_uri(uri: &str) -> bool {
    uri.starts_with(SIMPLE_BROWSER_URI_PREFIX)
}

/// Errors produced when validating or normalizing a Simple Browser URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimpleBrowserError {
    EmptyUrl,
    InvalidCharacters,
    BlockedScheme(String),
    InvalidHost,
}

impl std::fmt::Display for SimpleBrowserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyUrl => write!(f, "URL cannot be empty"),
            Self::InvalidCharacters => write!(f, "URL contains disallowed control characters"),
            Self::BlockedScheme(scheme) => {
                write!(
                    f,
                    "Blocked unsafe URL scheme '{scheme}:' — only http:// and https:// are permitted"
                )
            }
            Self::InvalidHost => write!(f, "URL must contain a valid hostname"),
        }
    }
}

/// Normalize and strictly validate a user-entered Simple Browser URL.
///
/// - Only `http://` and `https://` schemes are allowed.
/// - `file://`, `javascript:`, `vbscript:`, `data:`, `blob:`, `ftp:`, `about:`, `chrome:`, etc.
///   are explicitly blocked.
/// - Bare hosts without a scheme default to `http://` for loopback (`localhost`, `127.0.0.1`,
///   `[::1]`) and `https://` for everything else.
pub fn normalize_browser_url(raw: &str) -> Result<String, SimpleBrowserError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SimpleBrowserError::EmptyUrl);
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
    {
        return Err(SimpleBrowserError::InvalidCharacters);
    }

    let gate_check = check_browser_url(trimmed);
    if !gate_check.allowed {
        return match gate_check.reason.as_str() {
            "empty or control characters" => Err(SimpleBrowserError::InvalidCharacters),
            "blocked scheme" => {
                let scheme = trimmed
                    .split(':')
                    .next()
                    .unwrap_or("unknown")
                    .to_ascii_lowercase();
                Err(SimpleBrowserError::BlockedScheme(scheme))
            }
            _ => Err(SimpleBrowserError::InvalidHost),
        };
    }

    let lower = trimmed.to_ascii_lowercase();
    let normalized = if lower.starts_with("http://") || lower.starts_with("https://") {
        gate_check.normalized_url
    } else if looks_like_loopback(trimmed) {
        format!("http://{trimmed}")
    } else {
        gate_check.normalized_url
    };

    // Validate non-empty authority/host without whitespace
    let after_scheme = normalized
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains(char::is_whitespace) {
        return Err(SimpleBrowserError::InvalidHost);
    }
    let host_part = authority.rsplit('@').next().unwrap_or("");
    let bare_host = if host_part.starts_with('[') {
        host_part
            .split(']')
            .next()
            .map(|h| h.trim_start_matches('['))
            .unwrap_or("")
    } else {
        host_part.split(':').next().unwrap_or("")
    };
    if bare_host.is_empty() {
        return Err(SimpleBrowserError::InvalidHost);
    }

    Ok(normalized)
}

fn looks_like_loopback(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    let authority = lower.split(['/', '?', '#']).next().unwrap_or("");
    let host = if authority.starts_with('[') {
        authority.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1")
}

/// Loading lifecycle state of a [`SimpleBrowserView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimpleBrowserLoadState {
    Idle,
    Loading { url: String },
    Loaded { url: String, title: String },
    Error { url: String, message: String },
}

/// Outbound workbench action emitted by [`SimpleBrowserView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimpleBrowserAction {
    Navigate(String),
    Reload(String),
    OpenExternal(String),
    TitleChanged(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimpleBrowserClickTarget {
    Back,
    Forward,
    Reload,
    UrlBar,
    OpenExternal,
    Content,
}

/// Built-in Simple Browser editor view wrapping a hardened [`WebviewEditorView`].
pub struct SimpleBrowserView {
    pub id: String,
    pub title: String,
    pub current_url: String,
    pub history: Vec<String>,
    pub history_index: Option<usize>,
    pub load_state: SimpleBrowserLoadState,
    pub url_input: TextInput,
    pub url_focused: bool,
    script_nonce: String,
    pub webview: WebviewEditorView,
    pub last_action: Option<SimpleBrowserAction>,
    pub hit_targets: RwLock<Vec<(Rect, SimpleBrowserClickTarget)>>,
}

impl SimpleBrowserView {
    pub fn new(
        id: impl Into<String>,
        initial_url: Option<&str>,
        ext_host_manager: Option<ExtHostWebviewManager>,
    ) -> Self {
        let id = id.into();
        let mut webview = WebviewEditorView::new(
            &id,
            SIMPLE_BROWSER_VIEW_TYPE,
            "Simple Browser",
            "",
            WebviewOptions {
                enable_scripts: true,
                local_resource_roots: Vec::new(),
            },
            ext_host_manager,
        );
        let script_nonce = uuid::Uuid::new_v4().simple().to_string();
        webview.set_csp_options(CspPolicyOptions {
            enable_scripts: true,
            script_nonce: Some(script_nonce.clone()),
            allow_frame_origins: vec!["http:".to_string(), "https:".to_string()],
            allow_object_origins: Vec::new(),
            allow_connect_origins: Vec::new(),
        });
        webview.set_retain_context_when_hidden(true);

    let mut view = Self {
            id,
            title: "Simple Browser".to_string(),
            current_url: String::new(),
            history: Vec::new(),
            history_index: None,
            load_state: SimpleBrowserLoadState::Idle,
            url_input: TextInput::new(""),
            url_focused: false,
            script_nonce,
            webview,
            last_action: None,
            hit_targets: RwLock::new(Vec::new()),
        };

        if let Some(raw) = initial_url {
            let _ = view.navigate(raw);
        } else {
            view.refresh_webview_html();
        }
        view
    }

    pub fn take_last_action(&mut self) -> Option<SimpleBrowserAction> {
        self.last_action.take()
    }

    pub fn can_go_back(&self) -> bool {
        self.history_index.is_some_and(|idx| idx > 0)
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_index
            .is_some_and(|idx| idx + 1 < self.history.len())
    }

    /// Navigate to `raw_url`, validating scheme safety and pushing onto the history stack.
    pub fn navigate(&mut self, raw_url: &str) -> Result<String, SimpleBrowserError> {
        match normalize_browser_url(raw_url) {
            Ok(url) => {
                if let Some(idx) = self.history_index {
                    if self.history.get(idx).map(String::as_str) != Some(url.as_str()) {
                        self.history.truncate(idx + 1);
                        self.history.push(url.clone());
                        self.history_index = Some(self.history.len() - 1);
                    }
                } else {
                    self.history.push(url.clone());
                    self.history_index = Some(0);
                }
                self.current_url = url.clone();
                self.url_input.set_text(&url);
                self.url_focused = false;
                self.load_state = SimpleBrowserLoadState::Loading { url: url.clone() };
                self.title = format!("Simple Browser — {}", display_host(&url));
                self.webview.title = self.title.clone();
                self.refresh_webview_html();
                self.last_action = Some(SimpleBrowserAction::Navigate(url.clone()));
                Ok(url)
            }
            Err(err) => {
                self.load_state = SimpleBrowserLoadState::Error {
                    url: raw_url.trim().to_string(),
                    message: err.to_string(),
                };
                self.refresh_webview_html();
                Err(err)
            }
        }
    }

    pub fn go_back(&mut self) -> bool {
        if let Some(idx) = self.history_index {
            if idx > 0 {
                let next_idx = idx - 1;
                self.history_index = Some(next_idx);
                let url = self.history[next_idx].clone();
                self.apply_history_url(url);
                return true;
            }
        }
        false
    }

    pub fn go_forward(&mut self) -> bool {
        if let Some(idx) = self.history_index {
            if idx + 1 < self.history.len() {
                let next_idx = idx + 1;
                self.history_index = Some(next_idx);
                let url = self.history[next_idx].clone();
                self.apply_history_url(url);
                return true;
            }
        }
        false
    }

    fn apply_history_url(&mut self, url: String) {
        self.current_url = url.clone();
        self.url_input.set_text(&url);
        self.url_focused = false;
        self.load_state = SimpleBrowserLoadState::Loading { url: url.clone() };
        self.title = format!("Simple Browser — {}", display_host(&url));
        self.webview.title = self.title.clone();
        self.refresh_webview_html();
        self.last_action = Some(SimpleBrowserAction::Navigate(url));
    }

    pub fn reload(&mut self) {
        if !self.current_url.is_empty() {
            self.load_state = SimpleBrowserLoadState::Loading {
                url: self.current_url.clone(),
            };
            self.refresh_webview_html();
            self.last_action = Some(SimpleBrowserAction::Reload(self.current_url.clone()));
        }
    }

    pub fn open_external(&mut self) {
        if !self.current_url.is_empty() && normalize_browser_url(&self.current_url).is_ok() {
            self.last_action = Some(SimpleBrowserAction::OpenExternal(self.current_url.clone()));
        }
    }

    pub fn mark_loaded(&mut self, title: Option<&str>) {
        if self.current_url.is_empty() {
            return;
        }
        let resolved_title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| display_host(&self.current_url));
        self.title = resolved_title.clone();
        self.webview.title = resolved_title.clone();
        self.load_state = SimpleBrowserLoadState::Loaded {
            url: self.current_url.clone(),
            title: resolved_title.clone(),
        };
        self.last_action = Some(SimpleBrowserAction::TitleChanged(resolved_title));
    }

    pub fn set_error(&mut self, message: impl Into<String>) {
        self.load_state = SimpleBrowserLoadState::Error {
            url: self.current_url.clone(),
            message: message.into(),
        };
        self.refresh_webview_html();
    }

    pub fn apply_theme(&mut self, theme: &ColorTheme, font: &FontMetrics) {
        self.webview.apply_theme(theme, font);
    }

    /// Poll outbound messages from the embedded webview (`loaded`, `error`, `openExternal`, `didChangeTitle`).
    pub fn poll_messages(&mut self) {
        let msgs = self.webview.drain_messages_to_host();
        for msg in msgs {
            self.handle_webview_message(&msg);
        }
    }

    fn handle_webview_message(&mut self, msg: &Value) {
        let Some(kind) = msg.get("type").and_then(Value::as_str) else {
            return;
        };
        match kind {
            "loaded" => {
                let title = msg.get("title").and_then(Value::as_str);
                self.mark_loaded(title);
            }
            "error" => {
                let detail = msg
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Failed to load page");
                self.set_error(detail);
            }
            "openExternal" => {
                if let Some(url) = msg.get("url").and_then(Value::as_str) {
                    if let Ok(safe) = normalize_browser_url(url) {
                        self.last_action = Some(SimpleBrowserAction::OpenExternal(safe));
                    }
                } else {
                    self.open_external();
                }
            }
            "didChangeTitle" => {
                if let Some(title) = msg.get("title").and_then(Value::as_str) {
                    self.mark_loaded(Some(title));
                }
            }
            _ => {}
        }
    }

    /// Generate the sandboxed HTML wrapper document hosting the target URL inside an `<iframe>`.
    pub fn build_wrapper_html(&self) -> String {
        match &self.load_state {
            SimpleBrowserLoadState::Idle => r#"<!DOCTYPE html>
<html>
<head><meta charset="UTF-8"><title>Simple Browser</title>
<style>
html,body{margin:0;height:100%;display:flex;align-items:center;justify-content:center;font-family:var(--vscode-font-family);}
.empty{text-align:center;opacity:0.8;padding:24px;}
</style></head>
<body><div class="empty"><h2>Simple Browser</h2><p>Enter an http:// or https:// URL above to preview.</p></div></body>
</html>"#
                .to_string(),
            SimpleBrowserLoadState::Error { url, message } => {
                let safe_url = escape_html_attr(url);
                let safe_msg = escape_html_attr(message);
                format!(
                    r#"<!DOCTYPE html>
<html>
<head><meta charset="UTF-8"><title>Simple Browser Error</title>
<style>
html,body{{margin:0;padding:32px;font-family:var(--vscode-font-family);}}
.err{{border:1px solid var(--vscode-inputValidation-errorBorder,#f14c4c);padding:16px;border-radius:4px;}}
</style></head>
<body><div class="err"><h2>Unable to open page</h2><p>{safe_msg}</p><p><code>{safe_url}</code></p></div></body>
</html>"#
                )
            }
            SimpleBrowserLoadState::Loading { url }
            | SimpleBrowserLoadState::Loaded { url, .. } => {
                let safe_url = escape_html_attr(url);
                let nonce = &self.script_nonce;
                format!(
                    r#"<!DOCTYPE html>
<html>
<head><meta charset="UTF-8"><title>{safe_url}</title>
<style>
html,body{{margin:0;padding:0;width:100%;height:100%;overflow:hidden;}}
iframe{{width:100%;height:100%;border:none;background:#fff;}}
</style></head>
<body>
<iframe id="rustcode-simple-browser-frame" src="{safe_url}" sandbox="allow-scripts allow-forms allow-same-origin allow-popups" referrerpolicy="no-referrer"></iframe>
<script nonce="{nonce}">
(function(){{
  var vscode = typeof acquireVsCodeApi === 'function' ? acquireVsCodeApi() : null;
  var frame = document.getElementById('rustcode-simple-browser-frame');
  if (frame && vscode) {{
    frame.addEventListener('load', function() {{
      var t = '';
      try {{ t = frame.contentDocument ? (frame.contentDocument.title || '') : ''; }} catch (_) {{}}
      vscode.postMessage({{ type: 'loaded', title: t }});
    }});
    frame.addEventListener('error', function() {{
      vscode.postMessage({{ type: 'error', message: 'The page could not be embedded (check X-Frame-Options / CSP).' }});
    }});
  }}
}})();
</script>
</body>
</html>"#
                )
            }
        }
    }

    fn refresh_webview_html(&mut self) {
        let html = self.build_wrapper_html();
        self.webview.set_html(&html);
    }

    /// Bounds reserved for the embedded `WebviewEditorView` below the browser toolbar.
    pub fn content_bounds(bounds: Rect) -> Rect {
        let th = TOOLBAR_HEIGHT.min(bounds.height().max(0.0));
        Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y() + th,
            bounds.width().max(0.0),
            (bounds.height() - th).max(0.0),
        )
    }
}

fn display_host(url: &str) -> String {
    let after = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    after
        .split(['/', '?', '#'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(url)
        .to_string()
}

impl View for SimpleBrowserView {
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
        let mut targets = Vec::new();
        let toolbar_h = TOOLBAR_HEIGHT.min(bounds.height());
        let toolbar_rect =
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), toolbar_h);

        scene.push_finite_quad(
            Quad::new(toolbar_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let btn_y = bounds.min_y() + 6.0;
        let btn_h = (toolbar_h - 12.0).max(18.0);
        let btn_w = 28.0f32;
        let mut x = bounds.min_x() + 8.0;

        let nav_buttons: [(&str, SimpleBrowserClickTarget, bool); 3] = [
            ("<", SimpleBrowserClickTarget::Back, self.can_go_back()),
            (">", SimpleBrowserClickTarget::Forward, self.can_go_forward()),
            (
                "R",
                SimpleBrowserClickTarget::Reload,
                !self.current_url.is_empty(),
            ),
        ];

        for (label, target, enabled) in nav_buttons {
            let rect = Rect::from_xywh(x, btn_y, btn_w, btn_h);
            scene.push_finite_quad(
                Quad::new(rect)
                    .with_background(theme.tab_inactive_bg)
                    .with_border(theme.panel_border, 1.0)
                    .with_corner_radius(3.0),
            );
            let color = if enabled {
                theme.editor_foreground
            } else {
                theme.editor_line_number
            };
            scene.push_finite_text(
                GlyphRun::new(
                    label.to_string(),
                    Point::new(x + 9.0, btn_y + (btn_h - font.line_height) / 2.0),
                    rect,
                    color,
                    font.font_size * 0.9,
                )
                .with_font_metrics(font),
            );
            targets.push((rect, target));
            x += btn_w + 4.0;
        }

        // Open External button on right
        let ext_w = (font.text_width("External") + 14.0).max(60.0);
        let ext_x = (bounds.max_x() - ext_w - 8.0).max(x + 40.0);
        let ext_rect = Rect::from_xywh(ext_x, btn_y, ext_w, btn_h);
        if ext_rect.max_x() <= bounds.max_x() {
            scene.push_finite_quad(
                Quad::new(ext_rect)
                    .with_background(theme.tab_inactive_bg)
                    .with_border(theme.panel_border, 1.0)
                    .with_corner_radius(3.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    "External".to_string(),
                    Point::new(ext_x + 7.0, btn_y + (btn_h - font.line_height) / 2.0),
                    ext_rect,
                    if self.current_url.is_empty() {
                        theme.editor_line_number
                    } else {
                        theme.editor_foreground
                    },
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
            targets.push((ext_rect, SimpleBrowserClickTarget::OpenExternal));
        }

        // URL input bar in middle
        let url_w = (ext_x - x - 8.0).max(20.0);
        let url_rect = Rect::from_xywh(x, btn_y, url_w, btn_h);
        scene.push_finite_quad(
            Quad::new(url_rect)
                .with_background(theme.editor_background)
                .with_border(
                    if self.url_focused {
                        theme.activity_bar_active_border
                    } else {
                        theme.panel_border
                    },
                    if self.url_focused { 1.5 } else { 1.0 },
                )
                .with_corner_radius(3.0),
        );
        let inner_url_rect = Rect::from_xywh(
            url_rect.min_x() + 6.0,
            url_rect.min_y(),
            (url_rect.width() - 12.0).max(4.0),
            url_rect.height(),
        );
        let input_style = TextInputRenderStyle {
            placeholder: "https://localhost:3000",
            font_size: font.font_size * 0.9,
            text_color: theme.editor_foreground,
            placeholder_color: theme.editor_line_number,
            selection_bg: theme.command_palette_selected_bg,
            selection_fg: theme.editor_foreground,
            caret_color: theme.editor_cursor,
            focused: self.url_focused,
            caret_visible: self.url_focused,
        };
        self.url_input
            .state
            .render(&self.url_input.text, inner_url_rect, font, &input_style, scene);
        targets.push((url_rect, SimpleBrowserClickTarget::UrlBar));

        // Status indicator + WebView content below toolbar
        let content_rect = Self::content_bounds(bounds);
        if content_rect.is_finite_positive() {
            targets.push((content_rect, SimpleBrowserClickTarget::Content));
            self.webview.render(content_rect, theme, font, scene);
            if let SimpleBrowserLoadState::Loading { ref url } = self.load_state {
                let banner = Rect::from_xywh(
                    content_rect.min_x() + 12.0,
                    content_rect.min_y() + 8.0,
                    (content_rect.width() - 24.0).max(20.0),
                    font.line_height + 6.0,
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        format!("Loading {url}..."),
                        Point::new(banner.min_x(), banner.min_y()),
                        banner,
                        theme.editor_line_number,
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
            }
        }

        *self.hit_targets.write() = targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::MouseDown(mouse) => {
                if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                    self.url_focused = false;
                    return EventResult::Ignored;
                }
                let hit = self
                    .hit_targets
                    .read()
                    .iter()
                    .rev()
                    .find(|(r, _)| r.contains(mouse.position))
                    .map(|(_, t)| *t);
                match hit {
                    Some(SimpleBrowserClickTarget::Back) => {
                        self.url_focused = false;
                        self.go_back();
                        EventResult::Consumed
                    }
                    Some(SimpleBrowserClickTarget::Forward) => {
                        self.url_focused = false;
                        self.go_forward();
                        EventResult::Consumed
                    }
                    Some(SimpleBrowserClickTarget::Reload) => {
                        self.url_focused = false;
                        self.reload();
                        EventResult::Consumed
                    }
                    Some(SimpleBrowserClickTarget::OpenExternal) => {
                        self.url_focused = false;
                        self.open_external();
                        EventResult::Consumed
                    }
                    Some(SimpleBrowserClickTarget::UrlBar) => {
                        self.url_focused = true;
                        self.url_input.state.select_all(&self.url_input.text);
                        EventResult::Consumed
                    }
                    Some(SimpleBrowserClickTarget::Content) => {
                        self.url_focused = false;
                        let content_rect = Self::content_bounds(bounds);
                        self.webview.handle_event(event, content_rect)
                    }
                    None => EventResult::Ignored,
                }
            }
            InputEvent::KeyDown(key) if self.url_focused => match key.key {
                KeyCode::Enter => {
                    let target = self.url_input.text.clone();
                    let _ = self.navigate(&target);
                    EventResult::Consumed
                }
                KeyCode::Escape => {
                    self.url_input.set_text(&self.current_url);
                    self.url_focused = false;
                    EventResult::Consumed
                }
                _ => {
                    let outcome =
                        self.url_input
                            .state
                            .handle_key_down(&mut self.url_input.text, key, None);
                    if outcome.consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    }
                }
            },
            InputEvent::ScrollWheel(_) => {
                let content_rect = Self::content_bounds(bounds);
                self.webview.handle_event(event, content_rect)
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_simple_browser_url_normalization_and_scheme_blocking() {
        assert_eq!(
            normalize_browser_url("https://rust-lang.org/docs").unwrap(),
            "https://rust-lang.org/docs"
        );
        assert_eq!(
            normalize_browser_url("HTTP://Example.com:8080/a").unwrap(),
            "http://Example.com:8080/a"
        );
        assert_eq!(
            normalize_browser_url("localhost:5173").unwrap(),
            "http://localhost:5173"
        );
        assert_eq!(
            normalize_browser_url("127.0.0.1:8000/app").unwrap(),
            "http://127.0.0.1:8000/app"
        );
        assert_eq!(
            normalize_browser_url("example.com/path").unwrap(),
            "https://example.com/path"
        );

        for bad in [
            "file:///etc/passwd",
            "FILE:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "JAVASCRIPT:void(0)",
            "vbscript:msgbox(1)",
            "data:text/html,<script>alert(1)</script>",
            "ftp://example.com/file",
        ] {
            assert!(
                matches!(
                    normalize_browser_url(bad),
                    Err(SimpleBrowserError::BlockedScheme(_))
                ),
                "expected BlockedScheme for {bad}"
            );
        }
        assert_eq!(
            normalize_browser_url("   "),
            Err(SimpleBrowserError::EmptyUrl)
        );
        assert_eq!(
            normalize_browser_url("https://example.com/\nfoo"),
            Err(SimpleBrowserError::InvalidCharacters)
        );
    }

    #[test]
    fn test_simple_browser_history_stack_reload_and_external() {
        let mut browser = SimpleBrowserView::new("sb_1", Some("https://one.test"), None);
        assert_eq!(browser.current_url, "https://one.test");
        assert!(!browser.can_go_back());
        assert!(!browser.can_go_forward());
        assert!(browser.webview.retain_context_when_hidden);
        assert!(browser
            .webview
            .backend
            .current_html()
            .contains("frame-src http: https:"));

        browser.navigate("https://two.test").unwrap();
        browser.navigate("https://three.test").unwrap();
        assert!(browser.can_go_back());
        assert!(browser.go_back());
        assert_eq!(browser.current_url, "https://two.test");
        assert!(browser.can_go_forward());

        // Navigating while back truncates forward history
        browser.navigate("https://four.test").unwrap();
        assert!(!browser.can_go_forward());
        assert_eq!(
            browser.history,
            vec!["https://one.test", "https://two.test", "https://four.test"]
        );

        // Blocked scheme transitions into Error state without pushing to history
        assert!(browser.navigate("javascript:alert(1)").is_err());
        assert!(matches!(
            browser.load_state,
            SimpleBrowserLoadState::Error { .. }
        ));
        assert_eq!(browser.history.len(), 3);

        browser.reload();
        assert_eq!(
            browser.take_last_action(),
            Some(SimpleBrowserAction::Reload("https://four.test".to_string()))
        );
        browser.open_external();
        assert_eq!(
            browser.take_last_action(),
            Some(SimpleBrowserAction::OpenExternal(
                "https://four.test".to_string()
            ))
        );

        let mut scene = Scene::new();
        browser.render(
            Rect::from_xywh(0.0, 0.0, 800.0, 500.0),
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut scene,
        );
        assert!(scene.contains_text("External"));
    }
}
