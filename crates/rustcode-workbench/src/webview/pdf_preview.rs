//! Built-in read-only PDF Preview binary editor view (`*.pdf`).
//!
//! Features:
//! - Safe, non-panicking pure-Rust PDF metadata extractor (header version, page count via
//!   `/Type /Pages` `/Count` and `/Type /Page` fallback, `/Title`, `/Author`, `/Subject`,
//!   `/Creator`, literal & hex PDF strings incl. UTF-16BE BOM, `/Encrypt` flag).
//! - Lightweight uncompressed PDF text-object search (`Tj`/`TJ` string extraction) for
//!   match counts and page navigation.
//! - Toolbar with Prev/Next page, jump-to-page input, zoom controls (`-`, `+`, percentage,
//!   `Fit Width`, `Fit Page`), and text search bar.
//! - Hardened [`WebviewEditorView`] streaming the PDF strictly via `rustcode-webview://`
//!   (with `local_resource_roots` scoped to the file's parent directory and `application/pdf`
//!   `Content-Type`).

use super::csp_engine::{escape_html_attr, CspPolicyOptions};
use super::WebviewEditorView;
use crate::text_input::{TextInput, TextInputRenderStyle};
use parking_lot::RwLock;
use rustcode_ext_host::webview::{path_to_webview_uri, ExtHostWebviewManager, WebviewOptions};
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::ColorTheme;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const PDF_PREVIEW_VIEW_TYPE: &str = "rustcode.pdfPreview";
const TOOLBAR_HEIGHT: f32 = 38.0;
const SEARCH_BAR_HEIGHT: f32 = 32.0;
const MAX_SCAN_BYTES: usize = 32 * 1024 * 1024;
const MAX_PAGE_COUNT_SANITY: usize = 250_000;
const MIN_ZOOM_PERCENT: u16 = 25;
const MAX_ZOOM_PERCENT: u16 = 400;

/// Returns `true` when `path_or_uri` refers to a `.pdf` file (ignoring query/fragment).
pub fn is_pdf_path(path_or_uri: &str) -> bool {
    let base = path_or_uri.split(['?', '#']).next().unwrap_or(path_or_uri);
    Path::new(base)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Extracted metadata from a raw PDF byte slice (guaranteed panic-free on malformed inputs).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PdfMetadata {
    pub is_valid_header: bool,
    pub version: Option<String>,
    pub page_count: usize,
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub creator: Option<String>,
    pub file_size_bytes: u64,
    pub is_encrypted: bool,
    pub has_eof_marker: bool,
    pub warnings: Vec<String>,
}

/// A text search match extracted from uncompressed PDF literal/hex text operands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfSearchMatch {
    /// 1-based estimated page number (clamped to `1..=page_count.max(1)`).
    pub page: usize,
    pub snippet: String,
    pub byte_offset: usize,
}

/// Zoom mode for [`PdfPreviewView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfZoomMode {
    #[default]
    FitWidth,
    FitPage,
    Percent(u16),
}

impl PdfZoomMode {
    pub fn label(self) -> String {
        match self {
            Self::FitWidth => "Fit Width".to_string(),
            Self::FitPage => "Fit Page".to_string(),
            Self::Percent(p) => format!("{p}%"),
        }
    }

