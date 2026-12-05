//! Rich MIME notebook output renderer registry, priority picker, GPU PNG/SVG decoder,
//! sanitized HTML output frame metadata, interactive collapsible JSON tree, and ANSI SGR
//! traceback/stream parser.

use super::{value_to_plain_text, CellOutput, NotebookCell, NotebookClickTarget};
use crate::webview::{
    normalize_and_enforce_csp, CspPolicyOptions, WebviewEditorView, WebviewElementKind,
};
use parking_lot::RwLock;
use rustcode_platform::render::{
    decode_png_bytes, measure_markdown, rasterize_svg, render_markdown, Edges, FontMetrics,
    GlyphRun, ImageData, ImageQuad, MarkdownRenderOptions, Point, Quad, Rect, Rgba, Scene,
    WorkbenchThemeStyles,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const MAX_IMAGE_RENDER_HEIGHT: f32 = 360.0;
const MAX_CACHED_IMAGES: usize = 64;
const MAX_JSON_TREE_ROWS: usize = 250;

// ---------------------------------------------------------------------------
// Pure-Rust Base64 Encoder & Decoder (RFC 4648, ignores ASCII whitespace)
// ---------------------------------------------------------------------------

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode raw bytes as standard RFC 4648 base64.
pub fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(B64_ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Decode standard or URL-safe base64, ignoring ASCII whitespace (`\n`, `\r`, `' '`, `\t`).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut cleaned = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        cleaned.push(b);
    }
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    while !cleaned.len().is_multiple_of(4) {
        cleaned.push(b'=');
    }
    let val_of = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' | b'-' => Ok(62),
            b'/' | b'_' => Ok(63),
            _ => Err(format!("Invalid base64 byte 0x{b:02x}")),
        }
    };
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    for (idx, chunk) in cleaned.as_chunks::<4>().0.iter().enumerate() {
        let is_last = (idx + 1) * 4 == cleaned.len();
        let a = val_of(chunk[0])?;
        let b = val_of(chunk[1])?;
        let pad_c = chunk[2] == b'=';
        let pad_d = chunk[3] == b'=';
        if (pad_c || pad_d) && !is_last {
            return Err("Unexpected base64 padding before end of input".to_string());
        }
        if pad_c && !pad_d {
            return Err("Invalid base64 padding sequence".to_string());
        }
        let c = if pad_c { 0 } else { val_of(chunk[2])? };
        let d = if pad_d { 0 } else { val_of(chunk[3])? };
        out.push((a << 2) | (b >> 4));
        if !pad_c {
            out.push((b << 4) | (c >> 2));
        }
        if !pad_d {
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Notebook Renderer API Registry & Priority Picker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotebookRendererDescriptor {
    pub id: String,
    pub display_name: String,
    pub mime_types: Vec<String>,
    pub priority: i32,
    pub is_builtin: bool,
}

#[derive(Debug, Clone)]
pub struct NotebookRendererRegistry {
    renderers: Vec<NotebookRendererDescriptor>,
    /// Per-output MIME override keyed by `(cell_id, output_index)`.
    preferred_output_mimes: HashMap<(String, usize), String>,
    /// Global MIME priority override (`mime -> renderer_id`).
    preferred_renderers: HashMap<String, String>,
}

impl Default for NotebookRendererRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl NotebookRendererRegistry {
    pub fn with_builtins() -> Self {
        let builtins = vec![
            NotebookRendererDescriptor {
                id: "rustcode.notebook.error".to_string(),
                display_name: "Error & ANSI Traceback".to_string(),
                mime_types: vec!["application/vnd.code.notebook.error".to_string()],
                priority: 100,
                is_builtin: true,
            },
            NotebookRendererDescriptor {
                id: "rustcode.notebook.png".to_string(),
                display_name: "PNG Image".to_string(),
                mime_types: vec!["image/png".to_string()],
                priority: 90,
                is_builtin: true,
            },
            NotebookRendererDescriptor {
                id: "rustcode.notebook.svg".to_string(),
                display_name: "SVG Vector Graphic".to_string(),
                mime_types: vec!["image/svg+xml".to_string()],
                priority: 85,
                is_builtin: true,
            },
            NotebookRendererDescriptor {
                id: "rustcode.notebook.html".to_string(),
                display_name: "HTML Output".to_string(),
                mime_types: vec!["text/html".to_string()],
                priority: 80,
                is_builtin: true,
            },
            NotebookRendererDescriptor {
                id: "rustcode.notebook.markdown".to_string(),
                display_name: "Markdown".to_string(),
                mime_types: vec!["text/markdown".to_string()],
                priority: 75,
                is_builtin: true,
            },
            NotebookRendererDescriptor {
                id: "rustcode.notebook.json".to_string(),
                display_name: "Collapsible JSON Tree".to_string(),
                mime_types: vec!["application/json".to_string()],
                priority: 70,
                is_builtin: true,
            },
            NotebookRendererDescriptor {
                id: "rustcode.notebook.stream".to_string(),
                display_name: "Stream Output".to_string(),
                mime_types: vec![
                    "application/vnd.code.notebook.stdout".to_string(),
                    "application/vnd.code.notebook.stderr".to_string(),
                ],
                priority: 60,
                is_builtin: true,
            },
            NotebookRendererDescriptor {
                id: "rustcode.notebook.plain".to_string(),
                display_name: "Plain Text".to_string(),
                mime_types: vec!["text/plain".to_string()],
                priority: 50,
                is_builtin: true,
            },
        ];
        Self {
            renderers: builtins,
            preferred_output_mimes: HashMap::new(),
            preferred_renderers: HashMap::new(),
        }
    }

    pub fn register(&mut self, descriptor: NotebookRendererDescriptor) {
        self.renderers.retain(|r| r.id != descriptor.id);
        self.renderers.push(descriptor);
    }

    pub fn unregister(&mut self, id: &str) -> bool {
        let before = self.renderers.len();
        self.renderers.retain(|r| r.id != id);
        self.renderers.len() != before
    }

    pub fn list(&self) -> &[NotebookRendererDescriptor] {
        &self.renderers
    }

    pub fn set_preferred_renderer(&mut self, mime: impl Into<String>, renderer_id: impl Into<String>) {
        self.preferred_renderers
            .insert(mime.into(), renderer_id.into());
    }

    pub fn renderers_for_mime(&self, mime: &str) -> Vec<&NotebookRendererDescriptor> {
        let pref = self.preferred_renderers.get(mime).map(String::as_str);
        let mut found: Vec<&NotebookRendererDescriptor> = self
            .renderers
            .iter()
            .filter(|r| {
                r.mime_types
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(mime) || m == "*/*")
            })
            .collect();
        found.sort_by(|a, b| {
            let ap = pref == Some(a.id.as_str());
            let bp = pref == Some(b.id.as_str());
            bp.cmp(&ap)
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.id.cmp(&b.id))
        });
        found
    }

    pub fn mime_priority(&self, mime: &str) -> i32 {
        self.renderers_for_mime(mime)
            .first()
            .map_or(0, |r| r.priority)
    }

    /// Return all MIME types present in `data`, sorted highest-priority first.
    pub fn available_mimes_sorted(&self, data: &HashMap<String, Value>) -> Vec<String> {
        let mut mimes: Vec<String> = data.keys().cloned().collect();
        mimes.sort_by(|a, b| {
            self.mime_priority(b)
                .cmp(&self.mime_priority(a))
                .then_with(|| a.cmp(b))
        });
        mimes
    }

    /// Select the active MIME type for a cell's output bundle (respecting per-output picker choice).
    pub fn pick_mime(
        &self,
        cell_id: &str,
        output_idx: usize,
        data: &HashMap<String, Value>,
    ) -> Option<String> {
        if let Some(chosen) = self
            .preferred_output_mimes
            .get(&(cell_id.to_string(), output_idx))
        {
            if data.contains_key(chosen) {
                return Some(chosen.clone());
            }
        }
        self.available_mimes_sorted(data).into_iter().next()
    }

    pub fn set_preferred_output_mime(
        &mut self,
        cell_id: impl Into<String>,
        output_idx: usize,
        mime: impl Into<String>,
    ) {
        self.preferred_output_mimes
            .insert((cell_id.into(), output_idx), mime.into());
    }

    /// Cycle the active MIME renderer for `(cell_id, output_idx)` to the next available MIME.
    pub fn cycle_output_mime(
        &mut self,
        cell_id: &str,
        output_idx: usize,
        data: &HashMap<String, Value>,
    ) -> Option<String> {
        let mimes = self.available_mimes_sorted(data);
        if mimes.len() <= 1 {
            return mimes.into_iter().next();
        }
        let cur = self.pick_mime(cell_id, output_idx, data);
        let cur_idx = cur
            .as_deref()
            .and_then(|c| mimes.iter().position(|m| m == c))
            .unwrap_or(0);
        let next = mimes[(cur_idx + 1) % mimes.len()].clone();
        self.set_preferred_output_mime(cell_id, output_idx, next.clone());
        Some(next)
    }
}

