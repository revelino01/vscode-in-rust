//! Jupyter `.ipynb` notebook model, nbformat v4 parser/serializer (with cell `attachments`),
//! real Jupyter kernel discovery & execution, rich MIME output renderer registry,
//! rich Markdown/LaTeX/Mermaid rendering, embedded `EditorView` cell editors,
//! drag-and-drop cell reordering, split/join, outline, diff view, and cell debugging hooks.

pub mod kernel;
pub mod renderer;
pub mod rich_markdown;
pub mod tools;

pub use kernel::{
    detect_node_runtime, detect_python_runtime, discover_kernelspecs, parse_iopub_message,
    parse_kernelspec_file, standard_jupyter_kernel_dirs, ExecutionStatus, JupyterConnectionFile,
    JupyterKernelBackend, JupyterServerConfig, JupyterWireMessage, KernelBackend,
    KernelExecutionResult, KernelSpec, KernelValue, MockKernelBackend, NotebookKernel,
};
pub use renderer::{
    build_html_output_frame_metadata, decode_base64, encode_base64, fit_image_size,
    flatten_json_tree, parse_ansi_line, strip_ansi, AnsiSpan, DecodedImageCache,
    HtmlOutputFrameMetadata, JsonRowValueKind, JsonTreeRow, JsonTreeState,
    NotebookRendererDescriptor, NotebookRendererRegistry,
};
pub use rich_markdown::{
    mermaid_to_svg, parse_mermaid_diagram, prepare_notebook_markdown, render_latex_to_unicode,
    resolve_markdown_attachments, transform_inline_latex, CellAttachments, MarkdownSegment,
    MermaidDiagram, MermaidEdge, MermaidNode,
};
pub use tools::{
    build_lsp_did_open_params, extract_notebook_outline, notebook_cell_uri,
    parse_notebook_cell_uri, CellBreakpoint, CellDiffKind, NotebookBreakpointMap,
    NotebookCellLspEvent, NotebookDebugRequest, NotebookDiffEntry, NotebookDiffModel,
    NotebookDiffView, NotebookOutlineEntry, OutlineEntryKind,
};

use parking_lot::RwLock;
use rustcode_editor::view::LineNumbersMode;
use rustcode_editor::{
    utf16_col_to_byte_offset, EditorView, GrammarRegistry, Position, TextDocument,
};
use rustcode_platform::render::{
    ClickTracker, Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode,
    MarkdownRenderOptions, MouseButton, Point, Quad, Rect, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::{ColorTheme, ThemeService};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Helpers for nbformat v4 serialization/deserialization
// ---------------------------------------------------------------------------

fn default_nbformat() -> u32 {
    4
}

fn default_nbformat_minor() -> u32 {
    5
}

fn default_empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

fn generate_cell_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

fn join_ipynb_lines(lines: Vec<String>) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let has_newlines = lines.iter().any(|l| l.ends_with('\n'));
    if has_newlines {
        lines.concat()
    } else {
        lines.join("\n")
    }
}

fn split_ipynb_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split_inclusive('\n').map(|s| s.to_string()).collect()
    }
}

fn deserialize_string_or_lines<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrLines {
        Str(String),
        Lines(Vec<String>),
        Null,
    }

    match Option::<StringOrLines>::deserialize(deserializer)? {
        Some(StringOrLines::Str(s)) => Ok(s),
        Some(StringOrLines::Lines(lines)) => Ok(join_ipynb_lines(lines)),
        Some(StringOrLines::Null) | None => Ok(String::new()),
    }
}

fn serialize_lines<S>(text: &str, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let lines = split_ipynb_lines(text);
    lines.serialize(serializer)
}

fn deserialize_cell_kind<'de, D>(deserializer: D) -> Result<CellKind, D::Error>
where
    D: Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    match s.to_ascii_lowercase().as_str() {
        "code" => Ok(CellKind::Code),
        "markdown" => Ok(CellKind::Markdown),
        "raw" => Ok(CellKind::Raw),
        other => Err(serde::de::Error::custom(format!(
            "unsupported cell_type: {other}"
        ))),
    }
}

pub(crate) fn value_to_plain_text(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(arr) => {
            let lines: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
            join_ipynb_lines(lines)
        }
        other => other.to_string(),
    }
}

/// Convert a `(0-based line, 0-based UTF-16 col)` pair into a valid UTF-8 byte offset in `text`.
fn line_col_to_byte_offset(text: &str, target_line: usize, target_utf16_col: usize) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut byte_pos = 0usize;
    for (idx, segment) in text.split('\n').enumerate() {
        if idx == target_line {
            let clean = segment.strip_suffix('\r').unwrap_or(segment);
            let rel = utf16_col_to_byte_offset(clean, target_utf16_col).min(clean.len());
            return (byte_pos + rel).min(text.len());
        }
        byte_pos += segment.len();
        if byte_pos < text.len() && text.as_bytes()[byte_pos] == b'\n' {
            byte_pos += 1;
        }
    }
    text.len()
}

fn end_position_of(text: &str) -> Position {
    if text.is_empty() {
        return Position::new(0, 0);
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let line_idx = lines.len().saturating_sub(1);
    let last_line = lines[line_idx].strip_suffix('\r').unwrap_or(lines[line_idx]);
    let utf16_col = last_line.encode_utf16().count();
    Position::new(line_idx, utf16_col)
}

// ---------------------------------------------------------------------------
// Notebook Data Model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CellKind {
    Code,
    Markdown,
    #[serde(rename = "raw")]
    Raw,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "output_type")]
pub enum CellOutput {
    #[serde(rename = "stream")]
    Stream {
        name: String,
        #[serde(
            default,
            deserialize_with = "deserialize_string_or_lines",
            serialize_with = "serialize_lines"
        )]
        text: String,
    },
    #[serde(rename = "execute_result")]
    ExecuteResult {
        #[serde(default)]
        execution_count: Option<u32>,
        #[serde(default)]
        data: HashMap<String, Value>,
        #[serde(default = "default_empty_object")]
        metadata: Value,
    },
    #[serde(rename = "display_data")]
    DisplayData {
        #[serde(default)]
        data: HashMap<String, Value>,
        #[serde(default = "default_empty_object")]
        metadata: Value,
    },
    #[serde(rename = "error")]
    Error {
        ename: String,
        evalue: String,
        #[serde(default)]
        traceback: Vec<String>,
    },
}

impl CellOutput {
    pub fn stdout(text: impl Into<String>) -> Self {
        Self::Stream {
            name: "stdout".to_string(),
            text: text.into(),
        }
    }

    pub fn stderr(text: impl Into<String>) -> Self {
        Self::Stream {
            name: "stderr".to_string(),
            text: text.into(),
        }
    }

    pub fn execute_result_text(execution_count: u32, text: impl Into<String>) -> Self {
        let mut data = HashMap::new();
        data.insert("text/plain".to_string(), Value::String(text.into()));
        Self::ExecuteResult {
            execution_count: Some(execution_count),
            data,
            metadata: default_empty_object(),
        }
    }

    pub fn display_text(text: impl Into<String>) -> Self {
        let mut data = HashMap::new();
        data.insert("text/plain".to_string(), Value::String(text.into()));
        Self::DisplayData {
            data,
            metadata: default_empty_object(),
        }
    }

    pub fn error(
        ename: impl Into<String>,
        evalue: impl Into<String>,
        traceback: Vec<String>,
    ) -> Self {
        Self::Error {
            ename: ename.into(),
            evalue: evalue.into(),
            traceback,
        }
    }