    pub fn effective_percent(self) -> u16 {
        match self {
            Self::FitWidth | Self::FitPage => 100,
            Self::Percent(p) => p.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT),
        }
    }

    pub fn fragment_param(self) -> String {
        match self {
            Self::FitWidth => "page-width".to_string(),
            Self::FitPage => "page-fit".to_string(),
            Self::Percent(p) => p.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT).to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfPreviewAction {
    PageChanged(usize),
    ZoomChanged(PdfZoomMode),
    SearchUpdated { query: String, match_count: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfClickTarget {
    PrevPage,
    PageInput,
    NextPage,
    ZoomOut,
    ZoomFitWidth,
    ZoomFitPage,
    ZoomIn,
    ToggleSearch,
    SearchInput,
    SearchPrev,
    SearchNext,
    Content,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PdfInputFocus {
    None,
    Page,
    Search,
}

/// Extract document metadata from PDF bytes without panicking on truncated/garbage inputs.
pub fn extract_pdf_metadata(bytes: &[u8]) -> PdfMetadata {
    let mut meta = PdfMetadata {
        file_size_bytes: bytes.len() as u64,
        ..Default::default()
    };
    if bytes.is_empty() {
        meta.warnings.push("PDF file is empty".to_string());
        return meta;
    }

    // Per PDF spec §7.5.2, `%PDF-x.y` must appear within the first 1024 bytes.
    let header_window = &bytes[..bytes.len().min(1024)];
    if let Some(pos) = find_subslice(header_window, b"%PDF-") {
        meta.is_valid_header = true;
        let ver_start = pos + 5;
        let ver_end = header_window[ver_start..]
            .iter()
            .position(|b| !b.is_ascii_digit() && *b != b'.')
            .map(|rel| ver_start + rel)
            .unwrap_or(header_window.len());
        let ver = String::from_utf8_lossy(&header_window[ver_start..ver_end.min(ver_start + 8)])
            .trim()
            .to_string();
        if !ver.is_empty() {
            meta.version = Some(ver);
        }
    } else {
        meta.warnings
            .push("Missing %PDF- header within first 1024 bytes".to_string());
        return meta;
    }

    let tail_start = bytes.len().saturating_sub(2048);
    meta.has_eof_marker = find_subslice(&bytes[tail_start..], b"%%EOF").is_some();
    if !meta.has_eof_marker {
        meta.warnings
            .push("Missing %%EOF trailer marker (file may be truncated)".to_string());
    }

    let scan = &bytes[..bytes.len().min(MAX_SCAN_BYTES)];
    if bytes.len() > MAX_SCAN_BYTES {
        meta.warnings
            .push("Large PDF truncated during quick metadata scan".to_string());
    }

    meta.is_encrypted = find_pdf_name(scan, b"/Encrypt").is_some();
    meta.page_count = extract_pdf_page_count(scan);
    meta.title = extract_info_string(scan, b"/Title");
    meta.author = extract_info_string(scan, b"/Author");
    meta.subject = extract_info_string(scan, b"/Subject");
    meta.creator = extract_info_string(scan, b"/Creator");

    meta
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn is_pdf_delimiter_or_ws(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn find_pdf_name(haystack: &[u8], name: &[u8]) -> Option<usize> {
    let mut from = 0usize;
    while from + name.len() <= haystack.len() {
        let rel = find_subslice(&haystack[from..], name)?;
        let pos = from + rel;
        let after = pos + name.len();
        let boundary_ok = after >= haystack.len() || is_pdf_delimiter_or_ws(haystack[after]);
        if boundary_ok {
            return Some(pos);
        }
        from = pos + 1;
    }
    None
}

fn skip_pdf_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
        } else {
            break;
        }
    }
    i
}

fn extract_pdf_page_count(scan: &[u8]) -> usize {
    // 1. Prefer the highest `/Count N` inside a `/Type /Pages` dictionary.
    let mut max_pages_tree_count: Option<usize> = None;
    let mut pos = 0usize;
    while pos < scan.len() {
        let Some(rel) = find_pdf_name(&scan[pos..], b"/Pages") else {
            break;
        };
        let found = pos + rel;
        // Inspect surrounding dictionary window (bounded safely).
        let win_start = found.saturating_sub(256);
        let win_end = (found + 512).min(scan.len());
        let window = &scan[win_start..win_end];
        if find_pdf_name(window, b"/Type").is_some() {
            if let Some(c_rel) = find_pdf_name(window, b"/Count") {
                let mut i = skip_pdf_ws(window, c_rel + b"/Count".len());
                let num_start = i;
                while i < window.len() && window[i].is_ascii_digit() {
                    i += 1;
                }
                if i > num_start {
                    if let Ok(s) = std::str::from_utf8(&window[num_start..i]) {
                        if let Ok(n) = s.parse::<usize>() {
                            if n > 0 && n <= MAX_PAGE_COUNT_SANITY {
                                max_pages_tree_count =
                                    Some(max_pages_tree_count.map_or(n, |prev| prev.max(n)));
                            }
                        }
                    }
                }
            }
        }
        pos = found + b"/Pages".len();
    }
    if let Some(count) = max_pages_tree_count {
        return count;
    }

    // 2. Fallback: count leaf `/Type /Page` entries (excluding `/Type /Pages`).
    let mut leaf_pages = 0usize;
    let mut p = 0usize;
    while p < scan.len() {
        let Some(rel) = find_pdf_name(&scan[p..], b"/Type") else {
            break;
        };
        let t_pos = p + rel;
        let next = skip_pdf_ws(scan, t_pos + b"/Type".len());
        if scan.get(next..next + 5) == Some(b"/Page") {
            let after_page = next + 5;
            if after_page >= scan.len() || is_pdf_delimiter_or_ws(scan[after_page]) {
                leaf_pages = leaf_pages.saturating_add(1);
                if leaf_pages >= MAX_PAGE_COUNT_SANITY {
                    break;
                }
            }
        }
        p = t_pos + b"/Type".len();
    }
    leaf_pages
}

fn extract_info_string(scan: &[u8], key: &[u8]) -> Option<String> {
    let mut pos = 0usize;
    while pos < scan.len() {
        let rel = find_pdf_name(&scan[pos..], key)?;
        let found = pos + rel;
        let val_start = skip_pdf_ws(scan, found + key.len());
        if val_start >= scan.len() {
            return None;
        }
        match scan[val_start] {
            b'(' => {
                if let Some((decoded, _)) = parse_pdf_literal_string(scan, val_start) {
                    let trimmed = decoded.trim().to_string();
                    if !trimmed.is_empty() {
                        return Some(trimmed);
                    }
                }
            }
            b'<' if scan.get(val_start + 1) != Some(&b'<') => {
                if let Some((decoded, _)) = parse_pdf_hex_string(scan, val_start) {
                    let trimmed = decoded.trim().to_string();
                    if !trimmed.is_empty() {
                        return Some(trimmed);
                    }
                }
            }
            _ => {}
        }
        pos = found + key.len();
    }
    None
}

fn parse_pdf_literal_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    if bytes.get(start) != Some(&b'(') {
        return None;
    }
    let mut i = start + 1;
    let mut depth = 1usize;
    let mut raw = Vec::new();
    const MAX_STR_LEN: usize = 4096;

    while i < bytes.len() && raw.len() < MAX_STR_LEN {
        let b = bytes[i];
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'n' => {
                    raw.push(b'\n');
                    i += 1;
                }
                b'r' => {
                    raw.push(b'\r');
                    i += 1;
                }
                b't' => {
                    raw.push(b'\t');
                    i += 1;
                }
                b'b' => {
                    raw.push(0x08);
                    i += 1;
                }
                b'f' => {
                    raw.push(0x0c);
                    i += 1;
                }
                b'(' | b')' | b'\\' => {
                    raw.push(bytes[i]);
                    i += 1;
                }
                b'\r' => {
                    i += 1;
                    if bytes.get(i) == Some(&b'\n') {
                        i += 1;
                    }
                }
                b'\n' => {
                    i += 1;
                }
                d @ b'0'..=b'7' => {
                    let mut val = u16::from(d - b'0');
                    i += 1;
                    for _ in 0..2 {
                        if let Some(&nd @ b'0'..=b'7') = bytes.get(i) {
                            val = val * 8 + u16::from(nd - b'0');
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    raw.push((val & 0xff) as u8);
                }
                other => {
                    raw.push(other);
                    i += 1;
                }
            }
        } else if b == b'(' {
            depth += 1;
            raw.push(b);
            i += 1;
        } else if b == b')' {
            depth -= 1;
            i += 1;
            if depth == 0 {
                return Some((decode_pdf_text_bytes(&raw), i));
            }
            raw.push(b);
        } else {
            raw.push(b);
            i += 1;
        }
    }
    None
}

fn parse_pdf_hex_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut i = start + 1;
    let mut nibbles = Vec::new();
    const MAX_HEX_NIBBLES: usize = 8192;
    while i < bytes.len() && nibbles.len() < MAX_HEX_NIBBLES {
        let b = bytes[i];
        i += 1;
        if b == b'>' {
            if !nibbles.len().is_multiple_of(2) {
                nibbles.push(0);
            }
            let raw: Vec<u8> = nibbles
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| (c[0] << 4) | c[1])
                .collect();
            return Some((decode_pdf_text_bytes(&raw), i));
        }
        if b.is_ascii_whitespace() {
            continue;
        }
        let d = (b as char).to_digit(16)? as u8;
        nibbles.push(d);
    }
    None
}

