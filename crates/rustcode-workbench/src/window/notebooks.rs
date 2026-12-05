//! Kernel picker, execution on extension controllers, cell debugging, and LSP 3.17
//! `notebookDocument/*` synchronization for embedded-editor notebooks.

use super::WorkbenchWindow;
use crate::notebook::{
    encode_base64, CellBreakpoint, CellOutput, ExternalKernel, KernelSpec, NotebookCellLspEvent,
    NotebookDebugRequest, NotebookEditorView, NotebookRequest,
};
use rustcode_ext_host::notebook::{ExtNotebookCellData, ExtNotebookCellKind, ExtNotebookCellOutput};
use rustcode_protocols::lsp::{
    DidChangeNotebookDocumentParams, DidCloseNotebookDocumentParams, DidSaveNotebookDocumentParams,
    NotebookCellArrayChange, NotebookCellTextContentChange, NotebookDocumentCellChange,
    NotebookDocumentCellChangeStructure, NotebookDocumentChangeEvent, NotebookDocumentIdentifier,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, VersionedNotebookDocumentIdentifier,
    VersionedTextDocumentIdentifier,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub(super) const KERNEL_PICK: &str = "builtin:selectKernel";

/// Cells waiting for the app's runtime loop to send them to a controller.
#[derive(Debug, Clone)]
pub struct NotebookRun {
    pub controller_id: String,
    pub uri: String,
    /// Stop the controller instead of running `cells`.
    pub interrupt: bool,
    pub indices: Vec<usize>,
    pub cells: Vec<ExtNotebookCellData>,
}

/// Pending notebook cell debug request routed toward the DAP debug service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingNotebookDebugCell {
    pub notebook_uri: String,
    pub cell_uri: String,
    pub cell_id: String,
    pub cell_index: usize,
    pub source: String,
    pub language: String,
    pub breakpoints: Vec<usize>,
}

/// A running cell whose outputs are copied back from the extension host.
struct CellWatch {
    uri: String,
    cell_id: String,
    index: usize,
    /// Start time of the previous execution, so its end is not taken for this one's.
    baseline: Option<u64>,
}

#[derive(Default)]
pub(super) struct NotebookRunState {
    pending: Vec<NotebookRun>,
    watches: Vec<CellWatch>,
    picker_uri: Option<String>,
    pending_debug_cells: Vec<PendingNotebookDebugCell>,
    cell_breakpoints: HashMap<String, Vec<CellBreakpoint>>,
    tracked_lsp_open: HashMap<String, Vec<String>>,
    dispatched_lsp_events: Vec<NotebookCellLspEvent>,
}

impl NotebookRunState {
    pub(super) fn is_active(&self) -> bool {
        !self.pending.is_empty()
            || !self.watches.is_empty()
            || !self.pending_debug_cells.is_empty()
    }
}

fn is_binary_image_or_octet_mime(mime: &str) -> bool {
    let lower = mime.to_ascii_lowercase();
    (lower.starts_with("image/") && lower != "image/svg+xml")
        || lower == "application/octet-stream"
        || lower == "application/pdf"
}

fn cell_output_from_ext(output: &ExtNotebookCellOutput) -> CellOutput {
    if let Some(item) = output.items.first() {
        let text = String::from_utf8_lossy(&item.data).into_owned();
        match item.mime.as_str() {
            "application/vnd.code.notebook.stdout" => return CellOutput::stdout(text),
            "application/vnd.code.notebook.stderr" => return CellOutput::stderr(text),
            "application/vnd.code.notebook.error" => {
                let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                let field = |key: &str| {
                    value
                        .get(key)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                };
                return CellOutput::error(
                    field("name"),
                    field("message"),
                    field("stack").lines().map(str::to_string).collect(),
                );
            }
            _ => {}
        }
    }
    let mut data = HashMap::new();
    for item in &output.items {
        if is_binary_image_or_octet_mime(&item.mime) {
            data.insert(item.mime.clone(), Value::String(encode_base64(&item.data)));
            data.entry("text/plain".to_string()).or_insert_with(|| {
                Value::String(format!("<{} output, {} bytes>", item.mime, item.data.len()))
            });
            continue;
        }
        match std::str::from_utf8(&item.data) {
            Ok(text) => {
                data.insert(item.mime.clone(), Value::String(text.to_string()));
            }
            Err(_) => {
                data.insert(item.mime.clone(), Value::String(encode_base64(&item.data)));
                data.entry("text/plain".to_string()).or_insert_with(|| {
                    Value::String(format!("<{} output, {} bytes>", item.mime, item.data.len()))
                });
            }
        }
    }
    CellOutput::DisplayData {
        data,
        metadata: json!({}),
    }
}