    pub fn plain_text(&self) -> String {
        match self {
            Self::Stream { text, .. } => text.clone(),
            Self::ExecuteResult { data, .. } | Self::DisplayData { data, .. } => {
                if let Some(val) = data.get("text/plain") {
                    value_to_plain_text(val)
                } else if let Some(val) = data.get("text/markdown") {
                    value_to_plain_text(val)
                } else if let Some(val) = data.get("text/html") {
                    value_to_plain_text(val)
                } else if let Some((_, first)) = data.iter().next() {
                    value_to_plain_text(first)
                } else {
                    String::new()
                }
            }
            Self::Error {
                ename,
                evalue,
                traceback,
            } => {
                if traceback.is_empty() {
                    format!("{ename}: {evalue}")
                } else {
                    format!("{ename}: {evalue}\n{}", traceback.join("\n"))
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotebookCell {
    #[serde(default = "generate_cell_id")]
    pub id: String,
    #[serde(rename = "cell_type", deserialize_with = "deserialize_cell_kind")]
    pub kind: CellKind,
    #[serde(
        default,
        deserialize_with = "deserialize_string_or_lines",
        serialize_with = "serialize_lines"
    )]
    pub source: String,
    #[serde(default)]
    pub outputs: Vec<CellOutput>,
    #[serde(default)]
    pub execution_count: Option<u32>,
    #[serde(default = "default_empty_object")]
    pub metadata: Value,
    /// nbformat v4 cell `attachments` (e.g. `{"image.png": {"image/png": "<base64>"}}`).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub attachments: CellAttachments,
    #[serde(skip)]
    pub is_executing: bool,
}

impl NotebookCell {
    pub fn code(source: impl Into<String>) -> Self {
        Self {
            id: generate_cell_id(),
            kind: CellKind::Code,
            source: source.into(),
            outputs: Vec::new(),
            execution_count: None,
            metadata: default_empty_object(),
            attachments: HashMap::new(),
            is_executing: false,
        }
    }

    pub fn markdown(source: impl Into<String>) -> Self {
        Self {
            id: generate_cell_id(),
            kind: CellKind::Markdown,
            source: source.into(),
            outputs: Vec::new(),
            execution_count: None,
            metadata: default_empty_object(),
            attachments: HashMap::new(),
            is_executing: false,
        }
    }

    pub fn raw(source: impl Into<String>) -> Self {
        Self {
            id: generate_cell_id(),
            kind: CellKind::Raw,
            source: source.into(),
            outputs: Vec::new(),
            execution_count: None,
            metadata: default_empty_object(),
            attachments: HashMap::new(),
            is_executing: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotebookDocument {
    #[serde(skip)]
    pub uri: String,
    #[serde(skip)]
    pub path: Option<PathBuf>,
    #[serde(default = "default_nbformat")]
    pub nbformat: u32,
    #[serde(default = "default_nbformat_minor")]
    pub nbformat_minor: u32,
    #[serde(default = "default_empty_object")]
    pub metadata: Value,
    #[serde(default)]
    pub cells: Vec<NotebookCell>,
    #[serde(skip)]
    pub is_dirty: bool,
    /// Counts changes, so that a backup is only rewritten after one.
    #[serde(skip)]
    pub revision: u64,
}

fn resolve_path_from_uri(uri: &str) -> Option<PathBuf> {
    if uri.starts_with("untitled:") || uri.starts_with("rustcode:") {
        None
    } else {
        Some(rustcode_platform::file_uri_to_path(uri))
    }
}

impl NotebookDocument {
    pub fn mark_dirty(&mut self) {
        self.is_dirty = true;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn new(uri: impl Into<String>) -> Self {
        let uri_str = uri.into();
        let path = resolve_path_from_uri(&uri_str);
        Self {
            uri: uri_str,
            path,
            nbformat: 4,
            nbformat_minor: 5,
            metadata: json!({
                "kernelspec": {
                    "display_name": "Python 3 (Jupyter)",
                    "language": "python",
                    "name": "python3"
                },
                "language_info": {
                    "name": "python"
                }
            }),
            cells: vec![NotebookCell::code("")],
            is_dirty: false,
            revision: 0,
        }
    }

    pub fn from_ipynb_json(uri: &str, json_str: &str) -> Result<Self, String> {
        if json_str.trim().is_empty() {
            return Ok(Self::new(uri));
        }
        let mut doc: Self =
            serde_json::from_str(json_str).map_err(|e| format!("Invalid .ipynb JSON: {e}"))?;
        doc.uri = uri.to_string();
        doc.path = resolve_path_from_uri(uri);
        doc.is_dirty = false;
        for cell in &mut doc.cells {
            if cell.id.trim().is_empty() {
                cell.id = generate_cell_id();
            }
            if !cell.metadata.is_object() {
                cell.metadata = default_empty_object();
            }
        }
        if !doc.metadata.is_object() {
            doc.metadata = default_empty_object();
        }
        Ok(doc)
    }

    pub fn to_ipynb_json(&self) -> Result<String, String> {
        let serialized_cells: Vec<Value> = self
            .cells
            .iter()
            .map(|cell| {
                let source_lines = split_ipynb_lines(&cell.source);
                let mut obj = serde_json::Map::new();
                obj.insert("id".to_string(), Value::String(cell.id.clone()));
                match cell.kind {
                    CellKind::Code => {
                        obj.insert("cell_type".to_string(), Value::String("code".to_string()));
                        obj.insert(
                            "execution_count".to_string(),
                            cell.execution_count
                                .map(|n| Value::Number(n.into()))
                                .unwrap_or(Value::Null),
                        );
                        obj.insert("metadata".to_string(), cell.metadata.clone());
                        obj.insert(
                            "outputs".to_string(),
                            serde_json::to_value(&cell.outputs).unwrap_or_else(|_| json!([])),
                        );
                    }
                    CellKind::Markdown => {
                        obj.insert(
                            "cell_type".to_string(),
                            Value::String("markdown".to_string()),
                        );
                        obj.insert("metadata".to_string(), cell.metadata.clone());
                    }
                    CellKind::Raw => {
                        obj.insert("cell_type".to_string(), Value::String("raw".to_string()));
                        obj.insert("metadata".to_string(), cell.metadata.clone());
                    }
                }
                if !cell.attachments.is_empty() {
                    obj.insert(
                        "attachments".to_string(),
                        serde_json::to_value(&cell.attachments).unwrap_or_else(|_| json!({})),
                    );
                }
                obj.insert("source".to_string(), json!(source_lines));
                Value::Object(obj)
            })
            .collect();

        let root = json!({
            "cells": serialized_cells,
            "metadata": self.metadata,
            "nbformat": self.nbformat,
            "nbformat_minor": self.nbformat_minor,
        });

        serde_json::to_string_pretty(&root)
            .map_err(|e| format!("Failed to serialize .ipynb JSON: {e}"))
    }

    pub fn add_cell(
        &mut self,
        index: Option<usize>,
        kind: CellKind,
        source: impl Into<String>,
    ) -> usize {
        let cell = match kind {
            CellKind::Code => NotebookCell::code(source),
            CellKind::Markdown => NotebookCell::markdown(source),
            CellKind::Raw => NotebookCell::raw(source),
        };
        let insert_idx = index.unwrap_or(self.cells.len()).min(self.cells.len());
        self.cells.insert(insert_idx, cell);
        self.mark_dirty();
        insert_idx
    }

    pub fn delete_cell(&mut self, index: usize) -> Option<NotebookCell> {
        if index < self.cells.len() {
            self.mark_dirty();
            Some(self.cells.remove(index))
        } else {
            None
        }
    }

    pub fn move_cell_up(&mut self, index: usize) -> bool {
        if index > 0 && index < self.cells.len() {
            self.cells.swap(index - 1, index);
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    pub fn move_cell_down(&mut self, index: usize) -> bool {
        if index + 1 < self.cells.len() {
            self.cells.swap(index, index + 1);
            self.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Reorder a cell from `from_index` to `to_index` (supports drag-and-drop reordering).
    pub fn reorder_cell(&mut self, from_index: usize, to_index: usize) -> bool {
        let len = self.cells.len();
        if from_index >= len || to_index >= len || from_index == to_index {
            return false;
        }
        let cell = self.cells.remove(from_index);
        self.cells.insert(to_index, cell);
        self.mark_dirty();
        true
    }

    /// Split cell `index` at 0-based `(line, utf16_col)` into two cells of the same [`CellKind`].
    /// Returns the index (`index + 1`) of the newly created lower cell.
    pub fn split_cell(
        &mut self,
        index: usize,
        line: usize,
        utf16_col: usize,
    ) -> Option<usize> {
        let cell = self.cells.get_mut(index)?;
        let byte_off = line_col_to_byte_offset(&cell.source, line, utf16_col);
        let head = cell.source[..byte_off].trim_end_matches('\r').to_string();
        let tail_raw = &cell.source[byte_off..];
        let tail = tail_raw
            .strip_prefix("\r\n")
            .or_else(|| tail_raw.strip_prefix('\n'))
            .unwrap_or(tail_raw)
            .to_string();
        let kind = cell.kind;
        cell.source = head;
        let new_cell = match kind {
            CellKind::Code => NotebookCell::code(tail),
            CellKind::Markdown => NotebookCell::markdown(tail),
            CellKind::Raw => NotebookCell::raw(tail),
        };
        let insert_idx = index + 1;
        self.cells.insert(insert_idx, new_cell);
        self.mark_dirty();
        Some(insert_idx)
    }

    /// Join cell `index` with `index + 1` (appending lower cell's source & attachments).
    /// Returns `(removed_cell_id, upper_line_count)` when joined.
    pub fn join_cell_with_below(&mut self, index: usize) -> Option<(String, usize)> {
        if index + 1 >= self.cells.len() {
            return None;
        }
        let lower = self.cells.remove(index + 1);
        let upper = &mut self.cells[index];
        let upper_line_count = if upper.source.is_empty() {
            0
        } else {
            upper.source.split('\n').count()
        };
        if upper.source.is_empty() {
            upper.source = lower.source;
        } else if !lower.source.is_empty() {
            if !upper.source.ends_with('\n') {
                upper.source.push('\n');
            }
            upper.source.push_str(&lower.source);
        }
        for (k, v) in lower.attachments {
            upper.attachments.entry(k).or_insert(v);
        }
        self.mark_dirty();
        Some((lower.id, upper_line_count))
    }

    /// Join cell `index` with `index - 1`.
    pub fn join_cell_with_above(&mut self, index: usize) -> Option<(String, usize)> {
        if index == 0 || index >= self.cells.len() {
            return None;
        }
        self.join_cell_with_below(index - 1)
    }

    pub fn change_cell_kind(&mut self, index: usize, new_kind: CellKind) -> bool {
        let Some(cell) = self.cells.get_mut(index) else {
            return false;
        };
        if cell.kind == new_kind {
            return false;
        }
        cell.kind = new_kind;
        if new_kind != CellKind::Code {
            cell.outputs.clear();
            cell.execution_count = None;
        }
        self.mark_dirty();
        true
    }

    pub fn update_cell_source(&mut self, index: usize, source: impl Into<String>) -> bool {
        if let Some(cell) = self.cells.get_mut(index) {
            let next = source.into();
            if cell.source != next {
                cell.source = next;
                self.mark_dirty();
            }
            true
        } else {
            false
        }
    }

    pub fn clear_cell_outputs(&mut self, index: usize) -> bool {
        if let Some(cell) = self.cells.get_mut(index) {
            if !cell.outputs.is_empty() || cell.execution_count.is_some() {
                cell.outputs.clear();
                cell.execution_count = None;
                self.mark_dirty();
            }
            true
        } else {
            false
        }
    }

    pub fn clear_outputs(&mut self, index: usize) -> bool {
        self.clear_cell_outputs(index)
    }

    pub fn clear_all_outputs(&mut self) {
        let mut changed = false;
        for cell in &mut self.cells {
            if !cell.outputs.is_empty() || cell.execution_count.is_some() {
                cell.outputs.clear();
                cell.execution_count = None;
                changed = true;
            }
        }
        if changed {
            self.mark_dirty();
        }
    }

    pub fn language(&self) -> &str {
        self.metadata
            .get("language_info")
            .and_then(|v| v.get("name"))
            .and_then(|v| v.as_str())
            .or_else(|| {
                self.metadata
                    .get("kernelspec")
                    .and_then(|v| v.get("language"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("python")
    }

    /// Build the canonical `vscode-notebook-cell:` URI for cell `index`.
    pub fn cell_uri(&self, index: usize) -> Option<String> {
        self.cells
            .get(index)
            .map(|c| notebook_cell_uri(&self.uri, &c.id))
    }

    /// Build LSP 3.17 `notebookDocument/didOpen` params for this notebook.
    pub fn to_lsp_did_open_params(&self) -> rustcode_protocols::lsp::DidOpenNotebookDocumentParams {
        build_lsp_did_open_params(self)
    }
}

// ---------------------------------------------------------------------------
// GPUI NotebookEditorView (with embedded EditorView per cell)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotebookAction {
    CellExecuted(usize),
    AllExecuted,
    CellAdded(usize),
    CellDeleted(usize),
    CellMoved(usize, usize),
    CellSplit(usize, usize),
    CellJoined(usize),
    CellDebugRequested(usize),
    OutputsCleared,
    KernelRestarted,
    DocumentChanged,
}

/// An extension controller chosen in the kernel picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalKernel {
    pub id: String,
    pub label: String,
}

/// What the view needs the window to do for it.
/// Kept to 3 variants for exhaustive-match compatibility with `window/notebooks.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotebookRequest {
    SelectKernel,
    /// Run these cells on the selected extension controller.
    Execute(Vec<usize>),
    /// Stop what the selected extension controller is running.
    Interrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotebookClickTarget {
    Interrupt,
    SelectKernel,
    RunAll,
    AddCode,
    AddMarkdown,
    ClearOutputs,
    RestartKernel,
    ToggleOutline,
    ToggleDiff,
    OutlineItem(usize),
    DragHandle(usize),
    RunCell(usize),
    RunAbove(usize),
    RunBelow(usize),
    InsertCodeBelow(usize),
    InsertMarkdownBelow(usize),
    SplitCell(usize),
    JoinBelow(usize),
    JoinAbove(usize),
    ClearCellOutput(usize),
    DebugCell(usize),
    MoveCellUp(usize),
    MoveCellDown(usize),
    DeleteCell(usize),
    CellBody(usize),
    ToggleJsonNode(usize, usize, usize),
    PickOutputMime(usize, usize),
}

#[derive(Debug, Clone, Copy)]
struct CellDragState {
    source_index: usize,
    drop_target_index: usize,
    current_y: f32,
}

pub struct NotebookEditorView {
    pub document: NotebookDocument,
    pub baseline_document: NotebookDocument,
    pub kernel: NotebookKernel,
    pub active_cell_index: Option<usize>,
    pub editing_cell: bool,
    pub scroll_top: f32,
    pub last_action: Option<NotebookAction>,
    /// `None` runs cells on `self.kernel` (`JupyterKernelBackend` / configured `KernelBackend`).
    pub external_kernel: Option<ExternalKernel>,
    pending_request: Option<NotebookRequest>,
    pending_debug_requests: Vec<NotebookDebugRequest>,
    pending_lsp_events: Vec<NotebookCellLspEvent>,
    pub grammar_registry: Arc<GrammarRegistry>,
    pub theme: ColorTheme,
    pub renderer_registry: NotebookRendererRegistry,
    pub json_tree_state: JsonTreeState,
    pub image_cache: DecodedImageCache,
    pub breakpoints: NotebookBreakpointMap,
    pub show_outline: bool,
    pub show_diff: bool,
    pub diff_view: Option<NotebookDiffView>,
    pub show_cell_line_numbers: bool,
    pub hit_targets: RwLock<Vec<(Rect, NotebookClickTarget)>>,
    pub last_content_height: RwLock<f32>,
    pub last_viewport_height: RwLock<f32>,
    last_font: RwLock<FontMetrics>,
    cell_editors: RwLock<HashMap<String, EditorView>>,
    cell_source_rects: RwLock<HashMap<usize, Rect>>,
    cell_card_rects: RwLock<Vec<(usize, Rect)>>,
    last_html_frames: RwLock<Vec<HtmlOutputFrameMetadata>>,
    drag_state: Option<CellDragState>,
    click_tracker: ClickTracker,
    created_at: std::time::Instant,
}

impl Default for NotebookEditorView {
    fn default() -> Self {
        Self::new(NotebookDocument::new("untitled://Untitled-1.ipynb"))
    }
}

impl NotebookEditorView {
    pub fn new(document: NotebookDocument) -> Self {
        let active_cell_index = if document.cells.is_empty() {
            None
        } else {
            Some(0)
        };
        let lang = document.language().to_string();
        let kernel = NotebookKernel::for_language(&lang);
        let baseline = document.clone();
        let initial_lsp = vec![NotebookCellLspEvent::DidOpenNotebook {
            notebook_uri: document.uri.clone(),
            version: (document.revision.min(i32::MAX as u64)) as i32,
            cell_uris: document
                .cells
                .iter()
                .map(|c| notebook_cell_uri(&document.uri, &c.id))
                .collect(),
        }];
        Self {
            document,
            baseline_document: baseline,
            kernel,
            active_cell_index,
            editing_cell: false,
            scroll_top: 0.0,
            last_action: None,
            external_kernel: None,
            pending_request: None,
            pending_debug_requests: Vec::new(),
            pending_lsp_events: initial_lsp,
            grammar_registry: Arc::new(GrammarRegistry::new()),
            theme: ThemeService::default_dark_theme(),
            renderer_registry: NotebookRendererRegistry::with_builtins(),
            json_tree_state: JsonTreeState::default(),
            image_cache: DecodedImageCache::new(),
            breakpoints: NotebookBreakpointMap::new(),
            show_outline: false,
            show_diff: false,
            diff_view: None,
            show_cell_line_numbers: true,
            hit_targets: RwLock::new(Vec::new()),
            last_content_height: RwLock::new(0.0),
            last_viewport_height: RwLock::new(0.0),
            last_font: RwLock::new(FontMetrics::default_monospace()),
            cell_editors: RwLock::new(HashMap::new()),
            cell_source_rects: RwLock::new(HashMap::new()),
            cell_card_rects: RwLock::new(Vec::new()),
            last_html_frames: RwLock::new(Vec::new()),
            drag_state: None,
            click_tracker: ClickTracker::default(),
            created_at: std::time::Instant::now(),
        }
    }

    pub fn with_grammar_registry(mut self, registry: Arc<GrammarRegistry>) -> Self {
        self.grammar_registry = registry;
        self.cell_editors.write().clear();
        self
    }

    pub fn with_theme(mut self, theme: ColorTheme) -> Self {
        self.theme = theme;
        for ed in self.cell_editors.write().values_mut() {
            ed.set_theme(self.theme.clone());
        }
        self
    }

    pub fn with_kernel_backend(mut self, backend: Box<dyn KernelBackend>) -> Self {
        self.kernel.set_backend(backend);
        self
    }

    pub fn from_ipynb_str(uri: &str, content: &str) -> Self {
        let doc = match NotebookDocument::from_ipynb_json(uri, content) {
            Ok(d) => d,
            Err(_) => {
                let mut d = NotebookDocument::new(uri);
                if !content.trim().is_empty() {
                    d.cells = vec![NotebookCell::code(content)];
                }
                d
            }
        };
        Self::new(doc)
    }

    /// Snapshot the current document as the diff baseline (e.g. after saving to disk).
    pub fn mark_saved_baseline(&mut self) {
        self.baseline_document = self.document.clone();
        self.pending_lsp_events
            .push(NotebookCellLspEvent::DidSaveNotebook {
                notebook_uri: self.document.uri.clone(),
            });
    }

    pub fn take_request(&mut self) -> Option<NotebookRequest> {
        self.pending_request.take()
    }

    /// Drain pending cell debugging / breakpoint requests for DAP integration (`p7-wiring`).
    pub fn take_debug_requests(&mut self) -> Vec<NotebookDebugRequest> {
        std::mem::take(&mut self.pending_debug_requests)
    }

    /// Drain pending LSP `notebookDocument/*` sync events (`p7-wiring`).
    pub fn take_lsp_sync_events(&mut self) -> Vec<NotebookCellLspEvent> {
        std::mem::take(&mut self.pending_lsp_events)
    }

    /// Inspect sanitized `text/html` output frame metadata collected on the most recent render.
    pub fn last_html_output_frames(&self) -> Vec<HtmlOutputFrameMetadata> {
        self.last_html_frames.read().clone()
    }

    /// Discover installed Jupyter `kernelspec` entries for populating the kernel picker.
    pub fn discover_available_kernels(extra_dirs: &[PathBuf]) -> Vec<KernelSpec> {
        discover_kernelspecs(extra_dirs)
    }

    /// Switch the local kernel to a discovered [`KernelSpec`].
    pub fn select_kernelspec(&mut self, spec: KernelSpec) {
        self.external_kernel = None;
        self.document.metadata["kernelspec"] = json!({
            "name": spec.name,
            "display_name": spec.display_name,
            "language": spec.language,
        });
        self.kernel.set_backend(Box::new(JupyterKernelBackend::from_kernelspec(spec)));
        self.cell_editors.write().clear();
    }

    /// Whether an extension kernel is running cells of this notebook.
    pub fn can_interrupt(&self) -> bool {
        self.external_kernel.is_some() && self.document.cells.iter().any(|c| c.is_executing)
    }

    pub fn request_interrupt(&mut self) {
        if self.can_interrupt() {
            self.pending_request = Some(NotebookRequest::Interrupt);
        } else if self.kernel.is_alive() {
            let _ = self.kernel.interrupt();
        }
    }

    fn request_execution(&mut self, indices: Vec<usize>) {
        match &mut self.pending_request {
            Some(NotebookRequest::Execute(queued)) => queued.extend(indices),
            _ => self.pending_request = Some(NotebookRequest::Execute(indices)),
        }
    }

    pub fn set_theme(&mut self, theme: ColorTheme) {
        self.theme = theme;
        for ed in self.cell_editors.write().values_mut() {
            ed.set_theme(self.theme.clone());
        }
    }

    fn cell_language_id(&self, cell: &NotebookCell) -> String {
        match cell.kind {
            CellKind::Code => self.document.language().to_string(),
            CellKind::Markdown => "markdown".to_string(),
            CellKind::Raw => "plaintext".to_string(),
        }
    }

    fn build_cell_editor(&self, cell: &NotebookCell) -> EditorView {
        let lang = self.cell_language_id(cell);
        let doc = Arc::new(RwLock::new(TextDocument::new(&cell.source, None, Some(&lang))));
        let mut editor = EditorView::from_document(doc);
        editor.set_minimap_enabled(false);
        editor.sticky_scroll_enabled = false;
        editor.ime_enabled = true;
        editor.set_line_numbers(if self.show_cell_line_numbers {
            LineNumbersMode::On
        } else {
            LineNumbersMode::Off
        });
        editor.set_language(&lang, self.theme.clone(), &self.grammar_registry);
        editor.is_focused = false;
        // Sync 1-based DAP breakpoints -> 0-based EditorView breakpoints
        editor.breakpoints = self
            .breakpoints
            .lines_for_cell(&cell.id)
            .into_iter()
            .map(|l| l.saturating_sub(1))
            .collect();
        editor
    }

    /// Ensure an embedded `EditorView` exists for `cell` and reflects `cell.source`.
    fn ensure_cell_editor_synced(&self, cell: &NotebookCell) {
        let mut map = self.cell_editors.write();
        let needs_rebuild = match map.get(&cell.id) {
            None => true,
            Some(ed) => ed.text() != cell.source,
        };
        if needs_rebuild {
            let mut ed = self.build_cell_editor(cell);
            // If rebuilding after external source update, keep cursor clamped safely at end.
            ed.set_primary_position(end_position_of(&cell.source));
            map.insert(cell.id.clone(), ed);
        } else if let Some(ed) = map.get_mut(&cell.id) {
            let desired_mode = if self.show_cell_line_numbers {
                LineNumbersMode::On
            } else {
                LineNumbersMode::Off
            };
            if ed.line_numbers != desired_mode {
                ed.set_line_numbers(desired_mode);
            }
            ed.breakpoints = self
                .breakpoints
                .lines_for_cell(&cell.id)
                .into_iter()
                .map(|l| l.saturating_sub(1))
                .collect();
        }
    }

    fn prune_stale_editors(&self) {
        let live: HashSet<&str> = self.document.cells.iter().map(|c| c.id.as_str()).collect();
        self.cell_editors
            .write()
            .retain(|id, _| live.contains(id.as_str()));
    }

    /// Run a closure with mutable access to the embedded [`EditorView`] of cell `index`,
    /// automatically synchronizing text changes, undo/redo, snippets, breakpoints, and LSP events.
    pub fn with_cell_editor_mut<R>(
        &mut self,
        index: usize,
        f: impl FnOnce(&mut EditorView) -> R,
    ) -> Option<R> {
        let cell = self.document.cells.get(index)?.clone();
        self.ensure_cell_editor_synced(&cell);
        let (result, new_text, new_bps_zero_based) = {
            let mut map = self.cell_editors.write();
            let ed = map.get_mut(&cell.id)?;
            let res = f(ed);
            (res, ed.text(), ed.breakpoints.clone())
        };
        self.sync_after_editor_mutation(index, &cell.id, new_text, new_bps_zero_based);
        Some(result)
    }

    fn sync_after_editor_mutation(
        &mut self,
        index: usize,
        cell_id: &str,
        new_text: String,
        editor_bps_zero_based: std::collections::BTreeSet<usize>,
    ) {
        if let Some(cell) = self.document.cells.get_mut(index) {
            if cell.id == cell_id && cell.source != new_text {
                cell.source = new_text.clone();
                self.document.mark_dirty();
                self.last_action = Some(NotebookAction::DocumentChanged);
                self.pending_lsp_events
                    .push(NotebookCellLspEvent::DidChangeCellText {
                        notebook_uri: self.document.uri.clone(),
                        cell_uri: notebook_cell_uri(&self.document.uri, cell_id),
                        cell_id: cell_id.to_string(),
                        cell_index: index,
                        version: (self.document.revision.min(i32::MAX as u64)) as i32,
                        text: new_text,
                    });
            }
        }
        let next_bps: Vec<usize> = editor_bps_zero_based.into_iter().map(|l| l + 1).collect();
        if self.breakpoints.lines_for_cell(cell_id) != next_bps {
            self.breakpoints.set_lines(cell_id, next_bps);
            self.emit_breakpoints_changed();
        }
    }

    /// Return the active IME cursor area for OS candidate window positioning (`p7-wiring`).
    pub fn active_ime_cursor_area(&self) -> Option<Rect> {
        if !self.editing_cell {
            return None;
        }
        let idx = self.active_cell_index?;
        let cell = self.document.cells.get(idx)?;
        let rect = *self.cell_source_rects.read().get(&idx)?;
        let font = self.last_font.read().clone();
        self.cell_editors
            .read()
            .get(&cell.id)
            .and_then(|ed| ed.ime_cursor_area(rect, &font))
    }

    /// Active cell's `vscode-notebook-cell:` URI (for LSP / DAP routing).
    pub fn active_cell_uri(&self) -> Option<String> {
        self.active_cell_index
            .and_then(|idx| self.document.cell_uri(idx))
    }

    fn emit_structure_changed(&mut self) {
        self.pending_lsp_events
            .push(NotebookCellLspEvent::DidChangeStructure {
                notebook_uri: self.document.uri.clone(),
                version: (self.document.revision.min(i32::MAX as u64)) as i32,
                cell_count: self.document.cells.len(),
            });
    }

    fn emit_breakpoints_changed(&mut self) {
        let snapshot = self.breakpoints.snapshot(&self.document);
        self.pending_debug_requests
            .push(NotebookDebugRequest::BreakpointsChanged {
                notebook_uri: self.document.uri.clone(),
                breakpoints: snapshot,
            });
    }

    // --- Execution ---

    pub fn execute_cell(&mut self, index: usize) {
        let Some(kind) = self.document.cells.get(index).map(|cell| cell.kind) else {
            return;
        };
        if kind == CellKind::Markdown && self.active_cell_index == Some(index) {
            self.editing_cell = false;
        }
        if kind == CellKind::Code {
            if self.external_kernel.is_some() {
                self.request_execution(vec![index]);
            } else if let Some(cell) = self.document.cells.get_mut(index) {
                self.kernel.execute_cell(cell);
                self.document.mark_dirty();
            }
        }
        self.last_action = Some(NotebookAction::CellExecuted(index));
    }

    pub fn execute_active_cell(&mut self) {
        if let Some(idx) = self.active_cell_index {
            self.execute_cell(idx);
        }
    }

    pub fn execute_cells_above(&mut self, index: usize) {
        let limit = index.min(self.document.cells.len());
        if self.external_kernel.is_some() {
            let code: Vec<usize> = (0..limit)
                .filter(|&i| self.document.cells[i].kind == CellKind::Code)
                .collect();
            if !code.is_empty() {
                self.request_execution(code);
            }
        } else {
            for i in 0..limit {
                if self.document.cells[i].kind == CellKind::Code {
                    self.kernel.execute_cell(&mut self.document.cells[i]);
                    self.document.mark_dirty();
                }
            }
        }
        self.last_action = Some(NotebookAction::AllExecuted);
    }

    pub fn execute_cells_below(&mut self, index: usize) {
        let len = self.document.cells.len();
        if index >= len {
            return;
        }
        if self.external_kernel.is_some() {
            let code: Vec<usize> = (index..len)
                .filter(|&i| self.document.cells[i].kind == CellKind::Code)
                .collect();
            if !code.is_empty() {
                self.request_execution(code);
            }
        } else {
            for i in index..len {
                if self.document.cells[i].kind == CellKind::Code {
                    self.kernel.execute_cell(&mut self.document.cells[i]);
                    self.document.mark_dirty();
                }
            }
        }
        self.last_action = Some(NotebookAction::AllExecuted);
    }

    pub fn execute_all_cells(&mut self) {
        if self.external_kernel.is_some() {
            let code: Vec<usize> = self
                .document
                .cells
                .iter()
                .enumerate()
                .filter(|(_, cell)| cell.kind == CellKind::Code)
                .map(|(index, _)| index)
                .collect();
            self.request_execution(code);
        } else {
            self.kernel.execute_all(&mut self.document);
        }
        self.last_action = Some(NotebookAction::AllExecuted);
    }

    // --- Cell CRUD, Reorder, Split, Join ---

    pub fn add_code_cell(&mut self) -> usize {
        let insert_at = self
            .active_cell_index
            .map(|i| (i + 1).min(self.document.cells.len()));
        self.insert_cell_at(insert_at, CellKind::Code, "")
    }

    pub fn add_markdown_cell(&mut self) -> usize {
        let insert_at = self
            .active_cell_index
            .map(|i| (i + 1).min(self.document.cells.len()));
        self.insert_cell_at(insert_at, CellKind::Markdown, "")
    }

    pub fn insert_code_below(&mut self, index: usize) -> usize {
        let pos = (index + 1).min(self.document.cells.len());
        self.insert_cell_at(Some(pos), CellKind::Code, "")
    }

    pub fn insert_markdown_below(&mut self, index: usize) -> usize {
        let pos = (index + 1).min(self.document.cells.len());
        self.insert_cell_at(Some(pos), CellKind::Markdown, "")
    }

    pub fn insert_code_above(&mut self, index: usize) -> usize {
        let pos = index.min(self.document.cells.len());
        self.insert_cell_at(Some(pos), CellKind::Code, "")
    }

    fn insert_cell_at(
        &mut self,
        index: Option<usize>,
        kind: CellKind,
        source: &str,
    ) -> usize {
        let idx = self.document.add_cell(index, kind, source);
        if let Some(cell) = self.document.cells.get(idx) {
            let mut ed = self.build_cell_editor(cell);
            ed.set_primary_position(Position::new(0, 0));
            ed.is_focused = true;
            self.cell_editors.write().insert(cell.id.clone(), ed);
        }
        self.active_cell_index = Some(idx);
        self.editing_cell = true;
        self.last_action = Some(NotebookAction::CellAdded(idx));
        self.emit_structure_changed();
        idx
    }

    pub fn delete_cell(&mut self, index: usize) {
        if let Some(removed) = self.document.delete_cell(index) {
            self.cell_editors.write().remove(&removed.id);
            self.breakpoints.remove_cell(&removed.id);
            if self.document.cells.is_empty() {
                self.active_cell_index = None;
                self.editing_cell = false;
            } else if let Some(active) = self.active_cell_index {
                if active >= self.document.cells.len() {
                    self.active_cell_index = Some(self.document.cells.len() - 1);
                } else if active > index {
                    self.active_cell_index = Some(active - 1);
                }
            }
            self.last_action = Some(NotebookAction::CellDeleted(index));
            self.emit_structure_changed();
            self.emit_breakpoints_changed();
        }
    }

    pub fn move_cell_up(&mut self, index: usize) {
        if self.document.move_cell_up(index) {
            if self.active_cell_index == Some(index) {
                self.active_cell_index = Some(index - 1);
            } else if self.active_cell_index == Some(index - 1) {
                self.active_cell_index = Some(index);
            }
            self.last_action = Some(NotebookAction::CellMoved(index, index - 1));
            self.emit_structure_changed();
            self.emit_breakpoints_changed();
        }
    }

    pub fn move_cell_down(&mut self, index: usize) {
        if self.document.move_cell_down(index) {
            if self.active_cell_index == Some(index) {
                self.active_cell_index = Some(index + 1);
            } else if self.active_cell_index == Some(index + 1) {
                self.active_cell_index = Some(index);
            }
            self.last_action = Some(NotebookAction::CellMoved(index, index + 1));
            self.emit_structure_changed();
            self.emit_breakpoints_changed();
        }
    }

    /// Drag-and-drop cell reordering from `from_index` to `to_index`.
    pub fn reorder_cell(&mut self, from_index: usize, to_index: usize) -> bool {
        if !self.document.reorder_cell(from_index, to_index) {
            return false;
        }
        if let Some(active) = self.active_cell_index {
            self.active_cell_index = Some(if active == from_index {
                to_index
            } else if from_index < to_index && active > from_index && active <= to_index {
                active - 1
            } else if to_index < from_index && active >= to_index && active < from_index {
                active + 1
            } else {
                active
            });
        }
        self.last_action = Some(NotebookAction::CellMoved(from_index, to_index));
        self.emit_structure_changed();
        self.emit_breakpoints_changed();
        true
    }

    /// Split cell `index` at its embedded `EditorView`'s current cursor position.
    pub fn split_cell_at_cursor(&mut self, index: usize) -> Option<usize> {
        let cell = self.document.cells.get(index)?;
        let pos = self
            .cell_editors
            .read()
            .get(&cell.id)
            .map(EditorView::primary_position)
            .unwrap_or_else(|| {
                let lines = cell.source.split('\n').count();
                Position::new(lines / 2, 0)
            });
        self.split_cell_at(index, pos.line, pos.column)
    }

    /// Split cell `index` at explicit 0-based `(line, utf16_col)`.
    pub fn split_cell_at(
        &mut self,
        index: usize,
        line: usize,
        utf16_col: usize,
    ) -> Option<usize> {
        let orig_id = self.document.cells.get(index)?.id.clone();
        let new_idx = self.document.split_cell(index, line, utf16_col)?;
        let new_id = self.document.cells[new_idx].id.clone();
        self.breakpoints.split_cell(&orig_id, &new_id, line);
        self.cell_editors.write().remove(&orig_id);
        self.active_cell_index = Some(new_idx);
        self.editing_cell = true;
        self.last_action = Some(NotebookAction::CellSplit(index, new_idx));
        self.emit_structure_changed();
        self.emit_breakpoints_changed();
        Some(new_idx)
    }

    pub fn join_cell_with_below(&mut self, index: usize) -> bool {
        let Some(target_id) = self.document.cells.get(index).map(|c| c.id.clone()) else {
            return false;
        };
        if let Some((removed_id, upper_lines)) = self.document.join_cell_with_below(index) {
            self.cell_editors.write().remove(&removed_id);
            self.cell_editors.write().remove(&target_id);
            self.breakpoints
                .join_cells(&target_id, &removed_id, upper_lines);
            self.active_cell_index = Some(index);
            self.last_action = Some(NotebookAction::CellJoined(index));
            self.emit_structure_changed();
            self.emit_breakpoints_changed();
            true
        } else {
            false
        }
    }

    pub fn join_cell_with_above(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.document.cells.len() {
            return false;
        }
        self.join_cell_with_below(index - 1)
    }

    pub fn clear_cell_outputs(&mut self, index: usize) {
        if self.document.clear_cell_outputs(index) {
            self.last_action = Some(NotebookAction::OutputsCleared);
        }
    }

    pub fn clear_all_outputs(&mut self) {
        self.document.clear_all_outputs();
        self.last_action = Some(NotebookAction::OutputsCleared);
    }

    pub fn restart_kernel(&mut self) {
        self.kernel.restart();
        self.last_action = Some(NotebookAction::KernelRestarted);
    }

    // --- Debugging, Outline & Diff ---

    /// Toggle a 1-based DAP line breakpoint on cell `index`. Returns `true` if set.
    pub fn toggle_cell_breakpoint(&mut self, index: usize, line_one_based: usize) -> Option<bool> {
        let cell_id = self.document.cells.get(index)?.id.clone();
        let active = self.breakpoints.toggle(&cell_id, line_one_based);
        if let Some(ed) = self.cell_editors.write().get_mut(&cell_id) {
            let zero = line_one_based.saturating_sub(1);
            if active {
                ed.add_breakpoint(zero);
            } else {
                ed.remove_breakpoint(zero);
            }
        }
        self.emit_breakpoints_changed();
        Some(active)
    }

    /// Request debugging of code cell `index` (enqueues [`NotebookDebugRequest::DebugCell`]).
    pub fn debug_cell(&mut self, index: usize) -> bool {
        let Some(cell) = self.document.cells.get(index) else {
            return false;
        };
        if cell.kind != CellKind::Code {
            return false;
        }
        let cell_uri = notebook_cell_uri(&self.document.uri, &cell.id);
        let bps = self.breakpoints.lines_for_cell(&cell.id);
        self.pending_debug_requests
            .push(NotebookDebugRequest::DebugCell {
                notebook_uri: self.document.uri.clone(),
                cell_uri,
                cell_id: cell.id.clone(),
                cell_index: index,
                source: cell.source.clone(),
                language: self.document.language().to_string(),
                breakpoints: bps,
            });
        self.active_cell_index = Some(index);
        self.last_action = Some(NotebookAction::CellDebugRequested(index));
        true
    }

    /// Return the live notebook outline (Markdown headings + code symbols).
    pub fn outline(&self) -> Vec<NotebookOutlineEntry> {
        extract_notebook_outline(&self.document)
    }

    /// Jump selection & embedded editor cursor to an outline entry.
    pub fn jump_to_outline_entry(&mut self, entry: &NotebookOutlineEntry) {
        if entry.cell_index < self.document.cells.len() {
            self.active_cell_index = Some(entry.cell_index);
            let target_line = entry.line;
            let _ = self.with_cell_editor_mut(entry.cell_index, |ed| {
                ed.set_primary_position(Position::new(target_line, 0));
            });
            if let Some((_, rect)) = self
                .cell_card_rects
                .read()
                .iter()
                .find(|(idx, _)| *idx == entry.cell_index)
                .copied()
            {
                let next_scroll = (self.scroll_top + rect.min_y() - 48.0).max(0.0);
                if next_scroll.is_finite() {
                    self.scroll_top = next_scroll;
                }
            }
        }
    }

    /// Compute a cell-level diff view against `original`.
    pub fn diff_against(&self, original: &NotebookDocument) -> NotebookDiffView {
        NotebookDiffView::new(original, &self.document)
    }

    /// Toggle inline Notebook Diff mode comparing `baseline_document` vs `document`.
    pub fn toggle_diff_view(&mut self) {
        self.show_diff = !self.show_diff;
        if self.show_diff {
            self.diff_view = Some(NotebookDiffView::new(
                &self.baseline_document,
                &self.document,
            ));
        } else {
            self.diff_view = None;
        }
    }

    fn toggle_json_node(&mut self, cell_idx: usize, output_idx: usize, flat_row_idx: usize) {
        let Some(cell) = self.document.cells.get(cell_idx) else {
            return;
        };
        let Some(out) = cell.outputs.get(output_idx) else {
            return;
        };
        let data = match out {
            CellOutput::ExecuteResult { data, .. } | CellOutput::DisplayData { data, .. } => data,
            _ => return,
        };
        let Some(val) = data.get("application/json") else {
            return;
        };
        let parsed = match val {
            Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| val.clone()),
            other => other.clone(),
        };
        let rows = flatten_json_tree(&parsed, &cell.id, output_idx, &self.json_tree_state);
        if let Some(row) = rows.get(flat_row_idx) {
            if row.collapsible {
                self.json_tree_state
                    .toggle(&cell.id, output_idx, &row.path, row.depth);
            }
        }
    }

    fn cycle_output_mime(&mut self, cell_idx: usize, output_idx: usize) {
        let Some(cell) = self.document.cells.get(cell_idx) else {
            return;
        };
        let Some(out) = cell.outputs.get(output_idx) else {
            return;
        };
        let data = match out {
            CellOutput::ExecuteResult { data, .. } | CellOutput::DisplayData { data, .. } => data,
            _ => return,
        };
        let _ = self
            .renderer_registry
            .cycle_output_mime(&cell.id, output_idx, data);
    }

    fn cell_line_count(source: &str) -> usize {
        if source.is_empty() {
            1
        } else {
            source.split('\n').count().max(1)
        }
    }

    fn markdown_render_options(&self, theme: &WorkbenchThemeStyles) -> MarkdownRenderOptions<'_> {
        MarkdownRenderOptions {
            scroll_top: 0.0,
            padding: 8.0,
            scale_factor: 1.0,
            base_dir: self.document.path.as_deref().and_then(|p| p.parent()),
            color_theme: Some(&self.theme),
            monospace_font: None,
            hovered_point: None,
            default_foreground: Some(theme.editor_foreground),
            draw_scrollbar: false,
            clip_to_bounds: true,
            remote_images: None,
        }
    }

    fn measure_cell_source_height(
        &self,
        cell: &NotebookCell,
        is_editing: bool,
        src_w: f32,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
    ) -> f32 {
        let line_h = font.line_height.max(16.0);
        if cell.kind == CellKind::Markdown && !is_editing {
            let opts = self.markdown_render_options(theme);
            let is_dark = !self.theme.kind.is_light();
            return rich_markdown::measure_notebook_markdown(
                &cell.source,
                &cell.attachments,
                is_dark,
                src_w,
                theme,
                font,
                &opts,
                &self.image_cache,
            );
        }
        let src_lines = Self::cell_line_count(&cell.source) as f32;
        src_lines * line_h + 12.0
    }

    fn measure_cell_height(
        &self,
        cell: &NotebookCell,
        is_editing: bool,
        src_w: f32,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
    ) -> (f32, f32, f32) {
        let header_h = 26.0;
        let src_box_h = self.measure_cell_source_height(cell, is_editing, src_w, theme, font);
        let md_opts = self.markdown_render_options(theme);
        let out_h = renderer::measure_cell_outputs(
            cell,
            src_w,
            &self.renderer_registry,
            &self.json_tree_state,
            &self.image_cache,
            theme,
            font,
            &md_opts,
        );
        let out_total = if out_h > 0.0 { out_h + 6.0 } else { 0.0 };
        (src_box_h, out_h, header_h + src_box_h + out_total + 12.0)
    }

    fn compute_drop_target(&self, y: f32) -> usize {
        let cards = self.cell_card_rects.read();
        if cards.is_empty() {
            return 0;
        }
        for &(idx, rect) in cards.iter() {
            let mid = rect.min_y() + rect.height() * 0.5;
            if y < mid {
                return idx;
            }
        }
        self.document.cells.len().saturating_sub(1)
    }
}

impl View for NotebookEditorView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive()
            || !font.is_finite()
            || !(bounds.min_y() + 36.0).is_finite()
        {
            return;
        }
        *self.last_font.write() = font.clone();
        self.prune_stale_editors();
        let mut targets = Vec::new();
        let mut src_rects = HashMap::new();
        let mut card_rects = Vec::with_capacity(self.document.cells.len());
        let mut html_frames = Vec::new();

        // Outer background
        scene.push_quad(Quad::new(bounds).with_background(theme.editor_background));

        // 1. Top Toolbar (36px)
        let toolbar_h = 36.0f32.min(bounds.height());
        let toolbar_rect =
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), toolbar_h);
        scene.push_quad(
            Quad::new(toolbar_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let mut toolbar_buttons: Vec<(&str, NotebookClickTarget)> = vec![
            ("Run All", NotebookClickTarget::RunAll),
            ("+ Code", NotebookClickTarget::AddCode),
            ("+ Markdown", NotebookClickTarget::AddMarkdown),
            ("Clear Outputs", NotebookClickTarget::ClearOutputs),
            ("Restart Kernel", NotebookClickTarget::RestartKernel),
            ("Outline", NotebookClickTarget::ToggleOutline),
            ("Diff", NotebookClickTarget::ToggleDiff),
        ];
        if self.can_interrupt() {
            toolbar_buttons.insert(1, ("Interrupt", NotebookClickTarget::Interrupt));
        }

        let mut btn_x = bounds.min_x() + 10.0;
        let btn_y = bounds.min_y() + 6.0;
        let btn_h = (toolbar_h - 12.0).max(18.0);

        for (label, target) in &toolbar_buttons {
            let btn_w = (font.text_width(label) + 14.0).max(48.0);
            if btn_x + btn_w > bounds.max_x() - 10.0 {
                break;
            }
            let rect = Rect::from_xywh(btn_x, btn_y, btn_w, btn_h);
            let is_toggled = (*target == NotebookClickTarget::ToggleOutline && self.show_outline)
                || (*target == NotebookClickTarget::ToggleDiff && self.show_diff);
            scene.push_quad(
                Quad::new(rect)
                    .with_background(if is_toggled {
                        theme.command_palette_selected_bg
                    } else {
                        theme.tab_inactive_bg
                    })
                    .with_border(theme.panel_border, 1.0)
                    .with_corner_radius(3.0),
            );
            let text_y = btn_y + (btn_h - font.line_height) / 2.0;
            scene.push_text(GlyphRun::new(
                (*label).to_string(),
                Point::new(btn_x + 7.0, text_y),
                rect,
                theme.editor_foreground,
                font.font_size * 0.88,
            ));
            if let Some(clipped) = rect.intersect(&toolbar_rect) {
                targets.push((clipped, *target));
            }
            btn_x += btn_w + 5.0;
        }

        // Right-aligned kernel picker
        let kernel_label = match &self.external_kernel {
            Some(kernel) => kernel.label.clone(),
            None => format!("{} (#{})", self.kernel.label, self.kernel.execution_counter),
        };
        let kernel_w = font.text_width(&kernel_label) + 12.0;
        if bounds.max_x() - kernel_w > btn_x + 8.0 {
            let kx = bounds.max_x() - kernel_w - 8.0;
            let ky = bounds.min_y() + (toolbar_h - font.line_height) / 2.0;
            targets.push((
                Rect::from_xywh(kx - 4.0, btn_y, kernel_w + 8.0, btn_h),
                NotebookClickTarget::SelectKernel,
            ));
            scene.push_text(GlyphRun::new(
                kernel_label,
                Point::new(kx, ky),
                Rect::from_xywh(kx, ky, kernel_w, font.line_height),
                theme.editor_line_number,
                font.font_size * 0.85,
            ));
        }

        let content_y = bounds.min_y() + toolbar_h;
        let content_h = (bounds.height() - toolbar_h).max(0.0);

        // Optional inline Diff View mode
        if self.show_diff {
            let diff_rect = Rect::from_xywh(bounds.min_x(), content_y, bounds.width(), content_h);
            if let Some(ref dv) = self.diff_view {
                dv.render(diff_rect, theme, font, scene);
            } else {
                let dv = NotebookDiffView::new(&self.baseline_document, &self.document);
                dv.render(diff_rect, theme, font, scene);
            }
            *self.hit_targets.write() = targets;
            return;
        }

        // Optional Notebook Outline side drawer
        let outline_w = if self.show_outline && bounds.width() >= 420.0 {
            210.0f32
        } else {
            0.0
        };
        if outline_w > 0.0 {
            let outline_rect = Rect::from_xywh(
                bounds.max_x() - outline_w,
                content_y,
                outline_w,
                content_h,
            );
            scene.push_finite_quad(
                Quad::new(outline_rect)
                    .with_background(theme.panel_bg)
                    .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 0.0, 1.0)),
            );
            scene.push_clip(outline_rect);
            let entries = self.outline();
            let row_h = font.line_height.max(16.0) + 4.0;
            scene.push_finite_text(GlyphRun::new(
                format!("OUTLINE ({})", entries.len()),
                Point::new(outline_rect.min_x() + 10.0, outline_rect.min_y() + 6.0),
                Rect::from_xywh(outline_rect.min_x() + 10.0, outline_rect.min_y() + 6.0, outline_w - 20.0, row_h),
                theme.editor_line_number,
                font.font_size * 0.78,
            ));
            for (eidx, entry) in entries.iter().enumerate() {
                let ey = outline_rect.min_y() + 26.0 + eidx as f32 * row_h;
                if ey > outline_rect.max_y() {
                    break;
                }
                let indent = (entry.level.saturating_sub(1) as f32 * 10.0).min(50.0);
                let row_rect = Rect::from_xywh(outline_rect.min_x() + 4.0, ey, outline_w - 8.0, row_h);
                scene.push_finite_text(GlyphRun::new(
                    format!("[{}] {}", entry.kind.badge(), entry.label),
                    Point::new(outline_rect.min_x() + 10.0 + indent, ey + 2.0),
                    Rect::from_xywh(
                        outline_rect.min_x() + 10.0 + indent,
                        ey + 2.0,
                        (outline_w - 18.0 - indent).max(16.0),
                        row_h,
                    ),
                    theme.editor_foreground,
                    font.font_size * 0.82,
                ));
                if let Some(clipped) = row_rect.intersect(&outline_rect) {
                    targets.push((clipped, NotebookClickTarget::OutlineItem(eidx)));
                }
            }
            scene.pop_clip();
        }

        // 2. Scrollable Cell Body
        let body_rect = Rect::from_xywh(
            bounds.min_x(),
            content_y,
            (bounds.width() - outline_w).max(0.0),
            content_h,
        );

        let line_h = font.line_height.max(16.0);
        let cell_gap = 10.0f32;
        let pad_x = 12.0f32;
        let pad_y = 10.0f32;

        let card_x = body_rect.min_x() + pad_x;
        let card_w = (body_rect.width() - pad_x * 2.0).max(60.0);
        let src_w = (card_w - 16.0).max(20.0);

        let mut total_h = pad_y;
        let mut cell_heights = Vec::with_capacity(self.document.cells.len());
        for (idx, cell) in self.document.cells.iter().enumerate() {
            let is_editing = self.active_cell_index == Some(idx) && self.editing_cell;
            let (src_h, out_h, card_h) =
                self.measure_cell_height(cell, is_editing, src_w, theme, font);
            cell_heights.push((src_h, out_h, card_h));
            total_h += card_h + cell_gap;
        }
        total_h += pad_y;

        *self.last_content_height.write() = total_h;
        *self.last_viewport_height.write() = body_rect.height();

        let max_scroll = (total_h - body_rect.height()).max(0.0);
        let max_scroll = if max_scroll.is_finite() { max_scroll } else { 0.0 };
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top
        } else {
            0.0
        };
        let clamped_scroll = safe_scroll.clamp(0.0, max_scroll);

        scene.push_clip(body_rect);

        let is_dark = !self.theme.kind.is_light();
        let md_opts = self.markdown_render_options(theme);
        let mut cur_y = body_rect.min_y() + pad_y - clamped_scroll;

        for (idx, cell) in self.document.cells.iter().enumerate() {
            let (src_box_h, out_box_h, card_h) = cell_heights[idx];
            let card_rect = Rect::from_xywh(card_x, cur_y, card_w, card_h);
            card_rects.push((idx, card_rect));

            // Drag-and-drop insertion indicator line
            if let Some(drag) = self.drag_state {
                if drag.drop_target_index == idx && drag.source_index != idx {
                    let bar_y = if drag.source_index < idx {
                        card_rect.max_y() + 3.0
                    } else {
                        card_rect.min_y() - 5.0
                    };
                    scene.push_finite_quad(
                        Quad::new(Rect::from_xywh(card_x, bar_y, card_w, 3.0))
                            .with_background(theme.focus_border),
                    );
                }
            }

            // Skip cells completely outside viewport
            if card_rect.max_y() >= body_rect.min_y() && card_rect.min_y() <= body_rect.max_y() {
                let is_active = self.active_cell_index == Some(idx);
                let is_editing_this = is_active && self.editing_cell;
                let border_color = if is_active {
                    theme.focus_border
                } else {
                    theme.chrome.notebook_cell_border
                };
                let card_bg = if is_active {
                    theme.chrome.notebook_selected_cell_bg
                } else {
                    theme.tab_inactive_bg
                };

                // Card background + border
                scene.push_quad(
                    Quad::new(card_rect)
                        .with_background(card_bg)
                        .with_border(border_color, if is_active { 1.5 } else { 1.0 })
                        .with_corner_radius(4.0),
                );

                // Register CellBody BEFORE per-cell buttons (scanned in reverse on MouseDown)
                if let Some(clipped_card) = card_rect.intersect(&body_rect) {
                    targets.push((clipped_card, NotebookClickTarget::CellBody(idx)));
                }

                // Header row (26px)
                let header_h = 26.0f32;
                let header_rect = Rect::from_xywh(card_x, cur_y, card_w, header_h);
                scene.push_quad(
                    Quad::new(header_rect)
                        .with_background(theme.panel_bg)
                        .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
                );

                // Drag handle `::`
                let drag_rect = Rect::from_xywh(card_x + 2.0, cur_y + 2.0, 18.0, header_h - 4.0);
                let header_text_y = cur_y + (header_h - font.line_height) / 2.0;
                scene.push_text(GlyphRun::new(
                    "::".to_string(),
                    Point::new(card_x + 5.0, header_text_y),
                    drag_rect,
                    theme.editor_line_number,
                    font.font_size * 0.85,
                ));
                if let Some(clipped_drag) = drag_rect.intersect(&body_rect) {
                    targets.push((clipped_drag, NotebookClickTarget::DragHandle(idx)));
                }

                let badge_text = match cell.kind {
                    CellKind::Code => {
                        if cell.is_executing {
                            "[*]".to_string()
                        } else if let Some(n) = cell.execution_count {
                            format!("[{n}]")
                        } else {
                            "[ ]".to_string()
                        }
                    }
                    CellKind::Markdown => "[MD]".to_string(),
                    CellKind::Raw => "[RAW]".to_string(),
                };
                scene.push_text(GlyphRun::new(
                    badge_text,
                    Point::new(card_x + 22.0, header_text_y),
                    Rect::from_xywh(card_x + 22.0, header_text_y, 46.0, font.line_height),
                    if is_active {
                        theme.editor_line_number_active
                    } else {
                        theme.editor_line_number
                    },
                    font.font_size * 0.88,
                ));

                let kind_label = match cell.kind {
                    CellKind::Code => "Code",
                    CellKind::Markdown => "Markdown",
                    CellKind::Raw => "Raw",
                };
                scene.push_text(GlyphRun::new(
                    kind_label.to_string(),
                    Point::new(card_x + 68.0, header_text_y),
                    Rect::from_xywh(card_x + 68.0, header_text_y, 70.0, font.line_height),
                    theme.editor_line_number,
                    font.font_size * 0.82,
                ));

                // Per-cell toolbar buttons (drawn right-to-left; rightmost = highest priority)
                let cell_buttons: &[(&str, NotebookClickTarget)] = &[
                    ("Above", NotebookClickTarget::RunAbove(idx)),
                    ("Below", NotebookClickTarget::RunBelow(idx)),
                    ("+MD", NotebookClickTarget::InsertMarkdownBelow(idx)),
                    ("+Code", NotebookClickTarget::InsertCodeBelow(idx)),
                    ("Debug", NotebookClickTarget::DebugCell(idx)),
                    ("Clear", NotebookClickTarget::ClearCellOutput(idx)),
                    ("Join", NotebookClickTarget::JoinBelow(idx)),
                    ("Split", NotebookClickTarget::SplitCell(idx)),
                    ("Run", NotebookClickTarget::RunCell(idx)),
                    ("Up", NotebookClickTarget::MoveCellUp(idx)),
                    ("Down", NotebookClickTarget::MoveCellDown(idx)),
                    ("Delete", NotebookClickTarget::DeleteCell(idx)),
                ];
                let mut bx = card_rect.max_x() - 6.0;
                let by = cur_y + 3.0;
                let bh = (header_h - 6.0).max(16.0);
                for (lbl, tgt) in cell_buttons.iter().rev() {
                    let bw = (font.text_width(lbl) + 8.0).max(26.0);
                    bx -= bw;
                    if bx <= card_x + 136.0 {
                        break;
                    }
                    let brect = Rect::from_xywh(bx, by, bw, bh);
                    scene.push_quad(
                        Quad::new(brect)
                            .with_background(theme.tab_active_bg)
                            .with_border(theme.panel_border, 1.0)
                            .with_corner_radius(2.0),
                    );
                    scene.push_text(GlyphRun::new(
                        (*lbl).to_string(),
                        Point::new(bx + 4.0, by + (bh - font.line_height) / 2.0),
                        brect,
                        theme.editor_foreground,
                        font.font_size * 0.78,
                    ));
                    if let Some(clipped) = brect.intersect(&body_rect) {
                        targets.push((clipped, *tgt));
                    }
                    bx -= 3.0;
                }

                // Source area
                let src_rect = Rect::from_xywh(
                    card_x + 8.0,
                    cur_y + header_h + 4.0,
                    src_w,
                    src_box_h,
                );
                src_rects.insert(idx, src_rect);
                scene.push_quad(
                    Quad::new(src_rect)
                        .with_background(theme.editor_background)
                        .with_border(theme.panel_border, 1.0)
                        .with_corner_radius(3.0),
                );

                if cell.kind == CellKind::Markdown && !is_editing_this {
                    if cell.source.trim().is_empty() {
                        scene.push_text(GlyphRun::new(
                            "Double-click or press Enter to edit Markdown".to_string(),
                            Point::new(src_rect.min_x() + 8.0, src_rect.min_y() + 6.0),
                            Rect::from_xywh(
                                src_rect.min_x() + 8.0,
                                src_rect.min_y() + 6.0,
                                (src_rect.width() - 16.0).max(10.0),
                                line_h,
                            ),
                            theme.chrome.description_fg,
                            font.font_size,
                        ));
                    } else {
                        rich_markdown::render_notebook_markdown(
                            &cell.source,
                            &cell.attachments,
                            is_dark,
                            src_rect,
                            theme,
                            font,
                            &md_opts,
                            &self.image_cache,
                            scene,
                        );
                    }
                } else {
                    // Render via embedded real `EditorView` (cursor, selection, syntax, IME, gutter/breakpoints)
                    self.ensure_cell_editor_synced(cell);
                    let inner_ed_rect = Rect::from_xywh(
                        src_rect.min_x() + 2.0,
                        src_rect.min_y() + 4.0,
                        (src_rect.width() - 4.0).max(8.0),
                        (src_rect.height() - 6.0).max(line_h),
                    );
                    let mut editors = self.cell_editors.write();
                    if let Some(ed) = editors.get_mut(&cell.id) {
                        ed.is_focused = is_editing_this;
                        ed.scroll_top = 0.0;
                        ed.render(inner_ed_rect, theme, font, scene);
                    }
                }

                // Rich MIME Output area
                if out_box_h > 0.0 {
                    let out_y = src_rect.max_y() + 6.0;
                    let out_rect = Rect::from_xywh(
                        card_x + 8.0,
                        out_y,
                        (card_w - 16.0).max(20.0),
                        out_box_h,
                    );
                    renderer::render_cell_outputs(
                        idx,
                        cell,
                        out_rect,
                        body_rect,
                        &self.renderer_registry,
                        &self.json_tree_state,
                        &self.image_cache,
                        theme,
                        font,
                        &md_opts,
                        scene,
                        &mut targets,
                        &mut html_frames,
                    );
                }
            }

            cur_y += card_h + cell_gap;
        }

        scene.pop_clip();
        *self.hit_targets.write() = targets;
        *self.cell_source_rects.write() = src_rects;
        *self.cell_card_rects.write() = card_rects;
        *self.last_html_frames.write() = html_frames;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if self.show_diff {
            if let InputEvent::ScrollWheel(_) = event {
                if let Some(ref mut dv) = self.diff_view {
                    let diff_rect = Rect::from_xywh(
                        bounds.min_x(),
                        bounds.min_y() + 36.0,
                        bounds.width(),
                        (bounds.height() - 36.0).max(0.0),
                    );
                    return dv.handle_event(event, diff_rect);
                }
            }
        }

        match event {
            InputEvent::MouseDown(mouse) => {
                if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let hit = {
                    let targets = self.hit_targets.read();
                    targets
                        .iter()
                        .rev()
                        .find(|(rect, _)| rect.contains(mouse.position))
                        .map(|(_, target)| *target)
                };
                let Some(target) = hit else {
                    return EventResult::Ignored;
                };
                match target {
                    NotebookClickTarget::Interrupt => self.request_interrupt(),
                    NotebookClickTarget::SelectKernel => {
                        self.pending_request = Some(NotebookRequest::SelectKernel);
                    }
                    NotebookClickTarget::RunAll => self.execute_all_cells(),
                    NotebookClickTarget::AddCode => {
                        self.add_code_cell();
                    }
                    NotebookClickTarget::AddMarkdown => {
                        self.add_markdown_cell();
                    }
                    NotebookClickTarget::ClearOutputs => self.clear_all_outputs(),
                    NotebookClickTarget::RestartKernel => self.restart_kernel(),
                    NotebookClickTarget::ToggleOutline => {
                        self.show_outline = !self.show_outline;
                    }
                    NotebookClickTarget::ToggleDiff => {
                        self.toggle_diff_view();
                    }
                    NotebookClickTarget::OutlineItem(eidx) => {
                        let entries = self.outline();
                        if let Some(entry) = entries.get(eidx) {
                            self.jump_to_outline_entry(entry);
                        }
                    }
                    NotebookClickTarget::DragHandle(idx) => {
                        self.active_cell_index = Some(idx);
                        self.editing_cell = false;
                        self.drag_state = Some(CellDragState {
                            source_index: idx,
                            drop_target_index: idx,
                            current_y: mouse.position.y,
                        });
                    }
                    NotebookClickTarget::RunCell(idx) => {
                        self.active_cell_index = Some(idx);
                        self.execute_cell(idx);
                    }
                    NotebookClickTarget::RunAbove(idx) => self.execute_cells_above(idx),
                    NotebookClickTarget::RunBelow(idx) => self.execute_cells_below(idx),
                    NotebookClickTarget::InsertCodeBelow(idx) => {
                        self.insert_code_below(idx);
                    }
                    NotebookClickTarget::InsertMarkdownBelow(idx) => {
                        self.insert_markdown_below(idx);
                    }
                    NotebookClickTarget::SplitCell(idx) => {
                        self.split_cell_at_cursor(idx);
                    }
                    NotebookClickTarget::JoinBelow(idx) => {
                        self.join_cell_with_below(idx);
                    }
                    NotebookClickTarget::JoinAbove(idx) => {
                        self.join_cell_with_above(idx);
                    }
                    NotebookClickTarget::ClearCellOutput(idx) => {
                        self.clear_cell_outputs(idx);
                    }
                    NotebookClickTarget::DebugCell(idx) => {
                        self.debug_cell(idx);
                    }
                    NotebookClickTarget::MoveCellUp(idx) => self.move_cell_up(idx),
                    NotebookClickTarget::MoveCellDown(idx) => self.move_cell_down(idx),
                    NotebookClickTarget::DeleteCell(idx) => self.delete_cell(idx),
                    NotebookClickTarget::ToggleJsonNode(cidx, oidx, ridx) => {
                        self.toggle_json_node(cidx, oidx, ridx);
                    }
                    NotebookClickTarget::PickOutputMime(cidx, oidx) => {
                        self.cycle_output_mime(cidx, oidx);
                    }
                    NotebookClickTarget::CellBody(idx) => {
                        let ts_ms = self.created_at.elapsed().as_millis() as u64;
                        let tracked =
                            self.click_tracker
                                .register_click(mouse.button, mouse.position, ts_ms);
                        let click_count = tracked.max(mouse.click_count);
                        let Some((kind, is_empty, end_pos)) = self
                            .document
                            .cells
                            .get(idx)
                            .map(|c| (c.kind, c.source.trim().is_empty(), end_position_of(&c.source)))
                        else {
                            return EventResult::Consumed;
                        };
                        let already_editing = self.active_cell_index == Some(idx) && self.editing_cell;
                        self.active_cell_index = Some(idx);

                        if kind == CellKind::Markdown && !already_editing {
                            if click_count >= 2 || is_empty {
                                self.editing_cell = true;
                                let _ = self.with_cell_editor_mut(idx, |ed| {
                                    ed.is_focused = true;
                                    ed.set_primary_position(end_pos);
                                });
                            } else {
                                self.editing_cell = false;
                            }
                        } else {
                            self.editing_cell = true;
                            let src_rect = self.cell_source_rects.read().get(&idx).copied();
                            let _ = self.with_cell_editor_mut(idx, |ed| {
                                ed.is_focused = true;
                                if let Some(sr) = src_rect {
                                    if sr.contains(mouse.position) {
                                        let inner = Rect::from_xywh(
                                            sr.min_x() + 2.0,
                                            sr.min_y() + 4.0,
                                            (sr.width() - 4.0).max(8.0),
                                            (sr.height() - 6.0).max(16.0),
                                        );
                                        let _ = ed.handle_event(event, inner);
                                    } else {
                                        ed.set_primary_position(end_pos);
                                    }
                                } else {
                                    ed.set_primary_position(end_pos);
                                }
                            });
                        }
                    }
                }
                EventResult::Consumed
            }
            InputEvent::MouseMove(mv) => {
                if let Some(mut drag) = self.drag_state {
                    if mv.position.y.is_finite() {
                        drag.current_y = mv.position.y;
                        drag.drop_target_index = self.compute_drop_target(mv.position.y);
                        self.drag_state = Some(drag);
                    }
                    return EventResult::Consumed;
                }
                if self.editing_cell {
                    if let Some(idx) = self.active_cell_index {
                        let sr = self.cell_source_rects.read().get(&idx).copied();
                        if let Some(sr) = sr {
                            if let Some(res) =
                                self.with_cell_editor_mut(idx, |ed| ed.handle_event(event, sr))
                            {
                                return res;
                            }
                        }
                    }
                }
                EventResult::Ignored
            }
            InputEvent::MouseUp(_) => {
                if let Some(drag) = self.drag_state.take() {
                    if drag.source_index != drag.drop_target_index {
                        self.reorder_cell(drag.source_index, drag.drop_target_index);
                    }
                    return EventResult::Consumed;
                }
                if self.editing_cell {
                    if let Some(idx) = self.active_cell_index {
                        let sr = self.cell_source_rects.read().get(&idx).copied();
                        if let Some(sr) = sr {
                            if let Some(res) =
                                self.with_cell_editor_mut(idx, |ed| ed.handle_event(event, sr))
                            {
                                return res;
                            }
                        }
                    }
                }
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.is_finite_positive()
                    || !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let raw_total_h = *self.last_content_height.read();
                let total_h = if raw_total_h.is_finite() {
                    raw_total_h.max(0.0)
                } else {
                    0.0
                };
                let raw_vp = *self.last_viewport_height.read();
                let safe_vp = if raw_vp.is_finite() { raw_vp } else { 0.0 };
                let viewport_h = safe_vp.max((bounds.height() - 36.0).max(0.0));
                let max_scroll = (total_h - viewport_h).max(0.0);
                let max_scroll = if max_scroll.is_finite() { max_scroll } else { 0.0 };
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top
                } else {
                    0.0
                };
                if !scroll.delta_y.is_finite() {
                    self.scroll_top = safe_scroll.clamp(0.0, max_scroll);
                    return EventResult::Ignored;
                }
                let raw = safe_scroll - scroll.delta_y;
                self.scroll_top = if raw.is_nan() {
                    0.0
                } else {
                    raw.clamp(0.0, max_scroll)
                };
                EventResult::Consumed
            }
            InputEvent::ImePreedit { .. } | InputEvent::ImeCommit(_) | InputEvent::ImeDisabled => {
                if self.editing_cell {
                    if let Some(idx) = self.active_cell_index {
                        let sr = self
                            .cell_source_rects
                            .read()
                            .get(&idx)
                            .copied()
                            .unwrap_or(bounds);
                        if let Some(res) = self.with_cell_editor_mut(idx, |ed| {
                            ed.is_focused = true;
                            ed.handle_event(event, sr)
                        }) {
                            return res;
                        }
                    }
                }
                EventResult::Ignored
            }
            InputEvent::KeyDown(key) => {
                // Shift+Enter: commit/run active cell & advance
                if key.key == KeyCode::Enter && key.modifiers.shift {
                    if let Some(idx) = self.active_cell_index {
                        self.execute_cell(idx);
                        if idx + 1 < self.document.cells.len() {
                            self.active_cell_index = Some(idx + 1);
                            if self.document.cells[idx + 1].kind == CellKind::Markdown {
                                self.editing_cell = false;
                            }
                        } else {
                            self.editing_cell = false;
                        }
                        return EventResult::Consumed;
                    }
                    return EventResult::Ignored;
                }

                // Ctrl+Enter: commit/run active cell in place
                if key.key == KeyCode::Enter && key.modifiers.ctrl {
                    if let Some(idx) = self.active_cell_index {
                        self.execute_cell(idx);
                        return EventResult::Consumed;
                    }
                    return EventResult::Ignored;
                }

                // Ctrl+Shift+- : split active cell at cursor (VS Code / JupyterLab shortcut)
                if key.modifiers.ctrl
                    && key.modifiers.shift
                    && matches!(key.key, KeyCode::Char('-') | KeyCode::Char('_'))
                {
                    if let Some(idx) = self.active_cell_index {
                        self.split_cell_at_cursor(idx);
                        return EventResult::Consumed;
                    }
                }

                if self.editing_cell {
                    let Some(idx) = self.active_cell_index else {
                        return EventResult::Ignored;
                    };
                    if key.key == KeyCode::Escape {
                        self.editing_cell = false;
                        return EventResult::Consumed;
                    }
                    let sr = self
                        .cell_source_rects
                        .read()
                        .get(&idx)
                        .copied()
                        .unwrap_or(bounds);
                    if let Some(res) = self.with_cell_editor_mut(idx, |ed| {
                        ed.is_focused = true;
                        ed.handle_event(event, sr)
                    }) {
                        return res;
                    }
                } else {
                    match key.key {
                        KeyCode::ArrowUp => {
                            if let Some(idx) = self.active_cell_index {
                                if idx > 0 {
                                    self.active_cell_index = Some(idx - 1);
                                }
                            } else if !self.document.cells.is_empty() {
                                self.active_cell_index = Some(0);
                            }
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowDown => {
                            if let Some(idx) = self.active_cell_index {
                                if idx + 1 < self.document.cells.len() {
                                    self.active_cell_index = Some(idx + 1);
                                }
                            } else if !self.document.cells.is_empty() {
                                self.active_cell_index = Some(0);
                            }
                            return EventResult::Consumed;
                        }
                        KeyCode::Enter if self.active_cell_index.is_some() => {
                            self.editing_cell = true;
                            if let Some(idx) = self.active_cell_index {
                                let _ = self.with_cell_editor_mut(idx, |ed| {
                                    ed.is_focused = true;
                                });
                            }
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }
                EventResult::Ignored
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseEvent, MouseMoveEvent, ScrollEvent, Size};

    #[test]
    fn test_external_kernel_queues_code_cells_instead_of_running_them() {
        let mut view = NotebookEditorView::default();
        view.document.cells = vec![NotebookCell::markdown("# t"), NotebookCell::code("1")];
        view.external_kernel = Some(ExternalKernel {
            id: "ext".to_string(),
            label: "Extension Kernel".to_string(),
        });
        view.execute_all_cells();
        view.execute_cell(1);
        assert_eq!(
            view.take_request(),
            Some(NotebookRequest::Execute(vec![1, 1]))
        );
        assert!(view.document.cells[1].outputs.is_empty());
        assert_eq!(view.take_request(), None);

        view.request_interrupt();
        assert_eq!(view.take_request(), None);
        view.document.cells[1].is_executing = true;
        view.request_interrupt();
        assert_eq!(view.take_request(), Some(NotebookRequest::Interrupt));
    }

    #[test]
    fn test_ipynb_parse_and_roundtrip_with_attachments_and_outputs() {
        let raw_ipynb = r##"{
            "cells": [
                {
                    "id": "md-attach-1",
                    "cell_type": "markdown",
                    "metadata": { "tags": ["intro"] },
                    "attachments": {
                        "diagram.png": {
                            "image/png": "iVBORw0KGgo="
                        }
                    },
                    "source": ["# Title\n", "![diag](attachment:diagram.png)"]
                },
                {
                    "id": "cell-code-1",
                    "cell_type": "code",
                    "execution_count": 2,
                    "metadata": { "collapsed": false },
                    "outputs": [
                        {
                            "output_type": "stream",
                            "name": "stdout",
                            "text": ["hello\n", "world"]
                        },
                        {
                            "output_type": "execute_result",
                            "execution_count": 2,
                            "data": { "text/plain": ["42"] },
                            "metadata": {}
                        },
                        {
                            "output_type": "display_data",
                            "data": { "text/plain": "chart" },
                            "metadata": {}
                        },
                        {
                            "output_type": "error",
                            "ename": "ZeroDivisionError",
                            "evalue": "division by zero",
                            "traceback": ["line 1"]
                        }
                    ],
                    "source": "x = 40 + 2\nprint('hello')"
                }
            ],
            "metadata": {
                "kernelspec": { "name": "python3", "language": "python", "display_name": "Python 3" },
                "language_info": { "name": "python" }
            },
            "nbformat": 4,
            "nbformat_minor": 5
        }"##;

        let doc = NotebookDocument::from_ipynb_json("file:///tmp/demo.ipynb", raw_ipynb).unwrap();
        assert!(!doc.is_dirty);
        assert_eq!(doc.language(), "python");
        assert_eq!(doc.cells.len(), 2);
        assert_eq!(
            doc.cells[0].attachments["diagram.png"]["image/png"],
            json!("iVBORw0KGgo=")
        );
        assert_eq!(doc.cells[0].metadata["tags"][0], "intro");
        assert_eq!(doc.cells[1].execution_count, Some(2));
        assert_eq!(doc.cells[1].outputs.len(), 4);

        let saved_json = doc.to_ipynb_json().unwrap();
        let saved_val: Value = serde_json::from_str(&saved_json).unwrap();
        assert_eq!(
            saved_val["cells"][0]["attachments"]["diagram.png"]["image/png"],
            "iVBORw0KGgo="
        );
        // Code cell with no attachments omits empty `attachments` field
        assert!(saved_val["cells"][1].get("attachments").is_none());

        let reparsed =
            NotebookDocument::from_ipynb_json("file:///tmp/demo.ipynb", &saved_json).unwrap();
        assert_eq!(reparsed.cells[0].attachments, doc.cells[0].attachments);
        assert_eq!(reparsed.cells[1].outputs.len(), 4);
    }

    #[test]
    fn test_embedded_editor_cursor_selection_undo_redo_snippets_and_lsp_events() {
        let mut doc = NotebookDocument::new("file:///tmp/edit.ipynb");
        doc.cells = vec![NotebookCell::code("alpha = 1\nbeta = 2")];
        let mut view = NotebookEditorView::new(doc).with_kernel_backend(Box::new(MockKernelBackend::new()));
        let init_events = view.take_lsp_sync_events();
        assert!(matches!(
            init_events.first(),
            Some(NotebookCellLspEvent::DidOpenNotebook { .. })
        ));
        assert!(view
            .active_cell_uri()
            .unwrap()
            .starts_with("vscode-notebook-cell:"));

        // Move cursor to middle of line 0 (`alpha`) instead of append-only end!
        view.editing_cell = true;
        view.with_cell_editor_mut(0, |ed| {
            ed.set_primary_position(Position::new(0, 5));
            ed.insert_text("_v2");
        });
        assert_eq!(view.document.cells[0].source, "alpha_v2 = 1\nbeta = 2");
        assert!(view
            .take_lsp_sync_events()
            .iter()
            .any(|e| matches!(e, NotebookCellLspEvent::DidChangeCellText { .. })));

        // Transactional undo/redo inside embedded EditorView
        view.with_cell_editor_mut(0, |ed| assert!(ed.undo()));
        assert_eq!(view.document.cells[0].source, "alpha = 1\nbeta = 2");
        view.with_cell_editor_mut(0, |ed| assert!(ed.redo()));
        assert_eq!(view.document.cells[0].source, "alpha_v2 = 1\nbeta = 2");

        // Snippet expansion inside cell EditorView
        view.with_cell_editor_mut(0, |ed| {
            ed.set_primary_position(Position::new(1, 8));
            assert!(ed.insert_snippet_at("\nprint(${1:val})", None));
        });
        assert!(view.document.cells[0].source.contains("print(val)"));

        // IME commit inside cell EditorView
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let res = view.handle_event(&InputEvent::ImeCommit("日本語".to_string()), bounds);
        assert_eq!(res, EventResult::Consumed);
        assert!(view.document.cells[0].source.contains("日本語"));
    }

    #[test]
    fn test_notebook_split_join_drag_reorder_outline_diff_and_debug() {
        let mut doc = NotebookDocument::new("file:///tmp/ops.ipynb");
        doc.cells = vec![
            NotebookCell::markdown("# Section One\nInline $E = mc^2$\n\n$$\n\\sum_{i=1}^{n} x_i\n$$\n\n```mermaid\ngraph LR\nA[In] --> B[Out]\n```"),
            NotebookCell::code("def compute(x):\n    y = x + 1\n    return y"),
        ];
        let mut view = NotebookEditorView::new(doc).with_kernel_backend(Box::new(MockKernelBackend::new()));
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Section One"));
        assert!(scene.contains_text("Mermaid Diagram"));
        assert!(!scene.images().is_empty(), "Mermaid SVG should rasterize to GPU image");

        // Toggle breakpoint on line 2 (1-based) of cell 1 and request debug_cell
        assert_eq!(view.toggle_cell_breakpoint(1, 2), Some(true));
        assert!(view.debug_cell(1));
        let dbg_reqs = view.take_debug_requests();
        assert!(dbg_reqs.iter().any(|r| matches!(
            r,
            NotebookDebugRequest::DebugCell { cell_index: 1, breakpoints, .. } if breakpoints == &vec![2]
        )));

        // Split cell 1 at line 1, col 0 -> creates cell 2 with `    y = x + 1\n    return y`
        let new_idx = view.split_cell_at(1, 1, 0).unwrap();
        assert_eq!(new_idx, 2);
        assert_eq!(view.document.cells.len(), 3);
        assert_eq!(view.document.cells[1].source, "def compute(x):\n");
        assert!(view.document.cells[2].source.starts_with("    y = x + 1"));

        // Drag-and-drop reorder cell 2 to index 0 via handle_event
        let mut drag_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut drag_scene);
        let handle2 = view
            .hit_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                NotebookClickTarget::DragHandle(2) => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(handle2.min_x() + 4.0, handle2.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        view.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(50.0, 42.0),
            }),
            bounds,
        );
        view.handle_event(
            &InputEvent::MouseUp(MouseEvent::new(Point::new(50.0, 42.0), MouseButton::Left)),
            bounds,
        );
        assert!(view.document.cells[0].source.starts_with("    y = x + 1"));

        // Join cell 0 and 1 back together
        assert!(view.join_cell_with_below(0));
        assert_eq!(view.document.cells.len(), 2);

        // UTF-8 multi-byte split safety (emoji + CJK surrogate UTF-16 column)
        let mut utf8_doc = NotebookDocument::new("file:///tmp/utf8_split.ipynb");
        utf8_doc.cells = vec![NotebookCell::code("x = '🎉日本語'")];
        let mut utf8_view = NotebookEditorView::new(utf8_doc)
            .with_kernel_backend(Box::new(MockKernelBackend::new()));
        // '🎉' is 2 UTF-16 code units starting at col 5 (`x = '`); splitting at col 6 (mid-surrogate) must not panic
        assert_eq!(utf8_view.split_cell_at(0, 0, 6), Some(1));
        assert!(utf8_view.document.cells[0].source.is_char_boundary(utf8_view.document.cells[0].source.len()));

        // RunAbove / RunBelow / ClearCellOutput / JoinAbove
        let mut multi = NotebookDocument::new("file:///tmp/run_range.ipynb");
        multi.cells = vec![
            NotebookCell::code("c0"),
            NotebookCell::code("c1"),
            NotebookCell::code("c2"),
        ];
        let mut mv = NotebookEditorView::new(multi)
            .with_kernel_backend(Box::new(MockKernelBackend::new()));
        mv.execute_cells_above(2);
        assert!(mv.document.cells[0].execution_count.is_some());
        assert!(mv.document.cells[1].execution_count.is_some());
        assert!(mv.document.cells[2].execution_count.is_none());
        mv.execute_cells_below(2);
        assert!(mv.document.cells[2].execution_count.is_some());
        mv.clear_cell_outputs(1);
        assert!(mv.document.cells[1].outputs.is_empty());
        assert!(mv.join_cell_with_above(2));
        assert_eq!(mv.document.cells.len(), 2);

        // Outline & inline Diff toggle
        assert!(!view.outline().is_empty());
        view.toggle_diff_view();
        let mut diff_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut diff_scene);
        assert!(diff_scene.contains_text("Notebook Diff:"));
    }

    #[test]
    fn test_notebook_rich_outputs_png_json_ansi_and_html_render() {
        use rustcode_platform::render::write_png_rgba;

        let tmp = std::env::temp_dir().join(format!("rustcode_nb_view_{}.png", std::process::id()));
        write_png_rgba(&tmp, 2, 2, &[255; 16]).unwrap();
        let png_b64 = encode_base64(&std::fs::read(&tmp).unwrap());
        let _ = std::fs::remove_file(&tmp);

        let mut cell = NotebookCell::code("plot()");
        let mut png_map = HashMap::new();
        png_map.insert("image/png".to_string(), json!(png_b64));
        png_map.insert("text/plain".to_string(), json!("<Figure>"));
        let mut json_map = HashMap::new();
        json_map.insert("application/json".to_string(), json!({ "nested": { "k": 1 } }));
        let mut html_map = HashMap::new();
        html_map.insert("text/html".to_string(), json!("<script>bad()</script><h3>Plot Ready</h3>"));
        cell.outputs = vec![
            CellOutput::DisplayData { data: png_map, metadata: json!({}) },
            CellOutput::DisplayData { data: json_map, metadata: json!({}) },
            CellOutput::DisplayData { data: html_map, metadata: json!({}) },
            CellOutput::error("RuntimeError", "boom", vec!["\x1b[31mFile a.py, line 1\x1b[0m".to_string()]),
        ];
        let mut doc = NotebookDocument::new("file:///tmp/rich.ipynb");
        doc.cells = vec![cell];
        let mut view = NotebookEditorView::new(doc);
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 700.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.images().is_empty());
        assert!(scene.contains_text("PNG 2×2"));
        assert!(scene.contains_text("Plot Ready"));
        assert!(scene.contains_text("File a.py, line 1"));
        assert_eq!(view.last_html_output_frames().len(), 1);
        assert!(!view.last_html_output_frames()[0].sanitized_html.contains("<script>"));

        // Click MIME picker on output 0 -> cycles from image/png to text/plain
        let picker = view
            .hit_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                NotebookClickTarget::PickOutputMime(0, 0) => Some(*r),
                _ => None,
            })
            .unwrap();
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(picker.min_x() + 2.0, picker.min_y() + 2.0),
                MouseButton::Left,
            )),
            bounds,
        );
        let mut scene2 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene2);
        assert!(scene2.contains_text("<Figure>"));
    }

    #[test]
    fn test_notebook_markdown_double_click_toggle_and_non_finite_guards() {
        let mut doc = NotebookDocument::new("file:///tmp/rich_md.ipynb");
        doc.cells = vec![NotebookCell::markdown("# Analysis Summary\n\nUses **bold** text.")];
        let mut view = NotebookEditorView::new(doc);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();

        for bad_bounds in [
            Rect::new(Point::zero(), Size::new(800.0, f32::NAN)),
            Rect::from_xywh(0.0, 0.0, f32::INFINITY, 600.0),
        ] {
            let mut s = Scene::new();
            view.render(bad_bounds, &theme, &font, &mut s);
            assert!(s.nodes().is_empty());
        }

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let mut preview_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut preview_scene);
        assert!(preview_scene.contains_text("Analysis Summary"));
        assert!(!preview_scene.contains_text("# Analysis Summary"));

        let body0 = view
            .hit_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                NotebookClickTarget::CellBody(0) => Some(*r),
                _ => None,
            })
            .unwrap();
        let pt = Point::new(body0.min_x() + 20.0, body0.max_y() - 12.0);
        // Single click selects without entering edit mode
        view.handle_event(&InputEvent::MouseDown(MouseEvent::new(pt, MouseButton::Left)), bounds);
        assert!(!view.editing_cell);
        // Double click toggles into edit mode
        view.handle_event(&InputEvent::MouseDown(MouseEvent::new(pt, MouseButton::Left)), bounds);
        assert!(view.editing_cell);

        let mut edit_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut edit_scene);
        assert!(edit_scene.contains_text("# Analysis Summary"));

        // Ctrl+Enter commits and renders preview again
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Enter,
                Modifiers {
                    ctrl: true,
                    shift: false,
                    alt: false,
                    meta: false,
                },
            )),
            bounds,
        );
        assert!(!view.editing_cell);

        // NaN scroll does not poison scroll_top
        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, f32::NAN)),
            bounds,
        );
        assert!(view.scroll_top.is_finite());
    }
}