fn decode_pdf_text_bytes(raw: &[u8]) -> String {
    // UTF-16BE with BOM (0xFE 0xFF)
    if raw.len() >= 2 && raw[0] == 0xfe && raw[1] == 0xff {
        let units: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    // UTF-8 with BOM
    if raw.len() >= 3 && raw[0] == 0xef && raw[1] == 0xbb && raw[2] == 0xbf {
        return String::from_utf8_lossy(&raw[3..]).into_owned();
    }
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        // PDFDocEncoding / ISO-8859-1 safe byte-to-char fallback
        Err(_) => raw.iter().map(|&b| char::from(b)).collect(),
    }
}

/// Search uncompressed PDF literal text strings (`(...)`) case-insensitively.
/// Safely bounded so malformed/compressed PDFs never panic or stall.
pub fn search_pdf_text(bytes: &[u8], query: &str, page_count: usize) -> Vec<PdfSearchMatch> {
    let q_trimmed = query.trim();
    if q_trimmed.is_empty() || bytes.is_empty() {
        return Vec::new();
    }
    let q_lower = q_trimmed.to_lowercase();
    let scan = &bytes[..bytes.len().min(MAX_SCAN_BYTES)];
    let total_pages = page_count.max(1);
    let mut matches = Vec::new();
    let mut i = 0usize;
    const MAX_MATCHES: usize = 500;

    while i < scan.len() && matches.len() < MAX_MATCHES {
        if scan[i] == b'(' {
            if let Some((text, next_i)) = parse_pdf_literal_string(scan, i) {
                let text_lower = text.to_lowercase();
                if text_lower.contains(&q_lower) {
                    let est_page = if scan.len() <= 1 {
                        1
                    } else {
                        ((i * total_pages) / scan.len()).saturating_add(1).min(total_pages)
                    };
                    let snippet: String = text.trim().chars().take(120).collect();
                    matches.push(PdfSearchMatch {
                        page: est_page,
                        snippet,
                        byte_offset: i,
                    });
                }
                i = next_i;
                continue;
            }
        }
        i += 1;
    }
    matches
}

/// Built-in read-only PDF preview binary editor view backed by [`WebviewEditorView`].
pub struct PdfPreviewView {
    pub id: String,
    pub uri: String,
    pub path: Option<PathBuf>,
    pub title: String,
    pub resource_uri: Option<String>,
    pub metadata: PdfMetadata,
    pub current_page: usize,
    pub zoom: PdfZoomMode,
    pub search_open: bool,
    pub search_input: TextInput,
    pub search_matches: Vec<PdfSearchMatch>,
    pub active_match_index: Option<usize>,
    pub page_input: TextInput,
    script_nonce: String,
    pub webview: WebviewEditorView,
    pub last_action: Option<PdfPreviewAction>,
    pub hit_targets: RwLock<Vec<(Rect, PdfClickTarget)>>,
    raw_bytes: Vec<u8>,
    focus: PdfInputFocus,
}

impl PdfPreviewView {
    /// Create a read-only PDF preview from an on-disk path (or URI) and raw PDF bytes.
    ///
    /// Scopes `local_resource_roots` strictly to the PDF's parent directory so
    /// `rustcode-webview://` streams only sibling assets with `Content-Type: application/pdf`.
    pub fn from_bytes(
        id: impl Into<String>,
        uri: impl Into<String>,
        path: Option<PathBuf>,
        bytes: Vec<u8>,
        ext_host_manager: Option<ExtHostWebviewManager>,
    ) -> Self {
        let id = id.into();
        let uri = uri.into();
        let metadata = extract_pdf_metadata(&bytes);
        let file_label = path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| {
                uri.rsplit(['/', '\\'])
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Document.pdf")
                    .to_string()
            });
        let title = metadata
            .title
            .as_ref()
            .filter(|t| !t.is_empty())
            .cloned()
            .unwrap_or(file_label);

