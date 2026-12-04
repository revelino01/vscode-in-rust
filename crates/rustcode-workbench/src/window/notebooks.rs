//! Kernel picker and execution on extension notebook controllers.

use super::WorkbenchWindow;
use crate::notebook::{CellOutput, ExternalKernel, NotebookRequest};
use rustcode_ext_host::notebook::{ExtNotebookCellData, ExtNotebookCellKind, ExtNotebookCellOutput};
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
}

impl NotebookRunState {
    pub(super) fn is_active(&self) -> bool {
        !self.pending.is_empty() || !self.watches.is_empty()
    }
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
        match std::str::from_utf8(&item.data) {
            Ok(text) => {
                data.insert(item.mime.clone(), Value::String(text.to_string()));
            }
            // Binary data is described, never stored under its own type.
            Err(_) => {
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

    /// Serve kernel picker and run requests, and copy results into running cells.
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
        self.apply_notebook_outputs();
    }

    fn show_kernel_picker(&mut self, uri: String) {
        let mut items = vec![json!({ "label": "Pure-Rust Kernel", "description": "Built in" })];
        if let Some(bridge) = &self.language_bridge {
            let mut controllers = bridge.notebook_manager().list_controllers();
            controllers
                .retain(|c| c.notebook_type == "jupyter-notebook" || c.notebook_type == "*");
            controllers.sort_by(|a, b| a.label.cmp(&b.label));
            items.extend(controllers.into_iter().map(|c| {
                json!({ "label": c.label, "description": c.id, "controller": c.id })
            }));
        }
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
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        view.external_kernel = text("controller").map(|id| ExternalKernel {
            label: text("label").unwrap_or_else(|| id.clone()),
            id,
        });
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
        assert_eq!(
            cell_output_from_ext(&output(vec![image])).plain_text(),
            "<image/png output, 2 bytes>"
        );
    }
}