impl WorkbenchWindow {
    /// Cells to send to extension controllers; the caller runs the async requests.
    pub fn take_notebook_runs(&mut self) -> Vec<NotebookRun> {
        std::mem::take(&mut self.notebook_runs.pending)
    }

    /// Pending cell debug requests queued from `NotebookEditorView::take_debug_requests()`.
    pub fn take_pending_notebook_debug_cells(&mut self) -> Vec<PendingNotebookDebugCell> {
        std::mem::take(&mut self.notebook_runs.pending_debug_cells)
    }

    /// Most recently synced cell breakpoints for a notebook URI.
    pub fn notebook_cell_breakpoints(&self, notebook_uri: &str) -> &[CellBreakpoint] {
        self.notebook_runs
            .cell_breakpoints
            .get(notebook_uri)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Recent LSP 3.17 notebook sync events drained from notebook views (useful for diagnostics/tests).
    pub fn take_dispatched_notebook_lsp_events(&mut self) -> Vec<NotebookCellLspEvent> {
        std::mem::take(&mut self.notebook_runs.dispatched_lsp_events)
    }

    /// Serve kernel picker, run requests, cell debug requests, LSP 3.17 `notebookDocument/*`
    /// sync events, and copy results into running cells.
    pub fn poll_notebooks(&mut self) {
        let requests: Vec<(String, NotebookRequest)> = self
            .view
            .editor_area
            .notebooks
            .iter_mut()
            .filter_map(|(uri, view)| view.take_request().map(|r| (uri.clone(), r)))
            .collect();
        for (uri, request) in requests {
            match request {
                NotebookRequest::SelectKernel => self.show_kernel_picker(uri),
                NotebookRequest::Execute(indices) => self.queue_notebook_run(uri, indices),
                NotebookRequest::Interrupt => self.queue_notebook_interrupt(uri),
            }
        }
        self.drain_notebook_debug_requests();
        self.drain_notebook_lsp_sync_events();
        self.apply_notebook_outputs();
    }

    /// Build the kernel picker item list combining discovered local Jupyter kernelspecs and
    /// registered extension notebook controllers.
    pub fn build_kernel_picker_items(&self) -> Vec<Value> {
        let mut items = Vec::new();
        let specs = NotebookEditorView::discover_available_kernels(&[]);
        for spec in specs {
            if let Ok(spec_json) = serde_json::to_value(&spec) {
                items.push(json!({
                    "label": spec.display_name,
                    "description": format!("{} ({})", spec.language, spec.name),
                    "kernelspec": spec_json,
                }));
            }
        }
        if let Some(bridge) = &self.language_bridge {
            let mut controllers = bridge.notebook_manager().list_controllers();
            controllers
                .retain(|c| c.notebook_type == "jupyter-notebook" || c.notebook_type == "*");
            controllers.sort_by(|a, b| a.label.cmp(&b.label));
            items.extend(controllers.into_iter().map(|c| {
                json!({ "label": c.label, "description": c.id, "controller": c.id })
            }));
        }
        if items.is_empty() {
            items.push(json!({
                "label": "Default Jupyter Kernel",
                "description": "Auto-detected subprocess kernel"
            }));
        }
        items
    }

    fn show_kernel_picker(&mut self, uri: String) {
        let items = self.build_kernel_picker_items();
        self.notebook_runs.picker_uri = Some(uri);
        self.show_pick(KERNEL_PICK, "Select Kernel", items);
    }

    pub(super) fn choose_notebook_kernel(&mut self, value: &Value) {
        let Some(uri) = self.notebook_runs.picker_uri.take() else {
            return;
        };
        let Some(view) = self.view.editor_area.notebooks.get_mut(&uri) else {
            return;
        };
        if let Some(spec_val) = value.get("kernelspec") {
            if let Ok(spec) = serde_json::from_value::<KernelSpec>(spec_val.clone()) {
                view.select_kernelspec(spec);
                return;
            }
        }
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        if let Some(controller_id) = text("controller") {
            let label = text("label").unwrap_or_else(|| controller_id.clone());
            view.external_kernel = Some(ExternalKernel {
                id: controller_id.clone(),
                label,
            });
            if let Some(bridge) = &self.language_bridge {
                let _ = bridge
                    .notebook_manager()
                    .select_controller(&uri, &controller_id);
            }
        } else {
            view.external_kernel = None;
        }
    }

    fn drain_notebook_debug_requests(&mut self) {
        let drained: Vec<NotebookDebugRequest> = self
            .view
            .editor_area
            .notebooks
            .values_mut()
            .flat_map(|view| view.take_debug_requests())
            .collect();
        if drained.is_empty() {
            return;
        }
        for req in drained {
            match req {
                NotebookDebugRequest::DebugCell {
                    notebook_uri,
                    cell_uri,
                    cell_id,
                    cell_index,
                    source,
                    language,
                    breakpoints,
                } => {
                    if let Some(bridge) = &self.language_bridge {
                        bridge.notebook_manager().notify_cell_breakpoints_changed(
                            &bridge.rpc_bridge,
                            &notebook_uri,
                            &cell_id,
                            &breakpoints,
                        );
                    }
                    self.forward_cell_breakpoints_to_dap(&cell_uri, &breakpoints);
                    self.notebook_runs
                        .pending_debug_cells
                        .push(PendingNotebookDebugCell {
                            notebook_uri,
                            cell_uri,
                            cell_id,
                            cell_index,
                            source,
                            language,
                            breakpoints,
                        });
                    self.pending_debug_start = true;
                }
                NotebookDebugRequest::BreakpointsChanged {
                    notebook_uri,
                    breakpoints,
                } => {
                    let mut by_cell: HashMap<String, (String, Vec<usize>)> = HashMap::new();
                    for bp in &breakpoints {
                        by_cell
                            .entry(bp.cell_id.clone())
                            .or_insert_with(|| (bp.cell_uri.clone(), Vec::new()))
                            .1
                            .push(bp.line);
                    }
                    if let Some(prev) = self.notebook_runs.cell_breakpoints.get(&notebook_uri) {
                        for bp in prev {
                            by_cell
                                .entry(bp.cell_id.clone())
                                .or_insert_with(|| (bp.cell_uri.clone(), Vec::new()));
                        }
                    }
                    for (cell_id, (cell_uri, mut lines)) in by_cell {
                        lines.sort_unstable();
                        lines.dedup();
                        if let Some(bridge) = &self.language_bridge {
                            bridge.notebook_manager().notify_cell_breakpoints_changed(
                                &bridge.rpc_bridge,
                                &notebook_uri,
                                &cell_id,
                                &lines,
                            );
                        }
                        self.forward_cell_breakpoints_to_dap(&cell_uri, &lines);
                    }
                    self.notebook_runs
                        .cell_breakpoints
                        .insert(notebook_uri, breakpoints);
                }
            }
        }
    }

    fn forward_cell_breakpoints_to_dap(&self, cell_uri: &str, lines: &[usize]) {
        let Some(client) = self.dap_client.as_ref().map(Arc::clone) else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let source_path = cell_uri.to_string();
        let bps: Vec<rustcode_protocols::dap::SourceBreakpoint> = lines
            .iter()
            .map(|&l| rustcode_protocols::dap::SourceBreakpoint {
                line: l.max(1).min(u32::MAX as usize) as u32,
                column: None,
                condition: None,
                hit_condition: None,
                log_message: None,
            })
            .collect();
        handle.spawn(async move {
            let _ = client.set_breakpoints(&source_path, &bps).await;
        });
    }

    pub(super) fn drain_notebook_lsp_sync_events(&mut self) {
        let mut to_send: Vec<(String, NotebookCellLspEvent)> = Vec::new();
        for (uri, view) in &mut self.view.editor_area.notebooks {
            let lang = view.document.language().to_string();
            let events = view.take_lsp_sync_events();
            if events.is_empty() && !self.notebook_runs.tracked_lsp_open.contains_key(uri) {
                let open_params = view.document.to_lsp_did_open_params();
                let cell_uris: Vec<String> = open_params
                    .cell_text_documents
                    .iter()
                    .map(|c| c.uri.clone())
                    .collect();
                self.notebook_runs
                    .tracked_lsp_open
                    .insert(uri.clone(), cell_uris.clone());
                to_send.push((
                    lang,
                    NotebookCellLspEvent::DidOpenNotebook {
                        notebook_uri: uri.clone(),
                        version: open_params.notebook_document.version,
                        cell_uris,
                    },
                ));
            } else {
                for ev in events {
                    to_send.push((lang.clone(), ev));
                }
            }
        }

        // Emit `didClose` for notebooks that were closed since last poll.
        let closed_uris: Vec<String> = self
            .notebook_runs
            .tracked_lsp_open
            .keys()
            .filter(|uri| !self.view.editor_area.notebooks.contains_key(*uri))
            .cloned()
            .collect();
        for uri in closed_uris {
            if let Some(cell_uris) = self.notebook_runs.tracked_lsp_open.remove(&uri) {
                let ev = NotebookCellLspEvent::DidCloseNotebook {
                    notebook_uri: uri.clone(),
                };
                self.dispatch_notebook_lsp_close(&uri, cell_uris);
                self.record_notebook_lsp_event(ev);
            }
        }

        for (lang, ev) in to_send {
            self.dispatch_notebook_lsp_event(&lang, &ev);
            self.record_notebook_lsp_event(ev);
        }
    }

    fn record_notebook_lsp_event(&mut self, ev: NotebookCellLspEvent) {
        const MAX_RECORDED: usize = 128;
        if self.notebook_runs.dispatched_lsp_events.len() >= MAX_RECORDED {
            self.notebook_runs.dispatched_lsp_events.remove(0);
        }
        self.notebook_runs.dispatched_lsp_events.push(ev);
    }

    fn dispatch_notebook_lsp_close(&self, notebook_uri: &str, cell_uris: Vec<String>) {
        let Some(bridge) = &self.language_bridge else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let params = DidCloseNotebookDocumentParams {
            notebook_document: NotebookDocumentIdentifier {
                uri: notebook_uri.to_string(),
            },
            cell_text_documents: cell_uris
                .into_iter()
                .map(|uri| TextDocumentIdentifier { uri })
                .collect(),
        };
        for lang in ["python", "javascript", "typescript", "rust"] {
            if let Some(client) = bridge.lsp_manager.get_client(lang) {
                if client.is_running() {
                    let p = params.clone();
                    handle.spawn(async move {
                        let _ = client.notebook_did_close(p).await;
                    });
                }
            }
        }
    }

    fn dispatch_notebook_lsp_event(&mut self, lang: &str, ev: &NotebookCellLspEvent) {
        match ev {
            NotebookCellLspEvent::DidOpenNotebook {
                notebook_uri,
                cell_uris,
                ..
            } => {
                self.notebook_runs
                    .tracked_lsp_open
                    .insert(notebook_uri.clone(), cell_uris.clone());
            }
            NotebookCellLspEvent::DidCloseNotebook { notebook_uri } => {
                let prev_cells = self
                    .notebook_runs
                    .tracked_lsp_open
                    .remove(notebook_uri)
                    .unwrap_or_default();
                self.dispatch_notebook_lsp_close(notebook_uri, prev_cells);
                return;
            }
            _ => {}
        }

        let Some(bridge) = &self.language_bridge else {
            return;
        };
        let Some(client) = bridge.lsp_manager.get_client(lang) else {
            return;
        };
        if !client.is_running() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        match ev {
            NotebookCellLspEvent::DidOpenNotebook { notebook_uri, .. } => {
                if let Some(view) = self.view.editor_area.notebooks.get(notebook_uri) {
                    let params = view.document.to_lsp_did_open_params();
                    handle.spawn(async move {
                        let _ = client.notebook_did_open(params).await;
                    });
                }
            }
            NotebookCellLspEvent::DidChangeCellText {
                notebook_uri,
                cell_uri,
                version,
                text,
                ..
            } => {
                let params = DidChangeNotebookDocumentParams {
                    notebook_document: VersionedNotebookDocumentIdentifier {
                        uri: notebook_uri.clone(),
                        version: *version,
                    },
                    change: NotebookDocumentChangeEvent {
                        metadata: None,
                        cells: Some(NotebookDocumentCellChange {
                            structure: None,
                            data: None,
                            text_content: Some(vec![NotebookCellTextContentChange {
                                document: VersionedTextDocumentIdentifier {
                                    uri: cell_uri.clone(),
                                    version: *version,
                                },
                                changes: vec![TextDocumentContentChangeEvent {
                                    range: None,
                                    range_length: None,
                                    text: text.clone(),
                                }],
                            }]),
                        }),
                    },
                };
                handle.spawn(async move {
                    let _ = client.notebook_did_change(params).await;
                });
            }
            NotebookCellLspEvent::DidChangeStructure {
                notebook_uri,
                version,
                ..
            } => {
                if let Some(view) = self.view.editor_area.notebooks.get(notebook_uri) {
                    let snapshot = view.document.to_lsp_did_open_params();
                    let prev_uris = self
                        .notebook_runs
                        .tracked_lsp_open
                        .insert(
                            notebook_uri.clone(),
                            snapshot
                                .cell_text_documents
                                .iter()
                                .map(|c| c.uri.clone())
                                .collect(),
                        )
                        .unwrap_or_default();
                    let params = DidChangeNotebookDocumentParams {
                        notebook_document: VersionedNotebookDocumentIdentifier {
                            uri: notebook_uri.clone(),
                            version: *version,
                        },
                        change: NotebookDocumentChangeEvent {
                            metadata: None,
                            cells: Some(NotebookDocumentCellChange {
                                structure: Some(NotebookDocumentCellChangeStructure {
                                    array: NotebookCellArrayChange {
                                        start: 0,
                                        delete_count: prev_uris.len().min(u32::MAX as usize) as u32,
                                        cells: Some(snapshot.notebook_document.cells),
                                    },
                                    did_open: Some(snapshot.cell_text_documents),
                                    did_close: if prev_uris.is_empty() {
                                        None
                                    } else {
                                        Some(
                                            prev_uris
                                                .into_iter()
                                                .map(|uri| TextDocumentIdentifier { uri })
                                                .collect(),
                                        )
                                    },
                                }),
                                data: None,
                                text_content: None,
                            }),
                        },
                    };
                    handle.spawn(async move {
                        let _ = client.notebook_did_change(params).await;
                    });
                }
            }
            NotebookCellLspEvent::DidSaveNotebook { notebook_uri } => {
                let params = DidSaveNotebookDocumentParams {
                    notebook_document: NotebookDocumentIdentifier {
                        uri: notebook_uri.clone(),
                    },
                };
                handle.spawn(async move {
                    let _ = client.notebook_did_save(params).await;
                });
            }
            NotebookCellLspEvent::DidCloseNotebook { .. } => {}
        }
    }

    fn queue_notebook_interrupt(&mut self, uri: String) {
        let Some(view) = self.view.editor_area.notebooks.get_mut(&uri) else {
            return;
        };
        let Some(kernel) = view.external_kernel.clone() else {
            return;
        };
        // Outputs produced after this are not copied back.
        for cell in &mut view.document.cells {
            cell.is_executing = false;
        }
        self.notebook_runs.watches.retain(|watch| watch.uri != uri);
        self.notebook_runs.pending.push(NotebookRun {
            controller_id: kernel.id,
            uri,
            interrupt: true,
            indices: Vec::new(),
            cells: Vec::new(),
        });
    }

    fn queue_notebook_run(&mut self, uri: String, indices: Vec<usize>) {
        let Some(bridge) = self.language_bridge.as_ref().map(Arc::clone) else {
            return;
        };
        let manager = bridge.notebook_manager();
        let Some(view) = self.view.editor_area.notebooks.get_mut(&uri) else {
            return;
        };
        let Some(kernel) = view.external_kernel.clone() else {
            return;
        };
        let language = view.document.language().to_string();
        let mut cells = Vec::new();
        let mut sent = Vec::new();
        for index in indices {
            let Some(cell) = view.document.cells.get_mut(index) else {
                continue;
            };
            let baseline = manager
                .get_execution(&uri, index)
                .and_then(|execution| execution.start_time);
            manager.clear_cell_outputs(&uri, index);
            cell.outputs.clear();
            cell.is_executing = true;
            cells.push(ExtNotebookCellData {
                kind: ExtNotebookCellKind::CODE,
                value: cell.source.clone(),
                language_id: language.clone(),
                outputs: Vec::new(),
                metadata: Some(cell.metadata.clone()),
                execution_summary: None,
            });
            sent.push(index);
            self.notebook_runs
                .watches
                .retain(|watch| watch.uri != uri || watch.cell_id != cell.id);
            self.notebook_runs.watches.push(CellWatch {
                uri: uri.clone(),
                cell_id: cell.id.clone(),
                index,
                baseline,
            });
        }
        if cells.is_empty() {
            return;
        }
        view.document.mark_dirty();
        self.notebook_runs.pending.push(NotebookRun {
            controller_id: kernel.id,
            uri,
            interrupt: false,
            indices: sent,
            cells,
        });
    }

    fn apply_notebook_outputs(&mut self) {
        if self.notebook_runs.watches.is_empty() {
            return;
        }
        let Some(bridge) = self.language_bridge.as_ref().map(Arc::clone) else {
            return;
        };
        let manager = bridge.notebook_manager();
        let notebooks = &mut self.view.editor_area.notebooks;
        self.notebook_runs.watches.retain(|watch| {
            let Some(view) = notebooks.get_mut(&watch.uri) else {
                return false;
            };
            let Some(cell) = view
                .document
                .cells
                .iter_mut()
                .find(|cell| cell.id == watch.cell_id)
            else {
                return false;
            };
            let outputs: Vec<CellOutput> = manager
                .get_cell_outputs(&watch.uri, watch.index)
                .iter()
                .map(cell_output_from_ext)
                .collect();
            if cell.outputs != outputs {
                cell.outputs = outputs;
                // Not `mark_dirty`: `cell` still borrows the document.
                view.document.is_dirty = true;
                view.document.revision = view.document.revision.wrapping_add(1);
            }
            let finished = manager
                .get_execution(&watch.uri, watch.index)
                .filter(|execution| execution.start_time != watch.baseline)
                .filter(|execution| matches!(execution.state.as_str(), "succeeded" | "failed"));
            let Some(execution) = finished else {
                return true;
            };
            cell.execution_count = execution.execution_order.or(cell.execution_count);
            cell.is_executing = false;
            false
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_ext_host::notebook::ExtNotebookCellOutputItem;

    #[test]
    fn test_extension_outputs_become_notebook_outputs() {
        let output = |items: Vec<ExtNotebookCellOutputItem>| ExtNotebookCellOutput {
            items,
            metadata: None,
        };
        assert_eq!(
            cell_output_from_ext(&output(vec![ExtNotebookCellOutputItem::stdout("hi")])),
            CellOutput::stdout("hi")
        );
        let error = ExtNotebookCellOutputItem::text(
            r#"{"name":"NameError","message":"x","stack":"a\nb"}"#,
            "application/vnd.code.notebook.error",
        );
        assert_eq!(
            cell_output_from_ext(&output(vec![error])),
            CellOutput::error("NameError", "x", vec!["a".to_string(), "b".to_string()])
        );
        let image = ExtNotebookCellOutputItem {
            mime: "image/png".to_string(),
            data: vec![0x89, 0xff],
        };
        let converted = cell_output_from_ext(&output(vec![image]));
        assert_eq!(converted.plain_text(), "<image/png output, 2 bytes>");
        match converted {
            CellOutput::DisplayData { data, .. } => {
                assert_eq!(
                    data.get("image/png").and_then(Value::as_str),
                    Some(encode_base64(&[0x89, 0xff]).as_str())
                );
            }
            other => panic!("expected DisplayData, got {other:?}"),
        }
        let svg = ExtNotebookCellOutputItem::text("<svg/>", "image/svg+xml");
        match cell_output_from_ext(&output(vec![svg])) {
            CellOutput::DisplayData { data, .. } => {
                assert_eq!(
                    data.get("image/svg+xml").and_then(Value::as_str),
                    Some("<svg/>")
                );
            }
            other => panic!("expected DisplayData, got {other:?}"),
        }
    }
}