        let local_roots: Vec<PathBuf> = path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| vec![p.to_path_buf()])
            .unwrap_or_default();
        let resource_uri = path.as_ref().and_then(|p| {
            path_to_webview_uri(&p.to_string_lossy(), &local_roots).ok()
        });

        let mut webview = WebviewEditorView::new(
            &id,
            PDF_PREVIEW_VIEW_TYPE,
            &title,
            "",
            WebviewOptions {
                enable_scripts: true,
                local_resource_roots: local_roots,
            },
            ext_host_manager,
        );
        let script_nonce = uuid::Uuid::new_v4().simple().to_string();
        webview.set_csp_options(CspPolicyOptions {
            enable_scripts: true,
            script_nonce: Some(script_nonce.clone()),
            allow_frame_origins: vec!["rustcode-webview:".to_string()],
            allow_object_origins: vec!["rustcode-webview:".to_string()],
            allow_connect_origins: vec!["rustcode-webview:".to_string()],
        });
        webview.set_retain_context_when_hidden(true);

        let mut view = Self {
            id,
            uri,
            path,
            title,
            resource_uri,
            metadata,
            current_page: 1,
            zoom: PdfZoomMode::FitWidth,
            search_open: false,
            search_input: TextInput::new(""),
            search_matches: Vec::new(),
            active_match_index: None,
            page_input: TextInput::new("1"),
            script_nonce,
            webview,
            last_action: None,
            hit_targets: RwLock::new(Vec::new()),
            raw_bytes: bytes,
            focus: PdfInputFocus::None,
        };
        view.refresh_webview_html();
        view
    }

    /// Open a PDF file from disk in read-only mode.
    pub fn from_file(
        id: impl Into<String>,
        path: &Path,
        ext_host_manager: Option<ExtHostWebviewManager>,
    ) -> Result<Self, String> {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("Failed to read PDF '{}': {e}", path.display()))?;
        let uri = rustcode_platform::path_to_file_uri(path);
        Ok(Self::from_bytes(
            id,
            uri,
            Some(path.to_path_buf()),
            bytes,
            ext_host_manager,
        ))
    }

    /// PDF preview is always a read-only binary editor.
    pub fn is_read_only(&self) -> bool {
        true
    }

    pub fn page_count(&self) -> usize {
        self.metadata.page_count
    }

    pub fn take_last_action(&mut self) -> Option<PdfPreviewAction> {
        self.last_action.take()
    }

    pub fn go_to_page(&mut self, page: usize) {
        let max_page = self.metadata.page_count.max(1);
        let clamped = page.clamp(1, max_page);
        if clamped != self.current_page {
            self.current_page = clamped;
            self.page_input.set_text(clamped.to_string());
            self.notify_viewer_state();
            self.last_action = Some(PdfPreviewAction::PageChanged(clamped));
        } else {
            self.page_input.set_text(clamped.to_string());
        }
    }

    pub fn next_page(&mut self) {
        self.go_to_page(self.current_page.saturating_add(1));
    }

    pub fn prev_page(&mut self) {
        self.go_to_page(self.current_page.saturating_sub(1).max(1));
    }

    pub fn set_zoom(&mut self, mode: PdfZoomMode) {
        let normalized = match mode {
            PdfZoomMode::Percent(p) => {
                PdfZoomMode::Percent(p.clamp(MIN_ZOOM_PERCENT, MAX_ZOOM_PERCENT))
            }
            other => other,
        };
        self.zoom = normalized;
        self.notify_viewer_state();
        self.last_action = Some(PdfPreviewAction::ZoomChanged(normalized));
    }

    pub fn zoom_in(&mut self) {
        let cur = self.zoom.effective_percent();
        let next = cur.saturating_add(25).min(MAX_ZOOM_PERCENT);
        self.set_zoom(PdfZoomMode::Percent(next));
    }

    pub fn zoom_out(&mut self) {
        let cur = self.zoom.effective_percent();
        let next = cur.saturating_sub(25).max(MIN_ZOOM_PERCENT);
        self.set_zoom(PdfZoomMode::Percent(next));
    }

    pub fn toggle_search(&mut self) {
        self.search_open = !self.search_open;
        if self.search_open {
            self.focus = PdfInputFocus::Search;
            self.search_input.state.select_all(&self.search_input.text);
        } else if self.focus == PdfInputFocus::Search {
            self.focus = PdfInputFocus::None;
        }
    }

    pub fn set_search_query(&mut self, query: &str) {
        self.search_input.set_text(query);
        self.run_search();
    }

    pub fn run_search(&mut self) {
        let q = self.search_input.text.clone();
        self.search_matches = search_pdf_text(&self.raw_bytes, &q, self.metadata.page_count);
        self.active_match_index = if self.search_matches.is_empty() {
            None
        } else {
            let page = self.search_matches[0].page;
            self.go_to_page(page);
            Some(0)
        };
        let _ = self.webview.post_message_from_host(json!({
            "type": "pdf.search",
            "query": q,
            "matchCount": self.search_matches.len(),
        }));
        self.last_action = Some(PdfPreviewAction::SearchUpdated {
            query: self.search_input.text.clone(),
            match_count: self.search_matches.len(),
        });
    }

    pub fn next_search_match(&mut self) {
        if self.search_matches.is_empty() {
            return;
        }
        let next = match self.active_match_index {
            Some(i) => (i + 1) % self.search_matches.len(),
            None => 0,
        };
        self.active_match_index = Some(next);
        let page = self.search_matches[next].page;
        self.go_to_page(page);
    }

    pub fn prev_search_match(&mut self) {
        if self.search_matches.is_empty() {
            return;
        }
        let prev = match self.active_match_index {
            Some(0) | None => self.search_matches.len() - 1,
            Some(i) => i - 1,
        };
        self.active_match_index = Some(prev);
        let page = self.search_matches[prev].page;
        self.go_to_page(page);
    }

    pub fn apply_theme(&mut self, theme: &ColorTheme, font: &FontMetrics) {
        self.webview.apply_theme(theme, font);
    }

    pub fn poll_messages(&mut self) {
        let msgs = self.webview.drain_messages_to_host();
        for msg in msgs {
            if let Some("pdf.pageChanged") = msg.get("type").and_then(Value::as_str) {
                if let Some(p) = msg.get("page").and_then(Value::as_u64) {
                    self.go_to_page(p as usize);
                }
            }
        }
    }

    fn notify_viewer_state(&mut self) {
        let _ = self.webview.post_message_from_host(json!({
            "type": "pdf.setView",
            "page": self.current_page,
            "zoom": self.zoom.fragment_param(),
        }));
        self.refresh_webview_html();
    }

    pub fn build_viewer_html(&self) -> String {
        let safe_title = escape_html_attr(&self.title);
        let version = self
            .metadata
            .version
            .as_deref()
            .unwrap_or("unknown");
        let pages_label = if self.metadata.page_count == 0 {
            "unknown".to_string()
        } else {
            self.metadata.page_count.to_string()
        };
        let zoom_param = self.zoom.fragment_param();

        let body_markup = if !self.metadata.is_valid_header {
            format!(
                "<div class=\"notice\"><h2>Invalid or corrupted PDF</h2><p>{}</p></div>",
                escape_html_attr(&self.metadata.warnings.join("; "))
            )
        } else if let Some(ref res_uri) = self.resource_uri {
            let src = format!("{res_uri}#page={}&zoom={zoom_param}", self.current_page);
            let safe_src = escape_html_attr(&src);
            format!(
                "<object id=\"pdf-object\" data=\"{safe_src}\" type=\"application/pdf\" width=\"100%\" height=\"100%\">\
                 <iframe id=\"pdf-frame\" src=\"{safe_src}\" title=\"{safe_title}\"></iframe>\
                 </object>"
            )
        } else {
            format!(
                "<div class=\"notice\"><h2>{safe_title}</h2>\
                 <p>PDF v{version} &bull; {pages_label} page(s) &bull; {} bytes (read-only)</p></div>",
                self.metadata.file_size_bytes
            )
        };

        format!(
            r#"<!DOCTYPE html>
<html>
<head><meta charset="UTF-8"><title>{safe_title}</title>
<style>
html,body{{margin:0;padding:0;width:100%;height:100%;overflow:hidden;font-family:var(--vscode-font-family);}}
object,iframe{{width:100%;height:100%;border:none;display:block;}}
.notice{{padding:28px;color:var(--vscode-editor-foreground);}}
</style></head>
<body>
{body_markup}
<script nonce="{nonce}">
(function(){{
  var baseSrc = {base_src_json};
  window.addEventListener('message', function(ev) {{
    var msg = ev.data || {{}};
    if (msg.type === 'pdf.setView' && baseSrc) {{
      var next = baseSrc + '#page=' + (msg.page || 1) + '&zoom=' + encodeURIComponent(msg.zoom || 'page-width');
      var obj = document.getElementById('pdf-object');
      if (obj) obj.setAttribute('data', next);
      var frm = document.getElementById('pdf-frame');
      if (frm) frm.setAttribute('src', next);
    }}
  }});
}})();
</script>
</body>
</html>"#,
            nonce = self.script_nonce,
            base_src_json = serde_json::to_string(&self.resource_uri)
                .unwrap_or_else(|_| "null".to_string())
                .replace("</", "<\\/"),
        )
    }

    fn refresh_webview_html(&mut self) {
        let html = self.build_viewer_html();
        self.webview.set_html(&html);
    }

    pub fn content_bounds(&self, bounds: Rect) -> Rect {
        let header_h = TOOLBAR_HEIGHT + if self.search_open { SEARCH_BAR_HEIGHT } else { 0.0 };
        let used = header_h.min(bounds.height().max(0.0));
        Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y() + used,
            bounds.width().max(0.0),
            (bounds.height() - used).max(0.0),
        )
    }
}