// ---------------------------------------------------------------------------
// Sanitized HTML Output Frame Metadata
// ---------------------------------------------------------------------------

/// Metadata produced for `text/html` notebook outputs so `p7-wiring` can optionally mount
/// sandboxed child WebView frames while GPU mode renders sanitized fallback nodes immediately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlOutputFrameMetadata {
    pub cell_id: String,
    pub output_index: usize,
    pub sanitized_html: String,
    pub csp: String,
    pub sandbox_flags: &'static str,
    pub allow_scripts: bool,
}

pub fn build_html_output_frame_metadata(
    cell_id: &str,
    output_index: usize,
    raw_html: &str,
) -> HtmlOutputFrameMetadata {
    let sanitized_html = WebviewEditorView::sanitize_html(raw_html, false);
    let csp = normalize_and_enforce_csp(
        None,
        &CspPolicyOptions {
            enable_scripts: false,
            ..Default::default()
        },
    );
    HtmlOutputFrameMetadata {
        cell_id: cell_id.to_string(),
        output_index,
        sanitized_html,
        csp,
        sandbox_flags: "allow-same-origin",
        allow_scripts: false,
    }
}

// ---------------------------------------------------------------------------
// ANSI SGR Traceback & Stream Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct AnsiSpan {
    pub text: String,
    pub fg: Option<Rgba>,
    pub bg: Option<Rgba>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub dim: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct AnsiStyleState {
    fg: Option<Rgba>,
    bg: Option<Rgba>,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    dim: bool,
}

fn ansi_standard_color(idx: u8, theme: &WorkbenchThemeStyles) -> Rgba {
    let palette = theme.terminal.ansi_palette();
    palette[(idx as usize).min(15)]
}