impl View for PdfPreviewView {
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

        // Main PDF controls toolbar
        let toolbar_h = TOOLBAR_HEIGHT.min(bounds.height());
        let toolbar_rect =
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), toolbar_h);
        scene.push_finite_quad(
            Quad::new(toolbar_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let by = bounds.min_y() + 6.0;
        let bh = (toolbar_h - 12.0).max(18.0);
        let mut x = bounds.min_x() + 8.0;

        let draw_btn = |scene: &mut Scene,
                        targets: &mut Vec<(Rect, PdfClickTarget)>,
                        x: &mut f32,
                        label: &str,
                        tgt: PdfClickTarget,
                        active: bool| {
            let w = (font.text_width(label) + 12.0).max(26.0);
            if *x + w > bounds.max_x() - 6.0 {
                return;
            }
            let r = Rect::from_xywh(*x, by, w, bh);
            scene.push_finite_quad(
                Quad::new(r)
                    .with_background(if active {
                        theme.command_palette_selected_bg
                    } else {
                        theme.tab_inactive_bg
                    })
                    .with_border(theme.panel_border, 1.0)
                    .with_corner_radius(3.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    label.to_string(),
                    Point::new(*x + 6.0, by + (bh - font.line_height) / 2.0),
                    r,
                    theme.editor_foreground,
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
            targets.push((r, tgt));
            *x += w + 4.0;
        };

        draw_btn(scene, &mut targets, &mut x, "<", PdfClickTarget::PrevPage, false);

        // Jump-to-page numeric input
        let page_w = 42.0f32;
        if x + page_w <= bounds.max_x() - 6.0 {
            let pr = Rect::from_xywh(x, by, page_w, bh);
            scene.push_finite_quad(
                Quad::new(pr)
                    .with_background(theme.editor_background)
                    .with_border(
                        if self.focus == PdfInputFocus::Page {
                            theme.activity_bar_active_border
                        } else {
                            theme.panel_border
                        },
                        1.0,
                    )
                    .with_corner_radius(3.0),
            );
            let inner = Rect::from_xywh(pr.min_x() + 4.0, pr.min_y(), pr.width() - 8.0, pr.height());
            let style = TextInputRenderStyle {
                placeholder: "1",
                font_size: font.font_size * 0.85,
                text_color: theme.editor_foreground,
                placeholder_color: theme.editor_line_number,
                selection_bg: theme.command_palette_selected_bg,
                selection_fg: theme.editor_foreground,
                caret_color: theme.editor_cursor,
                focused: self.focus == PdfInputFocus::Page,
                caret_visible: self.focus == PdfInputFocus::Page,
            };
            self.page_input
                .state
                .render(&self.page_input.text, inner, font, &style, scene);
            targets.push((pr, PdfClickTarget::PageInput));
            x += page_w + 4.0;
        }

        let total_label = format!("/ {}", self.metadata.page_count.max(1));
        let total_w = font.text_width(&total_label) + 4.0;
        if x + total_w <= bounds.max_x() - 6.0 {
            scene.push_finite_text(
                GlyphRun::new(
                    total_label,
                    Point::new(x, by + (bh - font.line_height) / 2.0),
                    Rect::from_xywh(x, by, total_w, bh),
                    theme.editor_line_number,
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
            x += total_w + 4.0;
        }

        draw_btn(scene, &mut targets, &mut x, ">", PdfClickTarget::NextPage, false);
        x += 8.0;
        draw_btn(scene, &mut targets, &mut x, "-", PdfClickTarget::ZoomOut, false);
        let zoom_lbl = self.zoom.label();
        let zw = (font.text_width(&zoom_lbl) + 8.0).max(46.0);
        if x + zw <= bounds.max_x() - 6.0 {
            scene.push_finite_text(
                GlyphRun::new(
                    zoom_lbl,
                    Point::new(x + 4.0, by + (bh - font.line_height) / 2.0),
                    Rect::from_xywh(x, by, zw, bh),
                    theme.editor_foreground,
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
            x += zw + 4.0;
        }
        draw_btn(scene, &mut targets, &mut x, "+", PdfClickTarget::ZoomIn, false);
        draw_btn(
            scene,
            &mut targets,
            &mut x,
            "Fit Width",
            PdfClickTarget::ZoomFitWidth,
            self.zoom == PdfZoomMode::FitWidth,
        );
        draw_btn(
            scene,
            &mut targets,
            &mut x,
            "Fit Page",
            PdfClickTarget::ZoomFitPage,
            self.zoom == PdfZoomMode::FitPage,
        );
        draw_btn(
            scene,
            &mut targets,
            &mut x,
            "Find",
            PdfClickTarget::ToggleSearch,
            self.search_open,
        );

        // Optional search bar
        if self.search_open && bounds.height() > toolbar_h {
            let sy = bounds.min_y() + toolbar_h;
            let sh = SEARCH_BAR_HEIGHT.min(bounds.height() - toolbar_h);
            let srect = Rect::from_xywh(bounds.min_x(), sy, bounds.width(), sh);
            scene.push_finite_quad(
                Quad::new(srect)
                    .with_background(theme.panel_bg)
                    .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
            );
            let input_w = (bounds.width() - 180.0).clamp(80.0, 320.0);
            let ir = Rect::from_xywh(bounds.min_x() + 10.0, sy + 4.0, input_w, (sh - 8.0).max(16.0));
            scene.push_finite_quad(
                Quad::new(ir)
                    .with_background(theme.editor_background)
                    .with_border(
                        if self.focus == PdfInputFocus::Search {
                            theme.activity_bar_active_border
                        } else {
                            theme.panel_border
                        },
                        1.0,
                    )
                    .with_corner_radius(3.0),
            );
            let inner = Rect::from_xywh(ir.min_x() + 6.0, ir.min_y(), (ir.width() - 12.0).max(4.0), ir.height());
            let style = TextInputRenderStyle {
                placeholder: "Find in PDF...",
                font_size: font.font_size * 0.85,
                text_color: theme.editor_foreground,
                placeholder_color: theme.editor_line_number,
                selection_bg: theme.command_palette_selected_bg,
                selection_fg: theme.editor_foreground,
                caret_color: theme.editor_cursor,
                focused: self.focus == PdfInputFocus::Search,
                caret_visible: self.focus == PdfInputFocus::Search,
            };
            self.search_input
                .state
                .render(&self.search_input.text, inner, font, &style, scene);
            targets.push((ir, PdfClickTarget::SearchInput));

            let count_lbl = match (self.active_match_index, self.search_matches.len()) {
                (Some(idx), total) if total > 0 => format!("{} / {}", idx + 1, total),
                _ => "0 results".to_string(),
            };
            let cx = ir.max_x() + 8.0;
            scene.push_finite_text(
                GlyphRun::new(
                    count_lbl,
                    Point::new(cx, sy + (sh - font.line_height) / 2.0),
                    Rect::from_xywh(cx, sy, 76.0, sh),
                    theme.editor_line_number,
                    font.font_size * 0.8,
                )
                .with_font_metrics(font),
            );
            let prev_r = Rect::from_xywh(cx + 80.0, sy + 4.0, 26.0, (sh - 8.0).max(16.0));
            let next_r = Rect::from_xywh(cx + 110.0, sy + 4.0, 26.0, (sh - 8.0).max(16.0));
            for (r, lbl, tgt) in [
                (prev_r, "^", PdfClickTarget::SearchPrev),
                (next_r, "v", PdfClickTarget::SearchNext),
            ] {
                if r.max_x() <= bounds.max_x() {
                    scene.push_finite_quad(
                        Quad::new(r)
                            .with_background(theme.tab_inactive_bg)
                            .with_border(theme.panel_border, 1.0)
                            .with_corner_radius(2.0),
                    );
                    scene.push_finite_text(
                        GlyphRun::new(
                            lbl.to_string(),
                            Point::new(r.min_x() + 8.0, r.min_y() + 2.0),
                            r,
                            theme.editor_foreground,
                            font.font_size * 0.8,
                        )
                        .with_font_metrics(font),
                    );
                    targets.push((r, tgt));
                }
            }
        }

        // Content surface (hardened Webview + read-only metadata summary fallback)
        let content_rect = self.content_bounds(bounds);
        if content_rect.is_finite_positive() {
            targets.push((content_rect, PdfClickTarget::Content));
            self.webview.render(content_rect, theme, font, scene);

            let meta_line = format!(
                "{} | Page {}/{} | {} | {} bytes | Read-only",
                self.title,
                self.current_page,
                self.metadata.page_count.max(1),
                self.zoom.label(),
                self.metadata.file_size_bytes
            );
            scene.push_finite_text(
                GlyphRun::new(
                    meta_line,
                    Point::new(content_rect.min_x() + 16.0, content_rect.min_y() + 12.0),
                    Rect::from_xywh(
                        content_rect.min_x() + 16.0,
                        content_rect.min_y() + 12.0,
                        (content_rect.width() - 32.0).max(10.0),
                        font.line_height,
                    ),
                    theme.editor_line_number,
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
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
                    self.focus = PdfInputFocus::None;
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
                    Some(PdfClickTarget::PrevPage) => {
                        self.focus = PdfInputFocus::None;
                        self.prev_page();
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::NextPage) => {
                        self.focus = PdfInputFocus::None;
                        self.next_page();
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::PageInput) => {
                        self.focus = PdfInputFocus::Page;
                        self.page_input.state.select_all(&self.page_input.text);
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::ZoomOut) => {
                        self.zoom_out();
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::ZoomIn) => {
                        self.zoom_in();
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::ZoomFitWidth) => {
                        self.set_zoom(PdfZoomMode::FitWidth);
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::ZoomFitPage) => {
                        self.set_zoom(PdfZoomMode::FitPage);
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::ToggleSearch) => {
                        self.toggle_search();
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::SearchInput) => {
                        self.focus = PdfInputFocus::Search;
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::SearchPrev) => {
                        self.prev_search_match();
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::SearchNext) => {
                        self.next_search_match();
                        EventResult::Consumed
                    }
                    Some(PdfClickTarget::Content) => {
                        self.focus = PdfInputFocus::None;
                        let content = self.content_bounds(bounds);
                        self.webview.handle_event(event, content)
                    }
                    None => EventResult::Ignored,
                }
            }
            InputEvent::KeyDown(key) => {
                // Ctrl+F toggles PDF search bar
                if (key.modifiers.ctrl || key.modifiers.meta)
                    && matches!(key.key, KeyCode::Char('f') | KeyCode::Char('F'))
                {
                    if !self.search_open {
                        self.toggle_search();
                    } else {
                        self.focus = PdfInputFocus::Search;
                        self.search_input.state.select_all(&self.search_input.text);
                    }
                    return EventResult::Consumed;
                }
                match self.focus {
                    PdfInputFocus::Page => match key.key {
                        KeyCode::Enter => {
                            if let Ok(p) = self.page_input.text.trim().parse::<usize>() {
                                self.go_to_page(p);
                            } else {
                                self.page_input.set_text(self.current_page.to_string());
                            }
                            self.focus = PdfInputFocus::None;
                            EventResult::Consumed
                        }
                        KeyCode::Escape => {
                            self.page_input.set_text(self.current_page.to_string());
                            self.focus = PdfInputFocus::None;
                            EventResult::Consumed
                        }
                        _ => {
                            let o = self.page_input.state.handle_key_down(
                                &mut self.page_input.text,
                                key,
                                None,
                            );
                            if o.consumed {
                                EventResult::Consumed
                            } else {
                                EventResult::Ignored
                            }
                        }
                    },
                    PdfInputFocus::Search => match key.key {
                        KeyCode::Enter => {
                            if key.modifiers.shift {
                                self.prev_search_match();
                            } else if !self.search_matches.is_empty() {
                                self.next_search_match();
                            } else {
                                self.run_search();
                            }
                            EventResult::Consumed
                        }
                        KeyCode::Escape => {
                            self.search_open = false;
                            self.focus = PdfInputFocus::None;
                            EventResult::Consumed
                        }
                        _ => {
                            let o = self.search_input.state.handle_key_down(
                                &mut self.search_input.text,
                                key,
                                None,
                            );
                            if o.changed {
                                self.run_search();
                            }
                            if o.consumed {
                                EventResult::Consumed
                            } else {
                                EventResult::Ignored
                            }
                        }
                    },
                    PdfInputFocus::None => match key.key {
                        KeyCode::PageDown | KeyCode::ArrowRight => {
                            self.next_page();
                            EventResult::Consumed
                        }
                        KeyCode::PageUp | KeyCode::ArrowLeft => {
                            self.prev_page();
                            EventResult::Consumed
                        }
                        _ => EventResult::Ignored,
                    },
                }
            }
            InputEvent::ScrollWheel(_) => {
                let content = self.content_bounds(bounds);
                self.webview.handle_event(event, content)
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pdf_bytes() -> Vec<u8> {
        b"%PDF-1.7\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R >> stream\nBT (Hello RustCode PDF) Tj ET\nendstream endobj\n\
4 0 obj << /Type /Page /Parent 2 0 R >> stream\nBT (Second page rustcode search hit) Tj ET\nendstream endobj\n\
5 0 obj << /Type /Page /Parent 2 0 R >> endobj\n\
6 0 obj << /Title (Architecture \\(v2\\)) /Author <FEFF004100640061> >> endobj\n\
trailer << /Root 1 0 R /Info 6 0 R >>\n%%EOF\n"
            .to_vec()
    }

    #[test]
    fn test_pdf_metadata_extraction_valid_and_malformed_no_panic() {
        let meta = extract_pdf_metadata(&sample_pdf_bytes());
        assert!(meta.is_valid_header);
        assert_eq!(meta.version.as_deref(), Some("1.7"));
        assert_eq!(meta.page_count, 3);
        assert_eq!(meta.title.as_deref(), Some("Architecture (v2)"));
        assert_eq!(meta.author.as_deref(), Some("Ada"));
        assert!(meta.has_eof_marker);
        assert!(!meta.is_encrypted);

        // Malformed / truncated / garbage PDFs must never panic.
        for bad in [
            b"".as_slice(),
            b"not a pdf at all",
            b"%PDF-",
            b"%PDF-2.0\n<< /Type /Pages /Count 999999999999999999999999 >>",
            b"%PDF-1.4\n<< /Title (unterminated \\",
            b"%PDF-1.4\n<< /Title <ZZZZ> /Encrypt 1 0 R >>",
            &[0x25, 0x50, 0x44, 0x46, 0x2d, 0xff, 0xfe, 0x28, 0x80, 0x29],
        ] {
            let _ = extract_pdf_metadata(bad);
            let _ = search_pdf_text(bad, "test", 1);
        }
    }

    #[test]
    fn test_pdf_preview_navigation_zoom_search_and_custom_protocol_mime() {
        let dir = std::env::temp_dir().join(format!("rustcode_pdf_prev_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("spec.pdf");
        std::fs::write(&pdf_path, sample_pdf_bytes()).unwrap();

        assert!(is_pdf_path("spec.PDF?v=1"));
        assert!(!is_pdf_path("readme.md"));

        let mut preview = PdfPreviewView::from_file("pdf_1", &pdf_path, None).unwrap();
        assert!(preview.is_read_only());
        assert_eq!(preview.page_count(), 3);
        assert_eq!(preview.current_page, 1);
        let res_uri = preview.resource_uri.clone().expect("expected webview uri");
        assert!(res_uri.starts_with("rustcode-webview://local"));

        // Verify custom protocol serves application/pdf
        let resp = super::super::build_custom_protocol_response(
            &res_uri,
            &preview.webview.options.local_resource_roots,
        );
        assert_eq!(resp.status, 200);
        assert_eq!(resp.content_type, "application/pdf");

        preview.next_page();
        assert_eq!(preview.current_page, 2);
        preview.go_to_page(99);
        assert_eq!(preview.current_page, 3);
        preview.prev_page();
        assert_eq!(preview.current_page, 2);

        preview.zoom_in();
        assert_eq!(preview.zoom, PdfZoomMode::Percent(125));
        preview.zoom_out();
        assert_eq!(preview.zoom, PdfZoomMode::Percent(100));
        preview.set_zoom(PdfZoomMode::FitPage);
        assert_eq!(preview.zoom.label(), "Fit Page");

        preview.set_search_query("rustcode");
        assert_eq!(preview.search_matches.len(), 2);
        preview.next_search_match();
        assert_eq!(preview.active_match_index, Some(1));

        let mut scene = Scene::new();
        preview.render(
            Rect::from_xywh(0.0, 0.0, 900.0, 600.0),
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut scene,
        );
        assert!(scene.contains_text("Architecture (v2)"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