fn ansi_256_color(n: u8, theme: &WorkbenchThemeStyles) -> Rgba {
    if n < 16 {
        return ansi_standard_color(n, theme);
    }
    if n >= 232 {
        let gray = (8 + (n - 232) as u16 * 10) as f32 / 255.0;
        return Rgba::new(gray, gray, gray, 1.0);
    }
    let idx = n - 16;
    let r = idx / 36;
    let g = (idx % 36) / 6;
    let b = idx % 6;
    let to_f = |c: u8| if c == 0 { 0.0 } else { (55.0 + c as f32 * 40.0) / 255.0 };
    Rgba::new(to_f(r), to_f(g), to_f(b), 1.0)
}

/// Parse a line containing ANSI SGR (`\x1b[...m`) escape codes into styled UTF-8 spans.
/// Non-SGR CSI sequences and truncated escapes are stripped safely without panicking.
pub fn parse_ansi_line(line: &str, theme: &WorkbenchThemeStyles) -> Vec<AnsiSpan> {
    let mut spans = Vec::new();
    let mut style = AnsiStyleState::default();
    let mut cur_text = String::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;

    let flush = |cur: &mut String, st: AnsiStyleState, out: &mut Vec<AnsiSpan>| {
        if !cur.is_empty() {
            out.push(AnsiSpan {
                text: std::mem::take(cur),
                fg: st.fg,
                bg: st.bg,
                bold: st.bold,
                italic: st.italic,
                underline: st.underline,
                strikethrough: st.strikethrough,
                dim: st.dim,
            });
        }
    };

    while i < bytes.len() {
        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'[') {
            flush(&mut cur_text, style, &mut spans);
            i += 2;
            let param_start = i;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let final_byte = bytes[i];
            let params_str = std::str::from_utf8(&bytes[param_start..i]).unwrap_or("");
            i += 1;
            if final_byte == b'm' {
                apply_sgr_params(params_str, &mut style, theme);
            }
            continue;
        }
        // Advance strictly on UTF-8 character boundaries.
        if let Some(ch) = line[i..].chars().next() {
            cur_text.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    flush(&mut cur_text, style, &mut spans);
    spans
}

fn apply_sgr_params(params: &str, style: &mut AnsiStyleState, theme: &WorkbenchThemeStyles) {
    if params.is_empty() {
        *style = AnsiStyleState::default();
        return;
    }
    let nums: Vec<u16> = params
        .split(';')
        .map(|s| s.parse::<u16>().unwrap_or(0))
        .collect();
    let mut k = 0usize;
    while k < nums.len() {
        match nums[k] {
            0 => *style = AnsiStyleState::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = true,
            9 => style.strikethrough = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = false,
            29 => style.strikethrough = false,
            30..=37 => style.fg = Some(ansi_standard_color((nums[k] - 30) as u8, theme)),
            39 => style.fg = None,
            40..=47 => style.bg = Some(ansi_standard_color((nums[k] - 40) as u8, theme)),
            49 => style.bg = None,
            90..=97 => style.fg = Some(ansi_standard_color((nums[k] - 90 + 8) as u8, theme)),
            100..=107 => style.bg = Some(ansi_standard_color((nums[k] - 100 + 8) as u8, theme)),
            38 | 48 => {
                let is_fg = nums[k] == 38;
                match nums.get(k + 1).copied() {
                    Some(5) => {
                        if let Some(n) = nums.get(k + 2).copied() {
                            let c = ansi_256_color((n & 0xff) as u8, theme);
                            if is_fg {
                                style.fg = Some(c);
                            } else {
                                style.bg = Some(c);
                            }
                            k += 2;
                        }
                    }
                    Some(2) => {
                        if let (Some(r), Some(g), Some(b)) = (
                            nums.get(k + 2).copied(),
                            nums.get(k + 3).copied(),
                            nums.get(k + 4).copied(),
                        ) {
                            let c = Rgba::new(
                                (r.min(255) as f32) / 255.0,
                                (g.min(255) as f32) / 255.0,
                                (b.min(255) as f32) / 255.0,
                                1.0,
                            );
                            if is_fg {
                                style.fg = Some(c);
                            } else {
                                style.bg = Some(c);
                            }
                            k += 4;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        k += 1;
    }
}

/// Strip ANSI escape codes to plain text.
pub fn strip_ansi(line: &str) -> String {
    let theme = WorkbenchThemeStyles::dark_default();
    parse_ansi_line(line, &theme)
        .into_iter()
        .map(|s| s.text)
        .collect()
}

// ---------------------------------------------------------------------------
// Interactive Collapsible JSON Tree
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonRowValueKind {
    Object,
    Array,
    String,
    Number,
    Bool,
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonTreeRow {
    pub path: String,
    pub depth: usize,
    pub key_label: Option<String>,
    pub value_label: String,
    pub kind: JsonRowValueKind,
    pub collapsible: bool,
    pub expanded: bool,
}

/// Tracks expanded/collapsed JSON tree node paths per `(cell_id, output_index)`.
#[derive(Debug, Clone, Default)]
pub struct JsonTreeState {
    /// Stores paths explicitly *toggled* relative to the default (`depth == 0` expanded).
    collapsed: HashMap<(String, usize), HashSet<String>>,
    expanded: HashMap<(String, usize), HashSet<String>>,
}

impl JsonTreeState {
    pub fn is_expanded(&self, cell_id: &str, output_idx: usize, path: &str, depth: usize) -> bool {
        let key = (cell_id.to_string(), output_idx);
        if self.collapsed.get(&key).is_some_and(|s| s.contains(path)) {
            return false;
        }
        if self.expanded.get(&key).is_some_and(|s| s.contains(path)) {
            return true;
        }
        depth == 0
    }

    pub fn toggle(&mut self, cell_id: &str, output_idx: usize, path: &str, depth: usize) -> bool {
        let currently = self.is_expanded(cell_id, output_idx, path, depth);
        let key = (cell_id.to_string(), output_idx);
        if currently {
            self.expanded.entry(key.clone()).or_default().remove(path);
            self.collapsed
                .entry(key)
                .or_default()
                .insert(path.to_string());
            false
        } else {
            self.collapsed.entry(key.clone()).or_default().remove(path);
            self.expanded
                .entry(key)
                .or_default()
                .insert(path.to_string());
            true
        }
    }
}

pub fn flatten_json_tree(
    val: &Value,
    cell_id: &str,
    output_idx: usize,
    state: &JsonTreeState,
) -> Vec<JsonTreeRow> {
    let mut rows = Vec::new();
    flatten_json_rec(val, "$", None, 0, cell_id, output_idx, state, &mut rows);
    rows
}

#[allow(clippy::too_many_arguments)]
fn flatten_json_rec(
    val: &Value,
    path: &str,
    key_label: Option<String>,
    depth: usize,
    cell_id: &str,
    output_idx: usize,
    state: &JsonTreeState,
    rows: &mut Vec<JsonTreeRow>,
) {
    if depth >= 64 || rows.len() >= MAX_JSON_TREE_ROWS {
        return;
    }
    match val {
        Value::Object(map) => {
            let collapsible = !map.is_empty();
            let expanded = collapsible && state.is_expanded(cell_id, output_idx, path, depth);
            let summary = if map.is_empty() {
                "{}".to_string()
            } else if expanded {
                format!("{{ {} keys }}", map.len())
            } else {
                format!("{{... {} keys}}", map.len())
            };
            rows.push(JsonTreeRow {
                path: path.to_string(),
                depth,
                key_label,
                value_label: summary,
                kind: JsonRowValueKind::Object,
                collapsible,
                expanded,
            });
            if expanded {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for k in keys {
                    if let Some(child) = map.get(k) {
                        let child_path = format!("{path}.{k}");
                        flatten_json_rec(
                            child,
                            &child_path,
                            Some(k.clone()),
                            depth + 1,
                            cell_id,
                            output_idx,
                            state,
                            rows,
                        );
                    }
                }
            }
        }
        Value::Array(arr) => {
            let collapsible = !arr.is_empty();
            let expanded = collapsible && state.is_expanded(cell_id, output_idx, path, depth);
            let summary = if arr.is_empty() {
                "[]".to_string()
            } else if expanded {
                format!("[ {} items ]", arr.len())
            } else {
                format!("[... {} items]", arr.len())
            };
            rows.push(JsonTreeRow {
                path: path.to_string(),
                depth,
                key_label,
                value_label: summary,
                kind: JsonRowValueKind::Array,
                collapsible,
                expanded,
            });
            if expanded {
                for (i, child) in arr.iter().enumerate() {
                    let child_path = format!("{path}[{i}]");
                    flatten_json_rec(
                        child,
                        &child_path,
                        Some(format!("[{i}]")),
                        depth + 1,
                        cell_id,
                        output_idx,
                        state,
                        rows,
                    );
                }
            }
        }
        Value::String(s) => {
            let preview: String = s.chars().take(120).collect();
            let label = if s.chars().count() > 120 {
                format!("\"{preview}...\"")
            } else {
                format!("\"{preview}\"")
            };
            rows.push(JsonTreeRow {
                path: path.to_string(),
                depth,
                key_label,
                value_label: label,
                kind: JsonRowValueKind::String,
                collapsible: false,
                expanded: false,
            });
        }
        Value::Number(n) => rows.push(JsonTreeRow {
            path: path.to_string(),
            depth,
            key_label,
            value_label: n.to_string(),
            kind: JsonRowValueKind::Number,
            collapsible: false,
            expanded: false,
        }),
        Value::Bool(b) => rows.push(JsonTreeRow {
            path: path.to_string(),
            depth,
            key_label,
            value_label: b.to_string(),
            kind: JsonRowValueKind::Bool,
            collapsible: false,
            expanded: false,
        }),
        Value::Null => rows.push(JsonTreeRow {
            path: path.to_string(),
            depth,
            key_label,
            value_label: "null".to_string(),
            kind: JsonRowValueKind::Null,
            collapsible: false,
            expanded: false,
        }),
    }
}

// ---------------------------------------------------------------------------
// Decoded PNG / SVG Output Image Cache
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct DecodedImageCache {
    entries: RwLock<HashMap<u64, ImageData>>,
}

impl DecodedImageCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn hash_key(mime: &str, payload: &str) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in mime.bytes().chain(std::iter::once(0)).chain(payload.bytes()) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    /// Decode a base64-encoded `image/png` output payload into GPU-ready RGBA8 [`ImageData`].
    pub fn decode_png_base64(&self, b64: &str) -> Result<ImageData, String> {
        let key = Self::hash_key("image/png", b64);
        if let Some(hit) = self.entries.read().get(&key).cloned() {
            return Ok(hit);
        }
        let raw = decode_base64(b64)?;
        let img = decode_png_bytes(&raw)?;
        let mut guard = self.entries.write();
        if guard.len() >= MAX_CACHED_IMAGES {
            guard.clear();
        }
        guard.insert(key, img.clone());
        Ok(img)
    }

    /// Rasterize an `image/svg+xml` output payload (raw UTF-8 SVG or base64-encoded SVG).
    pub fn rasterize_svg_output(
        &self,
        raw_or_b64: &str,
        max_width: f32,
        current_color: Rgba,
    ) -> Result<ImageData, String> {
        let trimmed = raw_or_b64.trim();
        let svg_bytes = if trimmed.starts_with('<') {
            trimmed.as_bytes().to_vec()
        } else {
            decode_base64(trimmed)?
        };
        let key = Self::hash_key("image/svg+xml", trimmed);
        if let Some(hit) = self.entries.read().get(&key).cloned() {
            return Ok(hit);
        }
        let (w, h) = parse_svg_intrinsic_size(&svg_bytes, max_width);
        let img = rasterize_svg(&svg_bytes, w, h, 1.0, Some(current_color))?;
        let mut guard = self.entries.write();
        if guard.len() >= MAX_CACHED_IMAGES {
            guard.clear();
        }
        guard.insert(key, img.clone());
        Ok(img)
    }
}

fn parse_svg_intrinsic_size(svg_bytes: &[u8], max_w: f32) -> (f32, f32) {
    let clamp_w = max_w.clamp(64.0, 720.0);
    let Ok(text) = std::str::from_utf8(svg_bytes) else {
        return (clamp_w.min(320.0), 180.0);
    };
    let mut head_end = text.len().min(512);
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let head = &text[..head_end];
    let mut width: Option<f32> = None;
    let mut height: Option<f32> = None;
    if let Some(vb_pos) = head.find("viewBox=") {
        let after = &head[vb_pos + 8..];
        let quote = after.bytes().next().unwrap_or(b'"');
        if quote == b'"' || quote == b'\'' {
            let inner = &after[1..];
            if let Some(end) = inner.find(quote as char) {
                let nums: Vec<f32> = inner[..end]
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
                if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                    width = Some(nums[2]);
                    height = Some(nums[3]);
                }
            }
        }
    }
    let w = width.unwrap_or(320.0).max(16.0);
    let h = height.unwrap_or(180.0).max(16.0);
    fit_image_size(w, h, clamp_w, MAX_IMAGE_RENDER_HEIGHT)
}

pub fn fit_image_size(src_w: f32, src_h: f32, max_w: f32, max_h: f32) -> (f32, f32) {
    if !src_w.is_finite() || !src_h.is_finite() || src_w <= 0.0 || src_h <= 0.0 {
        return (64.0, 64.0);
    }
    let scale = (max_w.max(16.0) / src_w)
        .min(max_h.max(16.0) / src_h)
        .min(1.0);
    ((src_w * scale).max(1.0), (src_h * scale).max(1.0))
}

fn parse_json_output_value(val: &Value) -> Value {
    match val {
        Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| val.clone()),
        other => other.clone(),
    }
}

fn html_preview_lines(raw_html: &str) -> Vec<String> {
    let sanitized = WebviewEditorView::sanitize_html(raw_html, false);
    let nodes = WebviewEditorView::parse_html(&sanitized);
    if nodes.is_empty() {
        let trimmed = sanitized.trim();
        if trimmed.is_empty() {
            return vec!["(empty HTML output)".to_string()];
        }
        return trimmed.lines().take(12).map(str::to_string).collect();
    }
    nodes
        .into_iter()
        .map(|n| match n.kind {
            WebviewElementKind::Heading1(t)
            | WebviewElementKind::Heading2(t)
            | WebviewElementKind::Heading3(t)
            | WebviewElementKind::Paragraph(t)
            | WebviewElementKind::CodeBlock(t) => t,
            WebviewElementKind::ListItem(t) => format!("• {t}"),
            WebviewElementKind::Button { label, .. } => format!("[{label}]"),
            WebviewElementKind::HorizontalRule => "────────────────".to_string(),
        })
        .collect()
}

/// Measure total pixel height required to render all outputs of `cell`.
#[allow(clippy::too_many_arguments)]
pub fn measure_cell_outputs(
    cell: &NotebookCell,
    avail_w: f32,
    registry: &NotebookRendererRegistry,
    json_state: &JsonTreeState,
    image_cache: &DecodedImageCache,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    md_opts: &MarkdownRenderOptions<'_>,
) -> f32 {
    if cell.outputs.is_empty() {
        return 0.0;
    }
    let line_h = font.line_height.max(16.0);
    let inner_w = (avail_w - 20.0).max(40.0);
    let mut total = 10.0f32;

    for (oidx, out) in cell.outputs.iter().enumerate() {
        total += match out {
            CellOutput::Stream { text, .. } => {
                let count = text.lines().count().max(1);
                count as f32 * line_h + 4.0
            }
            CellOutput::Error { traceback, .. } => {
                let count = 1 + traceback.len();
                count as f32 * line_h + 6.0
            }
            CellOutput::ExecuteResult { data, .. } | CellOutput::DisplayData { data, .. } => {
                let badge_h = if data.len() > 1 { 18.0 } else { 0.0 };
                let mime = registry
                    .pick_mime(&cell.id, oidx, data)
                    .unwrap_or_else(|| "text/plain".to_string());
                let body_h = match (mime.as_str(), data.get(&mime)) {
                    ("image/png", Some(val)) => {
                        let b64 = value_to_plain_text(val);
                        match image_cache.decode_png_base64(&b64) {
                            Ok(img) => {
                                let (_, dh) = fit_image_size(
                                    img.width as f32,
                                    img.height as f32,
                                    inner_w,
                                    MAX_IMAGE_RENDER_HEIGHT,
                                );
                                dh + line_h + 6.0
                            }
                            Err(_) => line_h + 4.0,
                        }
                    }
                    ("image/svg+xml", Some(val)) => {
                        let raw = value_to_plain_text(val);
                        match image_cache.rasterize_svg_output(
                            &raw,
                            inner_w,
                            theme.editor_foreground,
                        ) {
                            Ok(img) => {
                                let (_, dh) = fit_image_size(
                                    img.width as f32,
                                    img.height as f32,
                                    inner_w,
                                    MAX_IMAGE_RENDER_HEIGHT,
                                );
                                dh + 8.0
                            }
                            Err(_) => line_h + 4.0,
                        }
                    }
                    ("text/markdown", Some(val)) => {
                        let md = value_to_plain_text(val);
                        measure_markdown(&md, inner_w, theme, font, md_opts).max(line_h + 4.0)
                    }
                    ("application/json", Some(val)) => {
                        let parsed = parse_json_output_value(val);
                        let rows = flatten_json_tree(&parsed, &cell.id, oidx, json_state);
                        rows.len().max(1) as f32 * line_h + 6.0
                    }
                    ("text/html", Some(val)) => {
                        let raw = value_to_plain_text(val);
                        let lines = html_preview_lines(&raw);
                        lines.len().max(1) as f32 * line_h + 6.0
                    }
                    (_, Some(val)) => {
                        let text = value_to_plain_text(val);
                        text.lines().count().max(1) as f32 * line_h + 4.0
                    }
                    (_, None) => line_h,
                };
                badge_h + body_h + 4.0
            }
        };
    }

    total + 4.0
}

/// Render all outputs of `cell` into `scene`, recording interactive hit targets (MIME picker
/// badges and collapsible JSON tree toggle rows) and collecting sanitized HTML frame metadata.
#[allow(clippy::too_many_arguments)]
pub fn render_cell_outputs(
    cell_idx: usize,
    cell: &NotebookCell,
    out_rect: Rect,
    clip_bounds: Rect,
    registry: &NotebookRendererRegistry,
    json_state: &JsonTreeState,
    image_cache: &DecodedImageCache,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    md_opts: &MarkdownRenderOptions<'_>,
    scene: &mut Scene,
    targets: &mut Vec<(Rect, NotebookClickTarget)>,
    html_frames: &mut Vec<HtmlOutputFrameMetadata>,
) {
    if cell.outputs.is_empty() || !out_rect.is_finite_positive() {
        return;
    }

    let has_err = cell
        .outputs
        .iter()
        .any(|o| matches!(o, CellOutput::Error { .. }));
    let accent = if has_err {
        theme.editor_error_foreground
    } else {
        theme.activity_bar_active_border
    };
    scene.push_finite_quad(
        Quad::new(out_rect)
            .with_background(theme.panel_bg)
            .with_border_edges(accent, Edges::new(0.0, 0.0, 0.0, 2.0)),
    );

    let line_h = font.line_height.max(16.0);
    let left_x = out_rect.min_x() + 10.0;
    let inner_w = (out_rect.width() - 20.0).max(20.0);
    let mut cur_y = out_rect.min_y() + 6.0;

    for (oidx, out) in cell.outputs.iter().enumerate() {
        match out {
            CellOutput::Stream { name, text } => {
                let default_color = if name == "stderr" {
                    theme.editor_error_foreground
                } else {
                    theme.editor_foreground
                };
                let mut had_any = false;
                for line in text.lines() {
                    had_any = true;
                    render_ansi_line(line, left_x, cur_y, inner_w, line_h, default_color, theme, font, scene);
                    cur_y += line_h;
                }
                if !had_any {
                    cur_y += line_h;
                }
                cur_y += 4.0;
            }
            CellOutput::Error {
                ename,
                evalue,
                traceback,
            } => {
                let header = format!("{ename}: {evalue}");
                scene.push_finite_text(
                    GlyphRun::new(
                        header,
                        Point::new(left_x, cur_y),
                        Rect::from_xywh(left_x, cur_y, inner_w, line_h),
                        theme.editor_error_foreground,
                        font.font_size * 0.95,
                    )
                    .with_style(true, false, false),
                );
                cur_y += line_h;
                for tb_line in traceback {
                    render_ansi_line(
                        tb_line,
                        left_x,
                        cur_y,
                        inner_w,
                        line_h,
                        theme.editor_error_foreground,
                        theme,
                        font,
                        scene,
                    );
                    cur_y += line_h;
                }
                cur_y += 6.0;
            }
            CellOutput::ExecuteResult { data, .. } | CellOutput::DisplayData { data, .. } => {
                let mime = registry
                    .pick_mime(&cell.id, oidx, data)
                    .unwrap_or_else(|| "text/plain".to_string());
                if data.len() > 1 {
                    let badge_label = format!("MIME: {mime} ({})", data.len());
                    let bw = (font.text_width(&badge_label) + 10.0).min(inner_w);
                    let br = Rect::from_xywh(left_x, cur_y, bw, 16.0);
                    scene.push_finite_quad(
                        Quad::new(br)
                            .with_background(theme.tab_inactive_bg)
                            .with_border(theme.panel_border, 1.0)
                            .with_corner_radius(2.0),
                    );
                    scene.push_finite_text(GlyphRun::new(
                        badge_label,
                        Point::new(left_x + 4.0, cur_y + 1.0),
                        br,
                        theme.editor_line_number,
                        font.font_size * 0.75,
                    ));
                    if let Some(clipped) = br.intersect(&clip_bounds) {
                        targets.push((clipped, NotebookClickTarget::PickOutputMime(cell_idx, oidx)));
                    }
                    cur_y += 18.0;
                }

                match (mime.as_str(), data.get(&mime)) {
                    ("image/png", Some(val)) => {
                        let b64 = value_to_plain_text(val);
                        match image_cache.decode_png_base64(&b64) {
                            Ok(img) => {
                                let (dw, dh) = fit_image_size(
                                    img.width as f32,
                                    img.height as f32,
                                    inner_w,
                                    MAX_IMAGE_RENDER_HEIGHT,
                                );
                                let img_rect = Rect::from_xywh(left_x, cur_y, dw, dh);
                                let dims_label = format!("PNG {}×{}", img.width, img.height);
                                scene.push_finite_image(ImageQuad::new(img_rect, img));
                                cur_y += dh + 2.0;
                                scene.push_finite_text(GlyphRun::new(
                                    dims_label,
                                    Point::new(left_x, cur_y),
                                    Rect::from_xywh(left_x, cur_y, inner_w, line_h),
                                    theme.editor_line_number,
                                    font.font_size * 0.8,
                                ));
                                cur_y += line_h + 4.0;
                            }
                            Err(err) => {
                                scene.push_finite_text(GlyphRun::new(
                                    format!("[Invalid PNG output: {err}]"),
                                    Point::new(left_x, cur_y),
                                    Rect::from_xywh(left_x, cur_y, inner_w, line_h),
                                    theme.editor_error_foreground,
                                    font.font_size * 0.85,
                                ));
                                cur_y += line_h + 4.0;
                            }
                        }
                    }
                    ("image/svg+xml", Some(val)) => {
                        let raw = value_to_plain_text(val);
                        match image_cache.rasterize_svg_output(
                            &raw,
                            inner_w,
                            theme.editor_foreground,
                        ) {
                            Ok(img) => {
                                let (dw, dh) = fit_image_size(
                                    img.width as f32,
                                    img.height as f32,
                                    inner_w,
                                    MAX_IMAGE_RENDER_HEIGHT,
                                );
                                scene.push_finite_image(ImageQuad::new(
                                    Rect::from_xywh(left_x, cur_y, dw, dh),
                                    img,
                                ));
                                cur_y += dh + 8.0;
                            }
                            Err(err) => {
                                scene.push_finite_text(GlyphRun::new(
                                    format!("[Invalid SVG output: {err}]"),
                                    Point::new(left_x, cur_y),
                                    Rect::from_xywh(left_x, cur_y, inner_w, line_h),
                                    theme.editor_error_foreground,
                                    font.font_size * 0.85,
                                ));
                                cur_y += line_h + 4.0;
                            }
                        }
                    }
                    ("text/markdown", Some(val)) => {
                        let md = value_to_plain_text(val);
                        let mh = measure_markdown(&md, inner_w, theme, font, md_opts)
                            .max(line_h + 4.0);
                        let md_rect = Rect::from_xywh(left_x, cur_y, inner_w, mh);
                        let _ = render_markdown(&md, md_rect, theme, font, md_opts, scene);
                        cur_y += mh;
                    }
                    ("application/json", Some(val)) => {
                        let parsed = parse_json_output_value(val);
                        let rows = flatten_json_tree(&parsed, &cell.id, oidx, json_state);
                        for (ridx, row) in rows.iter().enumerate() {
                            let indent = row.depth as f32 * 14.0;
                            let rx = left_x + indent;
                            let rw = (inner_w - indent).max(16.0);
                            let row_rect = Rect::from_xywh(left_x, cur_y, inner_w, line_h);
                            let twisty = if row.collapsible {
                                if row.expanded { "▾ " } else { "▸ " }
                            } else {
                                "  "
                            };
                            let text = match &row.key_label {
                                Some(k) => format!("{twisty}{k}: {}", row.value_label),
                                None => format!("{twisty}{}", row.value_label),
                            };
                            let palette = theme.terminal.ansi_palette();
                            let color = match row.kind {
                                JsonRowValueKind::String => palette[2],
                                JsonRowValueKind::Number => palette[6],
                                JsonRowValueKind::Bool => palette[5],
                                JsonRowValueKind::Null => theme.editor_line_number,
                                JsonRowValueKind::Object | JsonRowValueKind::Array => {
                                    theme.editor_foreground
                                }
                            };
                            scene.push_finite_text(GlyphRun::new(
                                text,
                                Point::new(rx, cur_y),
                                Rect::from_xywh(rx, cur_y, rw, line_h),
                                color,
                                font.font_size * 0.9,
                            ));
                            if row.collapsible {
                                if let Some(clipped) = row_rect.intersect(&clip_bounds) {
                                    targets.push((
                                        clipped,
                                        NotebookClickTarget::ToggleJsonNode(cell_idx, oidx, ridx),
                                    ));
                                }
                            }
                            cur_y += line_h;
                        }
                        cur_y += 6.0;
                    }
                    ("text/html", Some(val)) => {
                        let raw = value_to_plain_text(val);
                        html_frames.push(build_html_output_frame_metadata(&cell.id, oidx, &raw));
                        for line in html_preview_lines(&raw) {
                            scene.push_finite_text(GlyphRun::new(
                                line,
                                Point::new(left_x, cur_y),
                                Rect::from_xywh(left_x, cur_y, inner_w, line_h),
                                theme.editor_foreground,
                                font.font_size * 0.95,
                            ));
                            cur_y += line_h;
                        }
                        cur_y += 6.0;
                    }
                    (_, Some(val)) => {
                        let text = value_to_plain_text(val);
                        let mut had_any = false;
                        for line in text.lines() {
                            had_any = true;
                            render_ansi_line(
                                line,
                                left_x,
                                cur_y,
                                inner_w,
                                line_h,
                                theme.editor_foreground,
                                theme,
                                font,
                                scene,
                            );
                            cur_y += line_h;
                        }
                        if !had_any {
                            cur_y += line_h;
                        }
                        cur_y += 4.0;
                    }
                    (_, None) => {
                        cur_y += line_h;
                    }
                }
                cur_y += 4.0;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_ansi_line(
    line: &str,
    left_x: f32,
    y: f32,
    max_w: f32,
    line_h: f32,
    default_fg: Rgba,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
) {
    let spans = parse_ansi_line(line, theme);
    if spans.is_empty() {
        return;
    }
    let mut x = left_x;
    for span in spans {
        let w = font.text_width(&span.text).max(1.0);
        if let Some(bg) = span.bg {
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(x, y, w.min(max_w), line_h)).with_background(bg),
            );
        }
        let mut fg = span.fg.unwrap_or(default_fg);
        if span.dim {
            fg.a *= 0.65;
        }
        let mut run = GlyphRun::new(
            span.text,
            Point::new(x, y),
            Rect::from_xywh(x, y, w.min((left_x + max_w - x).max(1.0)), line_h),
            fg,
            font.font_size * 0.95,
        )
        .with_style(span.bold, span.italic, span.underline);
        if span.strikethrough {
            run = run.with_strikethrough(true);
        }
        scene.push_finite_text(run);
        x += w;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::write_png_rgba;
    use serde_json::json;

    #[test]
    fn test_base64_roundtrip_and_png_svg_decoding() {
        let orig = b"hello rustcode notebook! \x00\xff\x89";
        let enc = encode_base64(orig);
        let with_ws = format!("  {}\n{}  ", &enc[..8], &enc[8..]);
        assert_eq!(decode_base64(&with_ws).unwrap(), orig);
        assert!(decode_base64("!!!!").is_err());

        // Real 2x2 PNG round-trip into GPU ImageData
        let tmp = std::env::temp_dir().join(format!("rustcode_nb_png_{}.png", std::process::id()));
        let rgba = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255];
        write_png_rgba(&tmp, 2, 2, &rgba).unwrap();
        let png_bytes = std::fs::read(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);

        let cache = DecodedImageCache::new();
        let decoded = cache.decode_png_base64(&encode_base64(&png_bytes)).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 2));

        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 20"><rect width="40" height="20" fill="currentColor"/></svg>"#;
        let svg_img = cache
            .rasterize_svg_output(svg, 200.0, Rgba::new(1.0, 1.0, 1.0, 1.0))
            .unwrap();
        assert_eq!((svg_img.width, svg_img.height), (40, 20));
    }

    #[test]
    fn test_ansi_sgr_parser_colors_and_multibyte_utf8() {
        let theme = WorkbenchThemeStyles::dark_default();
        let line = "\x1b[1;31mTraceback\x1b[0m: \x1b[38;2;10;20;30m日本語\x1b[0m \x1b[38;5;196m!\x1b[";
        let spans = parse_ansi_line(line, &theme);
        assert_eq!(spans[0].text, "Traceback");
        assert!(spans[0].bold);
        assert_eq!(spans[0].fg, Some(theme.terminal.ansi_palette()[1]));
        assert!(spans.iter().any(|s| s.text == "日本語" && s.fg.is_some()));
        assert_eq!(strip_ansi(line), "Traceback: 日本語 !");
    }

    #[test]
    fn test_json_tree_collapse_expand_and_mime_priority_picker() {
        let mut reg = NotebookRendererRegistry::with_builtins();
        let mut bundle = HashMap::new();
        bundle.insert("text/plain".to_string(), json!("fallback"));
        bundle.insert("image/png".to_string(), json!("iVBORw0KGgo="));
        bundle.insert("text/html".to_string(), json!("<b>hi</b>"));
        assert_eq!(reg.pick_mime("c1", 0, &bundle).as_deref(), Some("image/png"));
        let next = reg.cycle_output_mime("c1", 0, &bundle);
        assert_eq!(next.as_deref(), Some("text/html"));
        let next2 = reg.cycle_output_mime("c1", 0, &bundle);
        assert_eq!(next2.as_deref(), Some("text/plain"));

        let val = json!({ "user": { "name": "Ada", "scores": [1, 2] }, "active": true });
        let mut state = JsonTreeState::default();
        let rows = flatten_json_tree(&val, "c1", 0, &state);
        // Root expanded, nested `user` collapsed by default
        assert_eq!(rows.len(), 3);
        assert!(!rows[2].expanded);
        state.toggle("c1", 0, "$.user", 1);
        let rows2 = flatten_json_tree(&val, "c1", 0, &state);
        assert_eq!(rows2.len(), 5);
    }

    #[test]
    fn test_html_output_frame_sanitizes_scripts() {
        let meta = build_html_output_frame_metadata("c1", 0, "<script>evil()</script><p>Safe</p>");
        assert!(!meta.sanitized_html.contains("<script>"));
        assert!(meta.sanitized_html.contains("<p>Safe</p>"));
        assert!(meta.csp.contains("script-src 'none'"));
    }
}
